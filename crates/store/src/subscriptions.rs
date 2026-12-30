//! Subscriptions: a queue of matching events per key, and the statements that change it.
//!
//! Each subscription reads the log once, in order, and queues the events that match under
//! their key. Whoever does so holds its `subscriptions` row. To avoid deadlocks, a
//! transaction takes the writer's lock first, then that row, then rows of keys.
//!
//! An event that the query fails on is skipped, and recorded in the same transaction. That
//! takes the writer's lock, so whoever meets one without it starts over with it.

use std::collections::HashMap;

use deadpool_postgres::{ClientWrapper, Transaction};
use jiff::Timestamp;
use serde_json::{Value, json};
use switchboard_compiler as compiler;
use switchboard_dialect::ast::{self, Source, Statement};
use switchboard_dialect::bound::{self, View};
use switchboard_dialect::catalog::{Change, Subscription};
use switchboard_dialect::{Diagnostic, event_name};

use crate::catalog::{self, Cache};
use crate::error::{Error, Result};
use crate::events::{NewEvent, Writer};
use crate::statements::Outcome;
use crate::{LAYER, Store};

/// What's appended when a subscription's query fails on an event.
const FAILED: &str = "system.query.failed";

/// How many events are read in one transaction once the query has failed on one of them.
const BATCH: i64 = 100;

/// `subscriptions.position` is the last event that was read, and `defined_at` is when its
/// definition last changed: its schedule, if it has one, ticks for times after that. A key's
/// `next` is the first of its `subscription_events`, and its `position` is the last event it got
/// past. After a failed attempt it isn't leased before `retry_at`. `runs` has the deliveries
/// that were acked and are still going. `deliveries` has a row for every lease, for
/// `system.deliveries` to show: nothing else reads it. Its indexes are constraints, because
/// CREATE INDEX locks a table that has the index already, and a call may be using it.
const TABLES: &str = "
CREATE TABLE IF NOT EXISTS subscriptions (
  name text PRIMARY KEY,
  position bigint NOT NULL,
  defined_at timestamptz NOT NULL
);
CREATE TABLE IF NOT EXISTS subscription_keys (
  subscription text NOT NULL,
  key text NOT NULL,
  position bigint NOT NULL DEFAULT 0,
  next bigint,
  last_event timestamptz NOT NULL,
  attempts int NOT NULL DEFAULT 0,
  retry_at timestamptz,
  parked boolean NOT NULL DEFAULT FALSE,
  error text,
  lease text UNIQUE,
  token text UNIQUE,
  options jsonb,
  leased_by text,
  leased_until timestamptz,
  leased_through bigint,
  PRIMARY KEY (subscription, key)
);
CREATE INDEX IF NOT EXISTS subscription_keys_waiting
  ON subscription_keys (subscription, next) WHERE next IS NOT NULL;
CREATE TABLE IF NOT EXISTS subscription_events (
  subscription text NOT NULL,
  key text NOT NULL,
  position bigint NOT NULL,
  PRIMARY KEY (subscription, key, position)
);
CREATE TABLE IF NOT EXISTS runs (
  lease text PRIMARY KEY,
  token text NOT NULL UNIQUE,
  worker text NOT NULL,
  target text NOT NULL,
  subscription text NOT NULL,
  key text NOT NULL,
  options jsonb NOT NULL,
  events text[] NOT NULL,
  ends_at timestamptz NOT NULL
);
CREATE TABLE IF NOT EXISTS deliveries (
  lease text PRIMARY KEY,
  subscription text NOT NULL,
  key text NOT NULL,
  started_at timestamptz NOT NULL,
  positions bigint[] NOT NULL,
  attempt int NOT NULL,
  target text NOT NULL,
  worker text NOT NULL,
  acked_at timestamptz,
  ended_at timestamptz,
  outcome text,
  error text,
  UNIQUE (subscription, key, started_at),
  UNIQUE (ended_at, lease)
);
CREATE TABLE IF NOT EXISTS workers (
  target text NOT NULL,
  worker text NOT NULL,
  seen_at timestamptz NOT NULL,
  PRIMARY KEY (target, worker)
);
";

