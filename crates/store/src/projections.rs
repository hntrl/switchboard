//! Projections: the statements that change one, and the projector that keeps its rows.
//!
//! A projection's rows belong to a build, which reads the log once, in order, by the plan it
//! started with. A change to what the plan says replaces it with another build, from the first
//! event, and reads are refused until that has caught up.
//!
//! A build reads the rows of the projections in its query from their builds, so they have to be
//! at the same event. Those that read each other are a team, which has one position. A new
//! build can't start in the team of one that has read the log already. It gets a team of its
//! own with a copy of that one, and joins the other team, without the copy, when it's as far.
//!
//! Whoever changes a team, its builds or their rows holds its row in `projection_teams`, and
//! takes several in the order of their ids. Only a catalog change makes a team.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use deadpool_postgres::{ClientWrapper, Transaction};
use serde_json::Value;
use switchboard_compiler::{self as compiler, Live, Plan, Projections, Reads};
use switchboard_dialect::Diagnostic;
use switchboard_dialect::ast::{self, Source, Statement};
use switchboard_dialect::catalog::{Catalog, Change};

use crate::error::{Error, Result};
use crate::events::{NewEvent, Writer};
use crate::failures::{self, Failure};
use crate::statements::Outcome;
use crate::subscriptions::attempt;
use crate::{LAYER, Store, catalog};

/// A team's `position` is the last event its builds have read. One that failed stays at
/// `stopped_at`, and has no `inputs` any more. `inputs` are the builds that a plan's inputs are
/// read from, in its order, and `defined_at` is the catalog event that started a build. Until
/// it has read that one, it's rebuilding.
const TABLES: &str = "
CREATE TABLE IF NOT EXISTS projection_teams (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  position bigint NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS projection_builds (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  projection text NOT NULL,
  is_copy boolean NOT NULL,
  team bigint NOT NULL REFERENCES projection_teams,
  inputs bigint[] NOT NULL,
  defined_at bigint NOT NULL,
  plan jsonb NOT NULL,
  stopped_at bigint,
  error text
);
CREATE UNIQUE INDEX IF NOT EXISTS projection_builds_projection
  ON projection_builds (projection) WHERE NOT is_copy;
CREATE INDEX IF NOT EXISTS projection_builds_team ON projection_builds (team);
";

/// How many events a team reads in one transaction.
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
    projection: String,
    is_copy: bool,
    team: i64,
    inputs: Vec<i64>,
    plan: Plan,
    position: i64,
    defined_at: i64,
    error: Option<String>,
}

