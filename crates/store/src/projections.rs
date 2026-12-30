//! Projections: the statements that change one, and the projector that keeps its rows.
//!
//! A projection's rows belong to a build, which reads the log once, in order, by the plan it
//! started with. A change to what the plan says replaces it with another build, from the first
//! event, and reads are refused until that has caught up. Whoever moves a build on holds its row.

use std::collections::BTreeMap;
use std::time::Duration;

use deadpool_postgres::{ClientWrapper, Transaction};
use serde_json::Value;
use switchboard_compiler::{self as compiler, Live, Plan, Projections, Reads};
use switchboard_dialect::Diagnostic;
use switchboard_dialect::ast::{self, Source, Statement};
use switchboard_dialect::catalog::{Catalog, Change};

use crate::Store;
use crate::catalog;
use crate::error::{Error, Result};
use crate::events::{NewEvent, Writer};
use crate::statements::Outcome;
use crate::subscriptions::attempt;

/// `position` is the last event a build has read, and `defined_at` the catalog event that
/// started it. Until it has read that one, it's rebuilding.
const TABLES: &str = "
CREATE TABLE IF NOT EXISTS projection_builds (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  projection text NOT NULL UNIQUE,
  defined_at bigint NOT NULL,
  plan jsonb NOT NULL,
  position bigint NOT NULL DEFAULT 0,
  error text
);
";

/// How many events a build reads in one transaction.
const BATCH: i64 = 100;

/// How long a SELECT waits for its MIN_POSITION.
const PATIENCE: Duration = Duration::from_secs(30);

/// How often a wait for an event looks for what other processes appended.
const LOOK_EVERY: Duration = Duration::from_secs(1);

pub(crate) async fn create_tables(client: &mut ClientWrapper) -> Result<()> {
    let tx = client.transaction().await?;
    // `OR REPLACE` races between two sessions.
    crate::events::lock(&tx).await?;
    tx.batch_execute(TABLES).await?;
    tx.batch_execute(compiler::TABLES).await?;
    tx.batch_execute(compiler::FUNCTIONS).await?;
    tx.commit().await?;
    Ok(())
}

struct Build {
    id: i64,
    plan: Plan,
    position: i64,
    defined_at: i64,
    error: Option<String>,
}

impl Store {
    /// Runs a statement about a projection or an aggregate.
    pub(crate) async fn project_as(&self, caller: &str, statement: &Statement) -> Result<Outcome> {
        let mut client = self.connection().await?;
        let mut writer = Writer::begin(client.transaction().await?, caller).await?;
        let folded = self.catalog.current(&writer.tx).await?;
        let change = folded.catalog.change(statement)?;
        let (event, data) = catalog::projection_event(&change)?;
        let position = writer
            .append(NewEvent {
                event,
                version: 1,
                id: None,
                data,
                occurred_at: None,
                in_response_to: &[],
            })
            .await?
            .position;
        let (resource, name) = match &change {
            Change::Projected(projection) => ("projection", projection.name.clone()),
            Change::DroppedProjection(projection) => {
                if let Some(build) = held(&writer.tx, &projection.name).await? {
                    clear(&writer.tx, build.id).await?;
                }
                ("projection", projection.name.clone())
            }
            Change::Aggregate(aggregate) => {
                let sql = compiler::create_aggregate(aggregate);
                writer.tx.batch_execute(&sql).await?;
                ("aggregate", aggregate.name.clone())
            }
            _ => unreachable!("Store::execute sends only these"),
        };
        replan(&writer, &folded.catalog, [&change], position).await?;
        self.commit(writer).await?;
        Ok(Outcome::Defined {
            resource,
            name,
            position: Some(position),
        })
    }

    /// Moves every projection on by up to a batch of events, and says whether any has more to
    /// read. Live reads hear from this what other processes did.
    pub async fn project(&self) -> Result<bool> {
        self.is_at(self.head().await?);
        let client = self.connection().await?;
        let sql = "SELECT projection FROM projection_builds ORDER BY projection";
        let names = client.query(sql, &[]).await?;
        drop(client);
        let names: Vec<String> = names.iter().map(|name| name.get(0)).collect();
        self.projected.send_if_modified(|projected| {
            let before = projected.len();
            projected.retain(|name, _| names.contains(name));
            projected.len() < before
        });
        let mut has_more = false;
        for name in &names {
            has_more |= self.advance(name).await?;
        }
        Ok(has_more)
    }