pub(crate) async fn create_tables(client: &mut ClientWrapper) -> Result<()> {
    Ok(client.batch_execute(TABLES).await?)
}

impl Store {
    /// Runs a statement about a target type, a target or a subscription.
    pub(crate) async fn define(&self, caller: &str, statement: &Statement) -> Result<Outcome> {
        let mut client = self.connection().await?;
        let mut writer = Writer::begin(client.transaction().await?, caller).await?;
        let folded = self.catalog.current(&writer.tx).await?;
        let change = folded.catalog.change(statement)?;
        let (resource, name) = match &change {
            Change::TargetType(ty) | Change::Kept(ty) | Change::DroppedTargetType(ty) => {
                ("target_type", ty.name.value.clone())
            }
            Change::Target(target) | Change::DroppedTarget(target) => {
                ("target", target.name.clone())
            }
            Change::Subscribed(subscription) | Change::Unsubscribed(subscription) => {
                ("subscription", subscription.name.clone())
            }
            _ => unreachable!("Store::execute sends only these"),
        };
        let now = Timestamp::now();
        if let Change::Subscribed(_) = change {
            // They come before the definition, so it starts with the next ones.
            self.append_due(&mut writer, now).await?;
        }
        let current = folded.catalog.subscription(&name.as_str().into());
        let altered = match (&change, current) {
            (Change::Subscribed(new), Ok(old)) if new.query != old.query => {
                // Events up to here are the old query's to match.
                self.route_all(&mut writer, &old.name).await?;
                Some(new)
            }
            _ => None,
        };
        let Some((event, data)) = catalog::delivery_event(&folded.catalog, &change)? else {
            return Ok(Outcome::Defined {
                resource,
                name,
                position: None,
            });
        };
        let recorded = writer
            .append(NewEvent {
                event,
                version: 1,
                id: None,
                data,
                occurred_at: None,
                in_response_to: &[],
            })
            .await?;
        match (&change, altered) {
            (Change::Subscribed(new), altered) => {
                let from = new.from_position.map(|n| n.saturating_sub(1).cast_signed());
                // An ALTER keeps the position it finds.
                let sql = "INSERT INTO subscriptions (name, position, defined_at) \
                           VALUES ($1, $2, $3) \
                           ON CONFLICT (name) DO UPDATE SET defined_at = excluded.defined_at";
                let from = from.unwrap_or(recorded.position);
                writer.tx.execute(sql, &[&name, &from, &now]).await?;
                if altered.is_some() {
                    requeue(&mut writer, &new.bind(&folded.catalog)?, &name).await?;
                }
            }
            (Change::Unsubscribed(_), _) => {
                for sql in [
                    "DELETE FROM subscriptions WHERE name = $1",
                    "WITH gone AS (DELETE FROM subscription_keys WHERE subscription = $1 \
                     RETURNING lease) UPDATE deliveries \
                     SET ended_at = clock_timestamp(), outcome = 'dropped' \
                     FROM gone WHERE deliveries.lease = gone.lease",
                    "DELETE FROM subscription_events WHERE subscription = $1",
                ] {
                    writer.tx.execute(sql, &[&name]).await?;
                }
            }
            _ => {}
        }
        self.commit(writer).await?;
        Ok(Outcome::Defined {
            resource,
            name,
            position: Some(recorded.position),
        })
    }