impl Build {
    /// What the plan's statements call its builds.
    fn builds(&self) -> Vec<i64> {
        [self.id].iter().chain(&self.inputs).copied().collect()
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
            Change::Projected(projection) | Change::DroppedProjection(projection) => {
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
    /// read. A team that Postgres fails on doesn't hold up the others. Live reads hear from this
    /// what other processes did.
    pub async fn project(&self) -> Result<bool> {
        self.is_at(self.head().await?);
        let client = self.connection().await?;
        let sql = "SELECT projection, team FROM projection_builds WHERE NOT is_copy";
        let builds = client.query(sql, &[]).await?;
        drop(client);
        let names: BTreeSet<String> = builds.iter().map(|build| build.get(0)).collect();
        let teams: BTreeSet<i64> = builds.iter().map(|build| build.get(1)).collect();
        self.projected.send_if_modified(|projected| {
            let before = projected.len();
            projected.retain(|name, _| names.contains(name));
            projected.len() < before
        });
        let mut has_more = false;
        for team in teams {
            has_more |= match self.advance(team).await {
                Ok(has_more) => has_more,
                Err(error) if error.is_outage() => return Err(error),
                // The others don't depend on it.
                Err(error) => {
                    self.record_stuck(team, &error).await?;
                    false
                }
            };
        }
        Ok(has_more)
    }

    /// Records that Postgres won't move `team` on: for the first of its projections, once for
    /// where that is, as others can join it there.
    async fn record_stuck(&self, team: i64, error: &Error) -> Result<()> {
        let sql = "SELECT build.projection, build.id, team.position FROM projection_builds AS build \
                   JOIN projection_teams AS team ON team.id = build.team WHERE team.id = $1 \
                   ORDER BY build.is_copy, build.error IS NOT NULL, build.id LIMIT 1";
        let client = self.connection().await?;
        let Some(row) = client.query_opt(sql, &[&team]).await? else {
            // It has joined another, or its projections are gone.
            return Ok(());
        };
        drop(client);
        let (name, build, position): (String, i64, i64) = (row.get(0), row.get(1), row.get(2));
        let id = format!("projection {name} {build}@{position}");
        let (code, error) = (error.code(), error.to_string());
        let failure = Failure::new("projection", &name, "retrying", &code, &error);
        self.record(&id, failure).await
    }

    /// Moves `team` on by a batch, or up to a team it joins then, and records the projections
    /// that stop. Says whether there's more.
    async fn advance(&self, team: i64) -> Result<bool> {
        let mut client = self.connection().await?;
        let tx = client.transaction().await?;
        let mut moved = move_on(&tx, team).await?;
        if moved.stopped.is_empty() {
            tx.commit().await?;
        } else {
            // Again, holding the log first, as whoever changes a projection does.
            tx.rollback().await?;
            let mut writer = self.begin(client.transaction().await?, LAYER).await?;
            moved = move_on(&writer.tx, team).await?;
            for stop in &moved.stopped {
                let (code, error) = (&stop.problem.code, &stop.problem.message);
                let failure = Failure {
                    position: Some(stop.position),
                    event: Some(&stop.event),
                    ..Failure::new("projection", &stop.projection, "stopped", code, error)
                };
                failures::record(&mut writer, None, failure).await?;
            }
            // The record is for the other projections to read.
            moved.has_more = true;
            self.commit(writer).await?;
        }
        self.projected.send_if_modified(|seen| {
            let mut has_moved = false;
            for build in moved.builds.iter().filter(|build| !build.is_copy) {
                let now = (build.id, build.position);
                has_moved |= seen.insert(build.projection.clone(), now) != Some(now);
            }
            has_moved
        });
        Ok(moved.has_more)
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
                    while let Some(team) = self.behind(name, position).await? {
                        self.advance(team).await?;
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

    /// The team of the projection `name`, if that can't be read yet or isn't at `position`. One
    /// that isn't there is for the binder to find.
    async fn behind(&self, name: &str, position: i64) -> Result<Option<i64>> {
        let sql = format!("{BUILDS} WHERE build.projection = $1 AND NOT build.is_copy");
        let client = self.connection().await?;
        let Some(row) = client.query_opt(&sql, &[&name]).await? else {
            return Ok(None);
        };
        let build = build(&row);
        if build.position >= position.max(build.defined_at) {
            return Ok(None);
        }
        match &build.error {
            Some(error) => Err(stopped(name, error)),
            None => Ok(Some(build.team)),
        }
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

/// Keeps every projection where it is until `tx` ends, if `select` reads one. It's for a
/// transaction that writes, whose statements don't share a snapshot, and `committed` is where the
/// log was when it started. It holds all the teams, as a catalog change does: taking more of them
/// for a later statement would be out of order.
pub(crate) async fn hold_for(
    tx: &Transaction<'_>,
    select: &ast::Select,
    committed: i64,
) -> Result<()> {
    if select.as_of.is_some() {
        return Ok(());
    }
    let names: Vec<&str> = projections(select).collect();
    let sql = "SELECT projection FROM projection_builds \
               WHERE projection = ANY($1) AND NOT is_copy AND ($2::int8 IS NULL OR defined_at > $2)";
    if tx.query(sql, &[&names, &None::<i64>]).await?.is_empty() {
        return Ok(());
    }
    hold(tx, None).await?;
    match tx.query(sql, &[&names, &Some(committed)]).await?.first() {
        Some(row) => Err(unbuilt(row.get(0))),
        None => Ok(()),
    }
}

/// Waiting for it in the same call wouldn't help, and the position of its definition is undone
/// with this error, so this is another one than [`rebuilding`].
fn unbuilt(name: &str) -> Error {
    let problem = format!(
        "the projection `{name}` can't be read in the call that defines or rebuilds it: it reads \
         only what's committed"
    );
    Error::Rejected(
        Diagnostic::new(problem, None).hint("send this SELECT by itself, in the next call"),
    )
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
        Diagnostic::new(format!("the projection `{name}` stopped: {error}"), None).hint(
            "change the one that failed, with a query that handles that: \
             `ALTER PROJECTION … AS SELECT …`",
        ),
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
        let sql = format!("{BUILDS} WHERE build.projection = $1 AND NOT build.is_copy");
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
    // The ones that are further on are worked out from the log. So is one that stopped while
    // those it reads went on, since its rows' sources are kept with theirs.
    found.retain(|_, build| {
        Some(build.position) == until && build.inputs.len() == build.plan.inputs.len()
    });
    let live = found.into_iter().map(|(name, build)| {
        let builds = build.builds();
        let plan = build.plan;
        (name, Live { builds, plan })
    });
    Ok(Reads::new(until, live.collect()))
}

/// Starts new builds of the projections whose plans `changes` to `before` change, and of those
/// that read them, given the position of the last catalog event for the changes. The builds of
/// dropped ones go.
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
    let mut plans = Vec::new();
    for projection in after.projections() {
        let name = projection.name.as_str();
        plans.push((name, compiler::plan(&after.projected(&name.into())?.query)));
    }
    // One that reads another has all of its inputs, and it, so this puts inputs first.
    plans.sort_by_key(|(_, plan)| plan.inputs.len());

    hold(tx, None).await?;
    let builds = builds(tx, None).await?;
    let mut old: BTreeMap<&str, &Build> = BTreeMap::new();
    for build in builds.iter().filter(|build| !build.is_copy) {
        old.insert(&build.projection, build);
    }
    let mut rebuilt: BTreeSet<&str> = BTreeSet::new();
    for (name, plan) in &plans {
        let reads_rebuilt = plan.inputs.iter().any(|i| rebuilt.contains(i.as_str()));
        match old.get(name) {
            Some(old) if old.plan == *plan && !reads_rebuilt => {}
            Some(_) if keeps_events => {
                // What it has read so far is what the new plan would make of it.
                let sql = "UPDATE projection_builds SET plan = $2 WHERE projection = $1";
                tx.execute(sql, &[name, &json(plan)]).await?;
            }
            _ => drop(rebuilt.insert(name)),
        }
    }
    let kept = |name: &str| plans.iter().any(|(n, _)| *n == name) && !rebuilt.contains(name);
    let gone = old.values().filter(|old| !kept(&old.projection));
    let gone: Vec<i64> = gone.map(|old| old.id).collect();
    if gone.is_empty() && rebuilt.is_empty() {
        return Ok(());
    }
    clear(tx, &gone).await?;
    start(tx, &plans, &rebuilt, position).await?;
    drop_copies(tx, None).await?;
    split(tx).await
}

/// Starts builds of the projections `rebuilt`, and copies of the others that they read, all in
/// one team. `plans` has inputs first.
async fn start(
    tx: &Transaction<'_>,
    plans: &[(&str, Plan)],
    rebuilt: &BTreeSet<&str>,
    position: i64,
) -> Result<()> {
    let sql = "INSERT INTO projection_teams DEFAULT VALUES RETURNING id";
    let team: i64 = tx.query_one(sql, &[]).await?.get(0);
    let read = plans.iter().filter(|(name, _)| rebuilt.contains(name));
    let read: BTreeSet<&str> = read
        .flat_map(|(_, plan)| plan.inputs.iter().map(String::as_str))
        .collect();
    let mut started: BTreeMap<&str, i64> = BTreeMap::new();
    for (name, plan) in plans {
        let is_copy = !rebuilt.contains(name);
        if is_copy && !read.contains(name) {
            continue;
        }
        let inputs: Vec<i64> = plan.inputs.iter().map(|i| started[i.as_str()]).collect();
        let sql = "INSERT INTO projection_builds \
                   (projection, is_copy, team, inputs, defined_at, plan) \
                   VALUES ($1, $2, $3, $4, $5, $6) RETURNING id";
        let row = tx
            .query_one(
                sql,
                &[name, &is_copy, &team, &inputs, &position, &json(plan)],
            )
            .await?;
        let id: i64 = row.get(0);
        started.insert(name, id);
        let builds: Vec<i64> = [id].into_iter().chain(inputs).collect();
        for sql in &plan.seed {
            tx.execute(sql, &[&builds, &0_i64]).await?;
        }
    }
    let started: Vec<i64> = started.into_values().collect();
    tx.execute(compiler::SWEEP, &[&started, &0_i64]).await?;
    Ok(())
}

fn json(plan: &Plan) -> Value {
    serde_json::to_value(plan).expect("a plan is plain data")
}

const BUILDS: &str = "SELECT build.id, build.projection, build.is_copy, build.team, build.inputs, \
     build.plan, coalesce(build.stopped_at, team.position), build.defined_at, build.error \
     FROM projection_builds AS build JOIN projection_teams AS team ON team.id = build.team";

fn build(row: &tokio_postgres::Row) -> Build {
    let plan: Value = row.get(5);
    Build {
        id: row.get(0),
        projection: row.get(1),
        is_copy: row.get(2),
        team: row.get(3),
        inputs: row.get(4),
        plan: serde_json::from_value(plan).expect("written by replan"),
        position: row.get(6),
        defined_at: row.get(7),
        error: row.get(8),
    }
}

/// The builds of `team`, or all of them, inputs first.
async fn builds(tx: &Transaction<'_>, team: Option<i64>) -> Result<Vec<Build>> {
    let sql = format!("{BUILDS} WHERE $1::int8 IS NULL OR build.team = $1 ORDER BY build.id");
    let mut builds: Vec<Build> = tx.query(&sql, &[&team]).await?.iter().map(build).collect();
    builds.sort_by_key(|build| build.plan.inputs.len());
    Ok(builds)
}

/// Holds `teams`, or all of them, until `tx` ends.
async fn hold(tx: &Transaction<'_>, teams: Option<&[i64]>) -> Result<()> {
    let sql = "SELECT id FROM projection_teams WHERE $1::int8[] IS NULL OR id = ANY($1) \
               ORDER BY id FOR UPDATE";
    tx.query(sql, &[&teams]).await?;
    Ok(())
}

async fn position(tx: &Transaction<'_>, team: i64) -> Result<Option<i64>> {
    let sql = "SELECT position FROM projection_teams WHERE id = $1";
    let row = tx.query_opt(sql, &[&team]).await?;
    Ok(row.map(|row| row.get(0)))
}

/// The first team, and its position, that has a build `team` keeps a copy of. `team` doesn't go
/// past that. A build that stopped is left out: the copy will stop there too.
async fn ahead(tx: &Transaction<'_>, team: i64) -> Result<Option<(i64, i64)>> {
    let sql = "SELECT other.id, other.position FROM projection_builds AS copy \
               JOIN projection_builds AS build ON build.projection = copy.projection \
               AND NOT build.is_copy AND build.error IS NULL \
               JOIN projection_teams AS other ON other.id = build.team \
               WHERE copy.team = $1 AND copy.is_copy ORDER BY other.position, other.id LIMIT 1";
    let row = tx.query_opt(sql, &[&team]).await?;
    Ok(row.map(|row| (row.get(0), row.get(1))))
}

/// What [`move_on`] did to a team.
#[derive(Default)]
struct Moved {
    has_more: bool,
    builds: Vec<Build>,
    stopped: Vec<Stop>,
}

/// A projection that failed on an event. What reads it stops too, and so does a copy of it, but
/// that's the same failure.
struct Stop {
    projection: String,
    position: i64,
    event: String,
    problem: Diagnostic,
}

/// Moves `team` on by a batch, or up to a team it joins then.
async fn move_on(tx: &Transaction<'_>, team: i64) -> Result<Moved> {
    // Joining holds up the other team, so that one is taken only when it's near.
    let near = match (position(tx, team).await?, ahead(tx, team).await?) {
        (Some(at), Some((other, position))) if position - at <= BATCH => Some(other),
        _ => None,
    };
    let teams: Vec<i64> = [team].into_iter().chain(near).collect();
    hold(tx, Some(&teams)).await?;
    let Some(mut at) = position(tx, team).await? else {
        // It has joined another.
        return Ok(Moved {
            has_more: true,
            ..Moved::default()
        });
    };
    let mut builds = builds(tx, Some(team)).await?;
    let mut stopped = Vec::new();
    let sql = "SELECT coalesce(max(position), 0) FROM events";
    let head: i64 = tx.query_one(sql, &[]).await?.get(0);
    let ahead = ahead(tx, team).await?;
    let until = ahead.map_or(head, |(_, position)| position.min(head));
    let joins = ahead.filter(|(other, _)| near == Some(*other));
    let from = at;
    while at < until {
        at = read(tx, &mut builds, at, until, &mut stopped).await?;
        if joins.is_none() {
            break;
        }
    }
    if at > from {
        let sql = "UPDATE projection_teams SET position = $2 WHERE id = $1";
        tx.execute(sql, &[&team, &at]).await?;
        drop_copies(tx, Some(team)).await?;
    }
    if let Some((other, _)) = joins {
        join(tx, team, other).await?;
    }
    let is_running = builds.iter().any(|build| build.error.is_none());
    Ok(Moved {
        has_more: is_running && (at < head || ahead.is_some()),
        builds,
        stopped,
    })
}

/// Reads a batch of the events after `at` and up to `until` into a team's `builds`, and returns
/// how far that got. An event that a build's statements fail on stops it at the event before,
/// with those that read it.
async fn read(
    tx: &Transaction<'_>,
    builds: &mut [Build],
    at: i64,
    until: i64,
    stopped: &mut Vec<Stop>,
) -> Result<i64> {
    let running = builds.iter().filter(|build| build.error.is_none());
    let mut types: Option<BTreeSet<&str>> = Some(BTreeSet::new());
    for build in running {
        types = types
            .zip(build.plan.events.as_ref())
            .map(|(mut types, more)| {
                types.extend(more.iter().map(String::as_str));
                types
            });
    }
    let types: Option<Vec<&str>> = types.map(|types| types.into_iter().collect());
    let sql = "SELECT position, event FROM events WHERE position > $1 AND position <= $2 \
               AND ($3::text[] IS NULL OR event = ANY($3)) ORDER BY position LIMIT $4";
    let events = tx.query(sql, &[&at, &until, &types, &BATCH]).await?;
    let is_last = events.len() < BATCH.try_into().expect("small");
    let mut at = at;
    for event in &events {
        at = event.get(0);
        stopped.extend(step(tx, builds, at, event.get(1)).await?);
    }
    if is_last {
        at = until;
    }
    for build in builds.iter_mut().filter(|build| build.error.is_none()) {
        build.position = at;
    }
    Ok(at)
}

/// Reads the event at `position`, an `event`, into a team's `builds`, and returns the projections
/// that failed on it.
async fn step(
    tx: &Transaction<'_>,
    builds: &mut [Build],
    position: i64,
    event: &str,
) -> Result<Vec<Stop>> {
    let mut stopped = Vec::new();
    let mut failed: Vec<(i64, String)> = Vec::new();
    let mut dropping: Vec<i64> = Vec::new();
    for build in builds.iter_mut().filter(|build| build.error.is_none()) {
        let types = build.plan.events.as_ref();
        if types.is_some_and(|types| !types.iter().any(|ty| ty == event)) {
            continue;
        }
        let input = failed.iter().find(|(id, _)| build.inputs.contains(id));
        let error = if let Some((_, name)) = input {
            format!("it reads `{name}`, which stopped at the event {position}")
        } else {
            let ids = build.builds();
            let mut problem = attempt(tx, &build.plan.step, &[&ids, &position]).await?;
            if problem.is_some() && !build.plan.explained.is_empty() {
                problem = attempt(tx, &build.plan.explained, &[&ids, &position]).await?;
            }
            let Some(problem) = problem else {
                if build.plan.drops_rows {
                    dropping.push(build.id);
                }
                continue;
            };
            let error = format!("at the event {position}: {problem}");
            if !build.is_copy {
                stopped.push(Stop {
                    projection: build.projection.clone(),
                    position,
                    event: event.to_owned(),
                    problem,
                });
            }
            failed.push((build.id, build.projection.clone()));
            error
        };
        build.position = position - 1;
        let sql = "UPDATE projection_builds SET stopped_at = $2, error = $3, inputs = '{}' \
                   WHERE id = $1";
        tx.execute(sql, &[&build.id, &build.position, &error])
            .await?;
        build.error = Some(error);
    }
    if !dropping.is_empty() {
        let sweep = tx.prepare_cached(compiler::SWEEP).await?;
        tx.execute(&sweep, &[&dropping, &position]).await?;
    }
    Ok(stopped)
}

/// Moves `team`'s builds into the team `other`, which is at the same position. What reads a
/// copy there or here of a build that the other has reads that one from now on.
async fn join(tx: &Transaction<'_>, team: i64, other: i64) -> Result<()> {
    let sql = "UPDATE projection_builds SET team = $2 WHERE team = $1";
    tx.execute(sql, &[&team, &other]).await?;
    let sql = "DELETE FROM projection_teams WHERE id = $1";
    tx.execute(sql, &[&team]).await?;
    let builds = builds(tx, Some(other)).await?;
    let mut shared: BTreeMap<&str, &Build> = BTreeMap::new();
    for build in builds.iter().filter(|build| build.error.is_none()) {
        let first = shared.entry(&build.projection).or_insert(build);
        if first.is_copy {
            *first = build;
        }
    }
    for build in builds.iter().filter(|build| build.error.is_none()) {
        let inputs = build.plan.inputs.iter();
        let inputs: Vec<i64> = inputs.map(|input| shared[input.as_str()].id).collect();
        if inputs != build.inputs {
            let sql = "UPDATE projection_builds SET inputs = $2 WHERE id = $1";
            tx.execute(sql, &[&build.id, &inputs]).await?;
        }
    }
    drop_copies(tx, Some(other)).await
}

/// Drops the copies in `team`, or in all of them, that no projection reads any more.
async fn drop_copies(tx: &Transaction<'_>, team: Option<i64>) -> Result<()> {
    let sql = "SELECT copy.id FROM projection_builds AS copy \
               WHERE copy.is_copy AND ($1::int8 IS NULL OR copy.team = $1) AND NOT EXISTS (\
               SELECT 1 FROM projection_builds AS build \
               WHERE NOT build.is_copy AND copy.id = ANY(build.inputs))";
    let copies = tx.query(sql, &[&team]).await?;
    let copies: Vec<i64> = copies.iter().map(|copy| copy.get(0)).collect();
    clear(tx, &copies).await
}

/// Splits the teams whose builds have nothing in common any more, and removes those that have
/// no builds.
async fn split(tx: &Transaction<'_>) -> Result<()> {
    let mut parts: Vec<(i64, BTreeSet<i64>)> = Vec::new();
    for build in builds(tx, None).await? {
        let mut part: BTreeSet<i64> = build.builds().into_iter().collect();
        parts.retain(|(_, other)| {
            let is_apart = other.is_disjoint(&part);
            if !is_apart {
                part.extend(other);
            }
            is_apart
        });
        parts.push((build.team, part));
    }
    let mut seen = BTreeSet::new();
    for (team, part) in parts {
        if !seen.insert(team) {
            let part: Vec<i64> = part.into_iter().collect();
            let sql = "WITH new AS (INSERT INTO projection_teams (position) \
                       SELECT position FROM projection_teams WHERE id = $1 RETURNING id) \
                       UPDATE projection_builds AS build SET team = new.id FROM new \
                       WHERE build.id = ANY($2)";
            tx.execute(sql, &[&team, &part]).await?;
        }
    }
    let sql = "DELETE FROM projection_teams AS team WHERE NOT EXISTS (\
               SELECT 1 FROM projection_builds AS build WHERE build.team = team.id)";
    tx.execute(sql, &[]).await?;
    Ok(())
}

async fn clear(tx: &Transaction<'_>, builds: &[i64]) -> Result<()> {
    if builds.is_empty() {
        return Ok(());
    }
    for sql in [
        "DELETE FROM projection_builds WHERE id = ANY($1)",
        "DELETE FROM projection_rows WHERE build = ANY($1)",
        "DELETE FROM projection_sources WHERE build = ANY($1)",
    ] {
        tx.execute(sql, &[&builds]).await?;
    }
    Ok(())
}