    /// Moves the projection `name` on by a batch.
    async fn advance(&self, name: &str) -> Result<bool> {
        let mut client = self.connection().await?;
        let tx = client.transaction().await?;
        let Some(mut build) = held(&tx, name).await? else {
            return Ok(false);
        };
        let sql = "SELECT coalesce(max(position), 0) FROM events";
        let head: i64 = tx.query_one(sql, &[]).await?.get(0);
        if build.error.is_none() && build.position < head {
            read(&tx, &mut build, head).await?;
        }
        tx.commit().await?;
        let at = (build.id, build.position);
        self.projected
            .send_if_modified(|seen| seen.insert(name.to_owned(), at) != Some(at));
        Ok(build.error.is_none() && build.position < head)
    }

    /// Waits until the log, and the projections that `select` reads, are at `position` and
    /// aren't rebuilding.
    pub(crate) async fn wait_for(&self, select: &ast::Select, position: i64) -> Result<()> {
        let reached = async {
            let mut appended = self.appended();
            while self.head().await? < position {
                // An error is a timeout: look anyway.
                let _ = tokio::time::timeout(LOOK_EVERY, appended.changed()).await;
            }
            if select.as_of.is_none() {
                for name in projections(select) {
                    while !self.has_read(name, position).await? {
                        self.advance(name).await?;
                    }
                }
            }
            Ok(())
        };
        match tokio::time::timeout(PATIENCE, reached).await {
            Ok(reached) => reached,
            Err(_) => Err(Error::Rejected(
                Diagnostic::new(
                    format!(
                        "it can't be read at {position} yet, after {} seconds",
                        PATIENCE.as_secs()
                    ),
                    None,
                )
                .hint(
                    "`SELECT max(_position) AS head FROM log` and `SHOW PROJECTIONS` say how far \
                     things are",
                ),
            )),
        }
    }

    async fn head(&self) -> Result<i64> {
        let sql = "SELECT coalesce(max(position), 0) FROM events";
        Ok(self.connection().await?.query_one(sql, &[]).await?.get(0))
    }

    /// Whether the projection `name` can be read, and is at `position`. One that isn't there is
    /// for the binder to find.
    async fn has_read(&self, name: &str, position: i64) -> Result<bool> {
        let sql = "SELECT position, greatest(defined_at, $2), error FROM projection_builds \
                   WHERE projection = $1";
        let client = self.connection().await?;
        let Some(row) = client.query_opt(sql, &[&name, &position]).await? else {
            return Ok(true);
        };
        let (at, needed): (i64, i64) = (row.get(0), row.get(1));
        match row.get::<_, Option<String>>(2) {
            Some(error) if at < needed => Err(stopped(name, &error)),
            _ => Ok(at >= needed),
        }
    }
}

fn rebuilding(name: &str, build: &Build) -> Error {
    let Build {
        position,
        defined_at,
        ..
    } = build;
    let problem = format!(
        "the projection `{name}` is rebuilding: it's at position {position} of {defined_at}"
    );
    Error::Rebuilding(Diagnostic::new(problem, None).hint(format!(
        "`WITH (MIN_POSITION = {defined_at})` waits for it, and `SELECT * FROM system.projections` \
         says how far it is"
    )))
}

fn stopped(name: &str, error: &str) -> Error {
    Error::Rejected(
        Diagnostic::new(format!("the projection `{name}` stopped: {error}"), None).hint(format!(
            "change it with a query that handles that: `ALTER PROJECTION {name} AS SELECT …`"
        )),
    )
}

/// The projections that `select` reads.
pub(crate) fn projections(select: &ast::Select) -> impl Iterator<Item = &str> {
    select.sources().filter_map(|source| match source {
        Source::Event { name, .. } if !name.value.contains('.') => Some(name.value.as_str()),
        _ => None,
    })
}

/// How `select` reads as `tx` sees things. If what it reads is at several positions, it's all
/// read as of the first of them.
pub(crate) async fn reads(tx: &Transaction<'_>, select: &ast::Select) -> Result<Reads> {
    if let Some(at) = &select.as_of {
        let sql = "SELECT coalesce(max(position), 0) FROM events";
        let head: i64 = tx.query_one(sql, &[]).await?.get(0);
        if at.cast_signed() > head {
            return Err(Error::Rejected(
                Diagnostic::new(format!("the log is only at {head}"), None).hint(format!(
                    "to wait for {at}, write `WITH (MIN_POSITION = {at})`"
                )),
            ));
        }
        return Ok(Reads::new(Some(at.cast_signed()), Projections::new()));
    }
    let mut found = BTreeMap::new();
    for name in projections(select) {
        let sql = format!("{BUILD} WHERE projection = $1");
        let Some(row) = tx.query_opt(&sql, &[&name]).await? else {
            continue;
        };
        let build = build(&row);
        if build.position < build.defined_at {
            return Err(match &build.error {
                Some(error) => stopped(name, error),
                None => rebuilding(name, &build),
            });
        }
        found.insert(name.to_owned(), build);
    }
    let until = found.values().map(|build| build.position).min();
    // The ones that are further on are worked out from the log.
    found.retain(|_, build| Some(build.position) == until);
    let live = found.into_iter().map(|(name, build)| {
        let Build { id, plan, .. } = build;
        (name, Live { build: id, plan })
    });
    Ok(Reads::new(until, live.collect()))
}