    /// Runs a RESUME KEY or a SKIP EVENT.
    pub(crate) async fn recover(&self, statement: &Statement) -> Result<Outcome> {
        let (subscription, key, skipped) = match statement {
            Statement::ResumeKey { subscription, key } => (subscription, key, None),
            Statement::SkipEvent {
                subscription,
                key,
                position,
            } => (subscription, key, Some(position.cast_signed())),
            _ => unreachable!("Store::execute sends only these"),
        };
        let mut client = self.connection().await?;
        let mut writer = Writer::begin(client.transaction().await?, LAYER).await?;
        let name = &subscription.value;
        let printed = event_name(name);
        let folded = self.catalog.current(&writer.tx).await?;
        folded.catalog.subscription(subscription)?;
        self.route_all(&mut writer, name).await?;
        let tx = &writer.tx;
        let refused = |message: String| Error::Rejected(Diagnostic::new(message, None));
        let row = tx
            .query_opt(
                "SELECT parked, lease IS NOT NULL FROM subscription_keys \
                 WHERE subscription = $1 AND key = $2 FOR UPDATE",
                &[name, key],
            )
            .await?;
        let Some(row) = row else {
            return Err(Error::Rejected(
                Diagnostic::new(format!("`{printed}` has no key '{key}'"), None).hint(format!(
                    "SELECT key FROM system.keys WHERE subscription = '{name}'"
                )),
            ));
        };
        let (parked, leased): (bool, bool) = (row.get(0), row.get(1));
        if let Some(position) = skipped {
            if leased {
                return Err(refused(format!(
                    "the key '{key}' is leased, so it can't skip an event until that ends"
                )));
            }
            let sql = "DELETE FROM subscription_events \
                       WHERE subscription = $1 AND key = $2 AND position = $3";
            if tx.execute(sql, &[name, key, &position]).await? == 0 {
                return Err(refused(format!(
                    "the event at {position} isn't waiting for the key '{key}' of `{printed}`"
                )));
            }
        } else if !parked {
            return Err(refused(format!(
                "the key '{key}' of `{printed}` isn't parked"
            )));
        }
        let next = tx
            .query_one(
                "UPDATE subscription_keys SET parked = FALSE, attempts = 0, retry_at = NULL, \
                 error = NULL, position = CASE WHEN next = $3 THEN next ELSE position END, \
                 next = (SELECT min(position) FROM subscription_events \
                 WHERE subscription = $1 AND key = $2) \
                 WHERE subscription = $1 AND key = $2 RETURNING next",
                &[name, key, &skipped],
            )
            .await?
            .get(0);
        self.commit(writer).await?;
        // A parked key that's free again is work for whoever is waiting.
        self.wake();
        Ok(Outcome::Key {
            subscription: name.clone(),
            key: key.clone(),
            next,
        })
    }

    /// Queues what every subscription hasn't read yet, if `select` reads a view that counts it.
    pub(crate) async fn route_for(&self, select: &ast::Select) -> Result<()> {
        let counts = [View::Keys, View::Targets, View::Subscriptions];
        let reads = |source: &Source| {
            matches!(source, Source::Event { name, .. }
                if counts.iter().any(|view| view.name() == name.value))
        };
        if !select.from.iter().any(reads) {
            return Ok(());
        }
        let catalog = self.catalog().await?;
        let mut client = self.connection().await?;
        for subscription in catalog.subscriptions() {
            let tx = client.transaction().await?;
            let is_read = self.route(&tx, &subscription.name).await?;
            tx.commit().await?;
            if !is_read {
                self.route_past(&mut client, &subscription.name).await?;
            }
        }
        Ok(())
    }

    /// Queues the events that the subscription `name` hasn't read yet, and holds its row until
    /// `tx` ends. False if its query fails on one of them, and then nothing is queued:
    /// [`Self::route_past`] gets past it.
    pub(crate) async fn route(&self, tx: &Transaction<'_>, name: &str) -> Result<bool> {
        let Some(read) = hold(tx, name).await? else {
            // Dropped just now.
            return Ok(true);
        };
        let sql = "SELECT coalesce(max(position), 0) FROM events";
        let head: i64 = tx.query_one(sql, &[]).await?.get(0);
        if head <= read {
            return Ok(true);
        }
        let query = self.query(tx, name).await?;
        let sql = compiler::route(&query, false);
        if attempt(tx, &[sql], &[&name, &read, &head]).await?.is_some() {
            return Ok(false);
        }
        has_read(tx, name, head).await?;
        Ok(true)
    }

