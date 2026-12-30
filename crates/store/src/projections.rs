//! Projections: the statements that change one, and the projector that keeps its rows.
//!
//! A projection's rows belong to a build, which reads the log once, in order, by the plan it
//! started with. A change to what the plan says starts another build from the first event.
//! Reads stay with the live build until the new one has caught up with it, and then the old
//! one goes. Whoever moves a projection's builds on holds all of their rows.

use std::collections::BTreeMap;
use std::time::Duration;

use deadpool_postgres::{ClientWrapper, Transaction};
use serde_json::Value;
use switchboard_compiler::{self as compiler, Live, Plan, Projections, Reads};
use switchboard_dialect::ast::{self, Source, Statement};
use switchboard_dialect::catalog::{Catalog, Change};
use switchboard_dialect::types::Type;
use switchboard_dialect::{Diagnostic, data_type};

use crate::error::{Error, Result};
use crate::events::{NewEvent, Writer};
use crate::failures::{self, Failure};
use crate::statements::Outcome;
use crate::subscriptions::attempt;
use crate::{LAYER, Store, catalog};

/// `position` is the last event a build has read, and `defined_at` the catalog event that
/// started it. One build of each projection is live. Any newer one is on its way to be.
const TABLES: &str = "
CREATE TABLE IF NOT EXISTS projection_builds (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  projection text NOT NULL,
  defined_at bigint NOT NULL,
  plan jsonb NOT NULL,
  position bigint NOT NULL DEFAULT 0,
  error text,
  is_live boolean NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS projection_builds_live
  ON projection_builds (projection) WHERE is_live;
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
    error: Option<String>,
}

impl Build {
    fn columns(&self) -> Result<Vec<(String, Type)>> {
        let columns = self.plan.columns.iter();
        let columns = columns.map(|(name, ty)| Ok((name.clone(), data_type(ty)?)));
        columns.collect()
    }
}

impl Store {
    /// Runs a statement about a projection or an aggregate.
    pub(crate) async fn project_as(
        &self,
        writer: &mut Writer<'_>,
        statement: &Statement,
    ) -> Result<Outcome> {
        let folded = self.folded(&writer.tx).await?;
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
                forget(&writer.tx, &projection.name, 0).await?;
                ("projection", projection.name.clone())
            }
            Change::Aggregate(aggregate) => {
                let sql = compiler::create_aggregate(aggregate);
                writer.tx.batch_execute(&sql).await?;
                ("aggregate", aggregate.name.clone())
            }
            _ => unreachable!("Store::apply sends only these"),
        };
        replan(writer, &folded.catalog, [&change], position).await?;
        Ok(Outcome::Defined {
            resource,
            name,
            position: Some(position),
        })
    }

    /// Moves every projection on by up to a batch of events, and says whether any has more to
    /// read. One that Postgres fails on doesn't hold up the others. Live reads hear from this what
    /// other processes did.
    pub async fn project(&self) -> Result<bool> {
        self.is_at(self.head().await?);
        let client = self.connection().await?;
        let sql = "SELECT projection FROM projection_builds WHERE is_live ORDER BY projection";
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
            has_more |= match self.advance(name).await {
                Ok(has_more) => has_more,
                Err(error) if error.is_outage() => return Err(error),
                // The others don't depend on it.
                Err(error) => {
                    self.record_stuck(name, &error).await?;
                    false
                }
            };
        }
        Ok(has_more)
    }

    /// Records that Postgres won't move the projection `name` on, once for where its builds are.
    async fn record_stuck(&self, name: &str, error: &Error) -> Result<()> {
        let sql = "SELECT coalesce(string_agg(id || '@' || position, ' ' ORDER BY id), '') \
                   FROM projection_builds WHERE projection = $1";
        let row = self.connection().await?.query_one(sql, &[&name]).await?;
        let id = format!("projection {name} {}", row.get::<_, String>(0));
        let (code, error) = (error.code(), error.to_string());
        let failure = Failure::new("projection", name, "retrying", &code, &error);
        self.record(&id, failure).await
    }

    /// Moves the builds of the projection `name` on by a batch, and records the ones that stop.
    async fn advance(&self, name: &str) -> Result<bool> {
        let mut client = self.connection().await?;
        let tx = client.transaction().await?;
        let mut moved = move_on(&tx, name).await?;
        if moved.stopped.is_empty() {
            tx.commit().await?;
        } else {
            // Again, holding the log first, as whoever changes a projection does.
            tx.rollback().await?;
            let mut writer = self.begin(client.transaction().await?, LAYER).await?;
            moved = move_on(&writer.tx, name).await?;
            for (position, event, problem) in &moved.stopped {
                let (code, error) = (&problem.code, &problem.message);
                let failure = Failure {
                    position: Some(*position),
                    event: Some(event),
                    ..Failure::new("projection", name, "stopped", code, error)
                };
                failures::record(&mut writer, None, failure).await?;
            }
            // The record is for the other projections to read.
            moved.has_more = true;
            self.commit(writer).await?;
        }
        if let Some(live) = moved.live {
            self.projected
                .send_if_modified(|seen| seen.insert(name.to_owned(), live) != Some(live));
        }
        Ok(moved.has_more)
    }

    /// Waits until the log, and the projections that `select` reads, are at `position`, by
    /// what they were defined as then.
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
                        "it isn't at {position} after {} seconds",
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

    /// [`Self::wait_for`], for a call that writes: what it adds is committed only once it ends.
    pub(crate) async fn wait_before_writing(
        &self,
        select: &ast::Select,
        position: i64,
    ) -> Result<()> {
        if self.head().await? < position {
            return Err(too_soon(position));
        }
        self.wait_for(select, position).await
    }

    async fn head(&self) -> Result<i64> {
        let sql = "SELECT coalesce(max(position), 0) FROM events";
        Ok(self.connection().await?.query_one(sql, &[]).await?.get(0))
    }

    /// Whether reads of the projection `name` are at `position`. One that isn't there is for
    /// the binder to find.
    async fn has_read(&self, name: &str, position: i64) -> Result<bool> {
        let sql = "SELECT position, error FROM projection_builds \
                   WHERE projection = $1 AND (is_live OR defined_at <= $2) \
                   ORDER BY id DESC LIMIT 1";
        let client = self.connection().await?;
        let Some(row) = client.query_opt(sql, &[&name, &position]).await? else {
            return Ok(true);
        };
        let (at, error): (i64, Option<String>) = (row.get(0), row.get(1));
        if let Some(error) = error.filter(|_| at < position) {
            return Err(stopped(name, &error));
        }
        let sql = "SELECT NOT EXISTS (SELECT 1 FROM projection_builds \
                   WHERE projection = $1 AND NOT is_live AND defined_at <= $2)";
        let is_live: bool = client.query_one(sql, &[&name, &position]).await?.get(0);
        Ok(at >= position && is_live)
    }
}