/// Starts new builds of the projections whose plans `changes` to `before` change, given the
/// position of the last catalog event for those.
pub(crate) async fn replan<'a>(
    writer: &Writer<'_>,
    before: &Catalog,
    changes: impl IntoIterator<Item = &'a Change>,
    position: i64,
) -> Result<()> {
    let tx = &writer.tx;
    let mut after = before.clone();
    // Whether the events that were in the log already read as they did.
    let mut keeps_events = true;
    for change in changes {
        after.apply(change.clone());
        keeps_events &= match change {
            Change::Created(event) => {
                let sql = "SELECT EXISTS (SELECT 1 FROM events WHERE event = $1)";
                !tx.query_one(sql, &[&event.name]).await?.get::<_, bool>(0)
            }
            _ => false,
        };
    }
    for projection in after.projections() {
        let name = projection.name.as_str();
        let plan = compiler::plan(&after.projected(&name.into())?.query);
        let old = held(tx, name).await?;
        if old.as_ref().is_some_and(|old| old.plan == plan) {
            continue;
        }
        let json = serde_json::to_value(&plan).expect("a plan is plain data");
        if let Some(old) = old {
            if keeps_events {
                // What it has read so far is what the new plan would make of it.
                let sql = "UPDATE projection_builds SET plan = $2 WHERE id = $1";
                tx.execute(sql, &[&old.id, &json]).await?;
                continue;
            }
            clear(tx, old.id).await?;
        }
        let sql = "INSERT INTO projection_builds (projection, defined_at, plan) \
                   VALUES ($1, $2, $3) RETURNING id";
        let build = tx.query_one(sql, &[&name, &position, &json]).await?;
        let build: i64 = build.get(0);
        for sql in &plan.seed {
            tx.execute(sql, &[&build, &0_i64]).await?;
        }
    }
    Ok(())
}

const BUILD: &str = "SELECT id, plan, position, defined_at, error FROM projection_builds";

/// The build of the projection `name`, held until `tx` ends.
async fn held(tx: &Transaction<'_>, name: &str) -> Result<Option<Build>> {
    let sql = format!("{BUILD} WHERE projection = $1 FOR UPDATE");
    Ok(tx.query_opt(&sql, &[&name]).await?.as_ref().map(build))
}

fn build(row: &tokio_postgres::Row) -> Build {
    let plan: Value = row.get(1);
    Build {
        id: row.get(0),
        plan: serde_json::from_value(plan).expect("written by replan"),
        position: row.get(2),
        defined_at: row.get(3),
        error: row.get(4),
    }
}

/// Reads a batch of the events up to `head` into `build`. One that a statement fails on stops
/// it at the event before.
async fn read(tx: &Transaction<'_>, build: &mut Build, head: i64) -> Result<()> {
    let sql = "SELECT position FROM events WHERE position > $1 AND position <= $2 \
               AND ($3::text[] IS NULL OR event = ANY($3)) ORDER BY position LIMIT $4";
    let events = tx
        .query(sql, &[&build.position, &head, &build.plan.events, &BATCH])
        .await?;
    let is_last = events.len() < BATCH.try_into().expect("small");
    for event in events {
        let position: i64 = event.get(0);
        let mut problem = attempt(tx, &build.plan.step, &[&build.id, &position]).await?;
        if problem.is_some() && !build.plan.explained.is_empty() {
            problem = attempt(tx, &build.plan.explained, &[&build.id, &position]).await?;
        }
        if let Some(problem) = problem {
            build.position = position - 1;
            build.error = Some(format!("at the event {position}: {problem}"));
            break;
        }
        build.position = position;
    }
    if is_last && build.error.is_none() {
        build.position = head;
    }
    let sql = "UPDATE projection_builds SET position = $2, error = $3 WHERE id = $1";
    tx.execute(sql, &[&build.id, &build.position, &build.error])
        .await?;
    Ok(())
}

async fn clear(tx: &Transaction<'_>, build: i64) -> Result<()> {
    for sql in [
        "DELETE FROM projection_builds WHERE id = $1",
        "DELETE FROM projection_rows WHERE build = $1",
        "DELETE FROM projection_sources WHERE build = $1",
    ] {
        tx.execute(sql, &[&build]).await?;
    }
    Ok(())
}