    /// [`Self::route`], skipping the events that the query fails on, in as many transactions as
    /// that takes.
    pub(crate) async fn route_past(&self, client: &mut ClientWrapper, name: &str) -> Result<()> {
        loop {
            let mut writer = Writer::begin(client.transaction().await?, LAYER).await?;
            let has_more = self.route_batch(&mut writer, name).await?;
            self.commit(writer).await?;
            if !has_more {
                return Ok(());
            }
        }
    }

    /// [`Self::route_past`], in the transaction of `writer`.
    pub(crate) async fn route_all(&self, writer: &mut Writer<'_>, name: &str) -> Result<()> {
        if !self.route(&writer.tx, name).await? {
            while self.route_batch(writer, name).await? {}
        }
        Ok(())
    }

    /// Queues up to a batch of events, skips the ones that the query fails on, and says whether
    /// there are more to read.
    async fn route_batch(&self, writer: &mut Writer<'_>, name: &str) -> Result<bool> {
        let Some(read) = hold(&writer.tx, name).await? else {
            return Ok(false);
        };
        let to = writer.head().min(read + BATCH);
        if to <= read {
            return Ok(false);
        }
        let query = self.query(&writer.tx, name).await?;
        let failures = run_past(&writer.tx, &query, compiler::route, name, (read, to));
        for (position, error) in failures.await? {
            record_failure(writer, name, None, position, &error).await?;
        }
        has_read(&writer.tx, name, to).await?;
        // Including what was just recorded.
        Ok(to < writer.head())
    }

    /// The query of the subscription `name`, as it is now.
    async fn query(&self, tx: &Transaction<'_>, name: &str) -> Result<bound::Subscription> {
        let subscription = subscription(&self.catalog, tx, name).await?;
        Ok(subscription.bind(&self.catalog.current(tx).await?.catalog)?)
    }
}

/// Holds the row of the subscription `name` until `tx` ends, and returns the last position it
/// read. `None` if it's gone.
async fn hold(tx: &Transaction<'_>, name: &str) -> Result<Option<i64>> {
    let sql = "SELECT position FROM subscriptions WHERE name = $1 FOR UPDATE";
    Ok(tx.query_opt(sql, &[&name]).await?.map(|row| row.get(0)))
}

async fn has_read(tx: &Transaction<'_>, name: &str, position: i64) -> Result<()> {
    let sql = "UPDATE subscriptions SET position = $2 WHERE name = $1";
    tx.execute(sql, &[&name, &position]).await?;
    Ok(())
}

/// Runs `queue`, which queues events for the subscription `name`, on the ones after `range.0` up
/// to `range.1`, except those it fails on. Returns their positions, in order, each with why.
async fn run_past(
    tx: &Transaction<'_>,
    query: &bound::Subscription,
    queue: fn(&bound::Subscription, bool) -> String,
    name: &str,
    range: (i64, i64),
) -> Result<Vec<(i64, String)>> {
    let statement = [queue(query, false)];
    let explained = [queue(query, true)];
    let mut failures = Vec::new();
    let mut ranges = vec![range];
    while let Some((after, to)) = ranges.pop() {
        let problem = attempt(tx, &statement, &[&name, &after, &to]).await?;
        if problem.is_none() {
            continue;
        }
        if to - after > 1 {
            let middle = after + (to - after) / 2;
            ranges.extend([(middle, to), (after, middle)]);
            continue;
        }
        let Some(problem) = attempt(tx, &explained, &[&name, &after, &to]).await? else {
            continue;
        };
        // One such as `1 / 0` fails without reading anything.
        let sql = compiler::reads_event(query);
        if tx.query_opt(&sql, &[&to]).await?.is_some() {
            failures.push((to, problem));
        }
    }
    Ok(failures)
}