fn too_soon(position: i64) -> Error {
    Error::Rejected(
        Diagnostic::new(
            format!(
                "a call that writes can't wait for {position}: what it adds isn't committed until \
                 it ends"
            ),
            None,
        )
        .hint("send this SELECT by itself, in the next call"),
    )
}

/// Keeps the projections that `select` reads where they are until `tx` ends. It's for a
/// transaction that writes, whose statements don't share a snapshot.
pub(crate) async fn hold(tx: &Transaction<'_>, select: &ast::Select) -> Result<()> {
    if select.as_of.is_some() {
        return Ok(());
    }
    let names: Vec<&str> = projections(select).collect();
    let sql = "SELECT position, is_live FROM projection_builds WHERE projection = ANY($1) \
               ORDER BY id FOR SHARE";
    for row in tx.query(sql, &[&names]).await? {
        let (at, is_live): (i64, bool) = (row.get(0), row.get(1));
        // The call waited for the others before it started, but one it created has read nothing.
        if let Some(position) = select.min_position.filter(|_| is_live)
            && at < position.cast_signed()
        {
            return Err(too_soon(position.cast_signed()));
        }
    }
    Ok(())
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

/// How `select` reads as `tx` sees things, and the catalog to bind it by. If what it reads is
/// at several positions, it's all read as of the first of them.
pub(crate) async fn reads(
    tx: &Transaction<'_>,
    catalog: &Catalog,
    select: &ast::Select,
) -> Result<(Option<Catalog>, Reads)> {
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
        return Ok((None, Reads::new(Some(at.cast_signed()), Projections::new())));
    }
    let mut found = BTreeMap::new();
    for name in projections(select) {
        let sql = "SELECT id, plan, position, error FROM projection_builds \
                   WHERE projection = $1 AND is_live";
        if let Some(row) = tx.query_opt(sql, &[&name]).await? {
            found.insert(name.to_owned(), build(&row)?);
        }
    }
    let Some(until) = found.values().map(|build| build.position).min() else {
        return Ok((None, Reads::default()));
    };
    let mut columns = Vec::new();
    let mut live = Projections::new();
    for (name, build) in found {
        columns.push((name.clone(), build.columns()?));
        live.insert(
            name,
            Live {
                build: build.id,
                as_of: (build.position != until).then_some(until),
                plan: build.plan,
            },
        );
    }
    let catalog = catalog.serving(columns);
    Ok((Some(catalog), Reads::new(Some(until), live)))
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
        let builds = builds(tx, name).await?;
        let newest = builds.last();
        if newest.is_some_and(|newest| newest.plan == plan) {
            continue;
        }
        let json = serde_json::to_value(&plan).expect("a plan is plain data");
        if let Some(newest) = newest.filter(|_| keeps_events) {
            // What it has read so far is what the new plan would make of it.
            let sql = "UPDATE projection_builds SET plan = $2 WHERE id = $1";
            tx.execute(sql, &[&newest.id, &json]).await?;
            continue;
        }
        if let [_, unfinished] = &builds[..] {
            clear(tx, unfinished.id).await?;
        }
        let sql = "INSERT INTO projection_builds (projection, defined_at, plan, is_live) \
                   VALUES ($1, $2, $3, $4) RETURNING id";
        let build = tx
            .query_one(sql, &[&name, &position, &json, &builds.is_empty()])
            .await?;
        let build: i64 = build.get(0);
        for sql in &plan.seed {
            tx.execute(sql, &[&build, &0_i64]).await?;
        }
    }
    Ok(())
}