/// Records that the query of the subscription `name` fails on the event at `position`, which
/// is skipped.
pub(crate) async fn record_failure(
    writer: &mut Writer<'_>,
    name: &str,
    key: Option<&str>,
    position: i64,
    error: &str,
) -> Result<()> {
    let sql = "SELECT event FROM events WHERE position = $1";
    let event: String = writer.tx.query_one(sql, &[&position]).await?.get(0);
    // A query over these can fail on this one too, and would never get to the end.
    if event == FAILED {
        return Ok(());
    }
    let data = json!({
        "subscription": name,
        "position": position,
        "event": event,
        "error": error,
    });
    let Value::Object(mut data) = data else {
        unreachable!("built as an object above");
    };
    if let Some(key) = key {
        data.insert("key".to_owned(), key.into());
    }
    let event = NewEvent {
        event: FAILED,
        version: 1,
        id: None,
        data,
        occurred_at: None,
        in_response_to: &[],
    };
    writer.append_as(LAYER, event).await?;
    Ok(())
}

pub(crate) async fn subscription(
    cache: &Cache,
    tx: &Transaction<'_>,
    name: &str,
) -> Result<std::sync::Arc<Subscription>> {
    let folded = cache.current(tx).await?;
    Ok(folded.catalog.subscription(&name.into())?.clone())
}

/// Runs `statements` in a savepoint, and returns why if one fails on an event.
pub(crate) async fn attempt(
    tx: &Transaction<'_>,
    statements: &[String],
    params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
) -> Result<Option<String>> {
    tx.batch_execute("SAVEPOINT attempt").await?;
    for sql in statements {
        let prepared = tx.prepare_cached(sql).await?;
        match tx.execute(&prepared, params).await.map_err(Error::from) {
            Ok(_) => {}
            Err(Error::Rejected(problem)) => {
                tx.batch_execute("ROLLBACK TO SAVEPOINT attempt; RELEASE SAVEPOINT attempt")
                    .await?;
                return Ok(Some(problem.message));
            }
            Err(error) => return Err(error),
        }
    }
    tx.batch_execute("RELEASE SAVEPOINT attempt").await?;
    Ok(None)
}

/// Matches again, by a new `query`, the events that keys haven't got past. The ones it fails on
/// are skipped.
async fn requeue(writer: &mut Writer<'_>, query: &bound::Subscription, name: &str) -> Result<()> {
    let tx = &writer.tx;
    let sql = "SELECT next FROM subscription_keys WHERE subscription = $1 FOR UPDATE";
    let keys = tx.query(sql, &[&name]).await?;
    let first = keys
        .iter()
        .filter_map(|row| row.get::<_, Option<i64>>(0))
        .min();
    let Some(first) = first else {
        return Ok(());
    };
    let sql = "DELETE FROM subscription_events WHERE subscription = $1 RETURNING position, key";
    let waiting = tx.query(sql, &[&name]).await?;
    let waiting: HashMap<i64, String> =
        waiting.iter().map(|row| (row.get(0), row.get(1))).collect();
    let sql = "SELECT position FROM subscriptions WHERE name = $1";
    let read: i64 = tx.query_one(sql, &[&name]).await?.get(0);
    let failures = run_past(tx, query, compiler::reroute, name, (first - 1, read)).await?;
    // A key that no longer stops at the same event starts over.
    tx.execute(
        "UPDATE subscription_keys AS held \
         SET next = first.position, attempts = 0, retry_at = NULL, parked = FALSE, \
         error = NULL \
         FROM (SELECT key, (SELECT min(position) FROM subscription_events AS waiting \
         WHERE waiting.subscription = $1 AND waiting.key = keys.key) AS position \
         FROM subscription_keys AS keys WHERE subscription = $1) AS first \
         WHERE held.subscription = $1 AND held.key = first.key \
         AND held.next IS DISTINCT FROM first.position",
        &[&name],
    )
    .await?;
    for (position, error) in failures {
        // Any other was done with before.
        if let Some(key) = waiting.get(&position) {
            record_failure(writer, name, Some(key), position, &error).await?;
        }
    }
    Ok(())
}