/// The builds of the projection `name`, the live one first, held until `tx` ends.
async fn builds(tx: &Transaction<'_>, name: &str) -> Result<Vec<Build>> {
    let sql = "SELECT id, plan, position, error FROM projection_builds \
               WHERE projection = $1 ORDER BY id FOR UPDATE";
    tx.query(sql, &[&name]).await?.iter().map(build).collect()
}

fn build(row: &tokio_postgres::Row) -> Result<Build> {
    let plan: Value = row.get(1);
    Ok(Build {
        id: row.get(0),
        plan: serde_json::from_value(plan).expect("written by replan"),
        position: row.get(2),
        error: row.get(3),
    })
}

/// What [`move_on`] did to a projection.
#[derive(Default)]
struct Moved {
    has_more: bool,
    /// Its live build, and the position of that.
    live: Option<(i64, i64)>,
    stopped: Vec<Stop>,
}

/// An event that a build stopped at: its position, its type, and why.
type Stop = (i64, String, Diagnostic);

/// Moves the builds of the projection `name` on by a batch.
async fn move_on(tx: &Transaction<'_>, name: &str) -> Result<Moved> {
    let builds = builds(tx, name).await?;
    let sql = "SELECT coalesce(max(position), 0) FROM events";
    let head: i64 = tx.query_one(sql, &[]).await?.get(0);
    let mut moved = Moved::default();
    for mut build in builds {
        if build.error.is_none() && build.position < head {
            moved.stopped.extend(read(tx, &mut build, head).await?);
        }
        moved.has_more |= build.error.is_none() && build.position < head;
        match moved.live {
            None => moved.live = Some((build.id, build.position)),
            Some((_, position)) if build.position >= position && build.error.is_none() => {
                forget(tx, name, build.id).await?;
                let sql = "UPDATE projection_builds SET is_live = TRUE WHERE id = $1";
                tx.execute(sql, &[&build.id]).await?;
                moved.live = Some((build.id, build.position));
            }
            Some(_) => {}
        }
    }
    Ok(moved)
}

/// Reads a batch of the events up to `head` into `build`. One that a statement fails on stops
/// it at the event before.
async fn read(tx: &Transaction<'_>, build: &mut Build, head: i64) -> Result<Option<Stop>> {
    let sql = "SELECT position, event FROM events WHERE position > $1 AND position <= $2 \
               AND ($3::text[] IS NULL OR event = ANY($3)) ORDER BY position LIMIT $4";
    let events = tx
        .query(sql, &[&build.position, &head, &build.plan.events, &BATCH])
        .await?;
    let is_last = events.len() < BATCH.try_into().expect("small");
    let mut stopped = None;
    for event in events {
        let position: i64 = event.get(0);
        let mut problem = attempt(tx, &build.plan.step, &[&build.id, &position]).await?;
        if problem.is_some() && !build.plan.explained.is_empty() {
            problem = attempt(tx, &build.plan.explained, &[&build.id, &position]).await?;
        }
        if let Some(problem) = problem {
            build.position = position - 1;
            build.error = Some(format!("at the event {position}: {problem}"));
            stopped = Some((position, event.get(1), problem));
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
    Ok(stopped)
}

/// Drops the builds of the projection `name` other than `kept`.
async fn forget(tx: &Transaction<'_>, name: &str, kept: i64) -> Result<()> {
    for build in builds(tx, name).await? {
        if build.id != kept {
            clear(tx, build.id).await?;
        }
    }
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
