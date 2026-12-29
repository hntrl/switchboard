//! Leases: a key goes to one worker at a time, until it acks or its lease ends.
//!
//! Nothing here writes to the log except parking a key.

use std::time::Duration;

use deadpool_postgres::Transaction;
use jiff::Timestamp;
use serde_json::{Map, Value, json};
use switchboard_compiler as compiler;
use switchboard_dialect::ast::Run;
use switchboard_dialect::bound;
use tokio_postgres::types::ToSql;

use crate::error::{Error, Result};
use crate::events::{NewEvent, Writer};
use crate::statements::{self, MAX_ROWS};
use crate::{Store, subscriptions};

const PARKED: &str = "system.key.parked";

/// Who appends a [`PARKED`] event.
const LAYER: &str = "switchboard";

/// How long after its last call a worker is forgotten. `system.targets` counts one as online
/// for less.
const FORGET_AFTER: &str = "interval '1 hour'";

type Object = Map<String, Value>;

/// One delivery: a key's next events, held by one worker.
#[derive(Debug, Clone)]
pub struct Lease {
    pub id: String,
    /// For the run the delivery starts. It shows which delivery that is, and can't end it.
    pub token: String,
    pub key: String,
    /// The subscription the key belongs to. It's another one after `DELIVER TO CURRENT`.
    pub origin: String,
    /// Every option of the subscription, as it is for these events.
    pub options: Value,
    /// 1 the first time these events are delivered.
    pub attempt: i32,
    pub leased_until: Timestamp,
    /// Where the events are in the log. A redelivery has the same ones first.
    pub positions: Vec<i64>,
    /// What the subscription's query selects from each, in `_position` order.
    pub events: Vec<Object>,
}

/// The ids of what `held`, a row of `subscription_keys`, was given.
const DELIVERED: &str = "ARRAY(SELECT events.id \
    FROM subscription_events AS delivered JOIN events USING (position) \
    WHERE delivered.subscription = held.subscription AND delivered.key = held.key \
    AND position <= leased_through ORDER BY position)";

/// What a lease's token stands for.
#[derive(Debug, Clone)]
pub struct Running {
    pub run: Run,
    /// Whom the run works for.
    pub target: String,
    /// The ids of the events that were delivered.
    pub events: Vec<String>,
}

impl Store {
    /// Leases up to `limit` keys of `subscription` that have events waiting, to `worker`, for
    /// `duration`.
    pub async fn take(
        &self,
        worker: &str,
        subscription: &str,
        limit: u32,
        duration: Duration,
    ) -> Result<Vec<Lease>> {
        self.expire().await?;
        let mut client = self.connection().await?;
        let tx = client.transaction().await?;
        let problem = self.route(&tx, subscription).await?;
        // Read once its row is held, so an ALTER can't come between it and the queue.
        let definition = subscriptions::subscription(&self.catalog, &tx, subscription).await?;
        let folded = self.catalog.current(&tx).await?;
        let bound = definition.bind(&folded.catalog)?;
        saw(&tx, worker, &definition.deliver_to).await?;
        let quiet = definition.coalesce_after.map(f64::from);
        let taken = tx
            .query(
                "UPDATE subscription_keys AS held SET lease = gen_random_uuid()::text, \
                 token = gen_random_uuid()::text, \
                 leased_by = $2, leased_until = clock_timestamp() + $3 * interval '1 second', \
                 error = NULL \
                 FROM (SELECT key FROM subscription_keys AS waiting WHERE subscription = $1 \
                 AND next IS NOT NULL AND lease IS NULL AND NOT parked \
                 AND ($4::float8 IS NULL \
                 OR last_event <= clock_timestamp() - $4 * interval '1 second') \
                 ORDER BY next LIMIT $5 FOR UPDATE SKIP LOCKED) AS free \
                 WHERE held.subscription = $1 AND held.key = free.key \
                 RETURNING held.key, lease, leased_until, attempts, token",
                &[
                    &subscription,
                    &worker,
                    &duration.as_secs_f64(),
                    &quiet,
                    &i64::from(limit),
                ],
            )
            .await?;
        let batch = if quiet.is_some() { MAX_ROWS } else { 1 };
        let mut leases = Vec::with_capacity(taken.len());
        for row in taken {
            let attempts: i32 = row.get(3);
            let lease = Lease {
                id: row.get(1),
                token: row.get(4),
                key: row.get(0),
                origin: definition.origin().to_owned(),
                options: Value::Null,
                attempt: attempts + 1,
                leased_until: row.get(2),
                positions: Vec::new(),
                events: Vec::new(),
            };
            let sql = "SELECT position FROM subscription_events \
                       WHERE subscription = $1 AND key = $2 ORDER BY position LIMIT $3";
            let waiting = tx
                .query(sql, &[&subscription, &lease.key, &batch.cast_signed()])
                .await?;
            let positions: Vec<i64> = waiting.iter().map(|row| row.get(0)).collect();
            let sql = "UPDATE subscription_keys SET leased_through = $2 WHERE lease = $1";
            tx.execute(sql, &[&lease.id, &positions.last()]).await?;
            let delivered = deliver(&tx, &bound, &positions).await?;
            let delivered = delivered.and_then(|(events, values)| {
                let mut set = definition.options.clone();
                set.extend(values);
                let options = folded
                    .catalog
                    .delivery_options(&definition.deliver_to, &set)?;
                Ok((events, set, options))
            });
            match delivered {
                Ok((events, set, options)) => {
                    let sql = "UPDATE subscription_keys SET options = $2 WHERE lease = $1";
                    tx.execute(sql, &[&lease.id, &Value::Object(set)]).await?;
                    leases.push(Lease {
                        options,
                        positions,
                        events,
                        ..lease
                    });
                }
                // It's about this key's own events, so only this key stops.
                Err(problem) => fail(&tx, &lease.id, &problem).await?,
            }
        }
        tx.commit().await?;
        // Keys that were ready before the subscription got stuck still go out.
        match problem {
            Some(problem) if leases.is_empty() => Err(Error::rejected(format!(
                "the subscription's query fails on an event: {problem}"
            ))),
            _ => Ok(leases),
        }
    }

    /// The run that `token` was given to, until its lease ends or, once that's acked, the run does.
    pub async fn running(&self, token: &str) -> Result<Running> {
        let mut client = self.connection().await?;
        let tx = client.transaction().await?;
        let sql = format!(
            "SELECT subscription, key, {DELIVERED}, options, NULL AS target \
             FROM subscription_keys AS held WHERE token = $1 AND lease IS NOT NULL \
             UNION ALL SELECT subscription, key, events, options, target \
             FROM runs WHERE token = $1"
        );
        let row = tx.query_opt(&sql, &[&token]).await?;
        let row = row.ok_or(Error::LeaseEnded)?;
        let target = match row.get(4) {
            Some(target) => target,
            None => {
                let name = row.get(0);
                let definition = subscriptions::subscription(&self.catalog, &tx, name).await?;
                definition.deliver_to.clone()
            }
        };
        let Value::Object(options) = row.get(3) else {
            unreachable!("`take` stores an object");
        };
        Ok(Running {
            run: Run {
                subscription: row.get(0),
                key: row.get(1),
                options,
            },
            target,
            events: row.get(2),
        })
    }

    /// Moves the key past the events `lease` delivered, and frees it. The run they started keeps
    /// its token until `release`, or until it isn't extended any more.
    pub async fn ack(&self, lease: &str) -> Result<()> {
        let mut client = self.connection().await?;
        let tx = client.transaction().await?;
        // Held before the queue is read: an event queued in between would be missed.
        let sql = "SELECT subscription, key, leased_through FROM subscription_keys \
                   WHERE lease = $1 FOR UPDATE";
        let Some(row) = tx.query_opt(sql, &[&lease]).await? else {
            // Asked again, such as when the first answer got lost.
            let sql = "SELECT FROM runs WHERE lease = $1";
            let acked = tx.query_opt(sql, &[&lease]).await?;
            return acked.map(|_| ()).ok_or(Error::LeaseEnded);
        };
        let (subscription, key, through): (String, String, i64) =
            (row.get(0), row.get(1), row.get(2));
        let definition = subscriptions::subscription(&self.catalog, &tx, &subscription).await?;
        let sql = format!(
            "INSERT INTO runs \
             (lease, token, worker, target, subscription, key, options, events, ends_at) \
             SELECT lease, token, leased_by, $2, subscription, key, options, {DELIVERED}, \
             leased_until FROM subscription_keys AS held WHERE lease = $1"
        );
        tx.execute(&sql, &[&lease, &definition.deliver_to]).await?;
        let sql = "DELETE FROM subscription_events \
                   WHERE subscription = $1 AND key = $2 AND position <= $3";
        tx.execute(sql, &[&subscription, &key, &through]).await?;
        tx.execute(
            "UPDATE subscription_keys SET lease = NULL, position = $3, attempts = 0, \
             error = NULL, next = (SELECT min(position) FROM subscription_events \
             WHERE subscription = $1 AND key = $2) WHERE subscription = $1 AND key = $2",
            &[&subscription, &key, &through],
        )
        .await?;
        tx.commit().await?;
        self.wake();
        Ok(())
    }

    /// Makes `lease` last `duration` from now, or the run's token if it's acked.
    pub async fn extend(&self, lease: &str, duration: Duration) -> Result<Timestamp> {
        let mut client = self.connection().await?;
        let tx = client.transaction().await?;
        let row = tx
            .query_opt(
                "UPDATE subscription_keys \
                 SET leased_until = clock_timestamp() + $2 * interval '1 second' \
                 WHERE lease = $1 RETURNING leased_until, subscription, leased_by",
                &[&lease, &duration.as_secs_f64()],
            )
            .await?;
        let until = if let Some(row) = row {
            let definition = subscriptions::subscription(&self.catalog, &tx, row.get(1)).await?;
            saw(&tx, row.get(2), &definition.deliver_to).await?;
            row.get(0)
        } else {
            let sql = "UPDATE runs SET ends_at = clock_timestamp() + $2 * interval '1 second' \
                       WHERE lease = $1 RETURNING ends_at, target, worker";
            let row = tx
                .query_opt(sql, &[&lease, &duration.as_secs_f64()])
                .await?;
            let row = row.ok_or(Error::LeaseEnded)?;
            saw(&tx, row.get(2), row.get(1)).await?;
            row.get(0)
        };
        tx.commit().await?;
        Ok(until)
    }

    /// Frees the key without moving it. With an `error` it counts as a failed attempt. If `lease`
    /// is acked, this ends its run's token instead.
    pub async fn release(&self, lease: &str, error: Option<&str>) -> Result<()> {
        let mut client = self.connection().await?;
        let tx = client.transaction().await?;
        let sql = "DELETE FROM runs WHERE lease = $1";
        if tx.execute(sql, &[&lease]).await? > 0 {
            return Ok(tx.commit().await?);
        }
        if let Some(error) = error {
            fail(&tx, lease, error).await?;
        } else {
            let sql = "UPDATE subscription_keys SET lease = NULL WHERE lease = $1";
            ended(tx.execute(sql, &[&lease]).await?)?;
        }
        tx.commit().await?;
        drop(client);
        self.expire().await?;
        self.wake();
        Ok(())
    }

    /// Ends the leases and tokens that ran out, and parks the keys that are out of attempts.
    pub async fn expire(&self) -> Result<()> {
        const EXPIRED: &str = "lease IS NOT NULL AND leased_until <= clock_timestamp()";
        let mut client = self.connection().await?;
        let sql = "DELETE FROM runs WHERE ends_at <= clock_timestamp()";
        client.execute(sql, &[]).await?;
        let sql = format!("SELECT EXISTS (SELECT FROM subscription_keys WHERE {EXPIRED})");
        let row = client.query_one(&sql, &[]).await?;
        if !row.get::<_, bool>(0) {
            return Ok(());
        }
        let mut writer = Writer::begin(client.transaction().await?, LAYER).await?;
        let folded = self.catalog.current(&writer.tx).await?;
        let sql = format!(
            "UPDATE subscription_keys AS held SET lease = NULL, attempts = attempts + 1 \
             FROM (SELECT subscription, key FROM subscription_keys WHERE {EXPIRED} \
             FOR UPDATE SKIP LOCKED) AS expired \
             WHERE held.subscription = expired.subscription AND held.key = expired.key \
             RETURNING held.subscription, held.key, attempts, error, leased_through"
        );
        for row in writer.tx.query(&sql, &[]).await? {
            let (name, key, attempts): (String, String, i32) = (row.get(0), row.get(1), row.get(2));
            let definition = folded.catalog.subscription(&name.as_str().into())?;
            // An ALTER since then can leave nothing to park.
            let sql = "SELECT coalesce(array_agg(position ORDER BY position), '{}') \
                       FROM subscription_events \
                       WHERE subscription = $1 AND key = $2 AND position <= $3";
            let stopped_at = writer
                .tx
                .query_one(sql, &[&name, &key, &row.get::<_, i64>(4)])
                .await?;
            let positions: Vec<i64> = stopped_at.get(0);
            if attempts.unsigned_abs() < definition.max_attempts || positions.is_empty() {
                continue;
            }
            let sql = "UPDATE subscription_keys SET parked = TRUE \
                       WHERE subscription = $1 AND key = $2";
            writer.tx.execute(sql, &[&name, &key]).await?;
            let error: Option<String> = row.get(3);
            let data = json!({
                "subscription": name,
                "key": key,
                "positions": positions,
                "error": error.unwrap_or_else(|| "the lease ran out".to_owned()),
                "attempts": attempts,
            });
            let Value::Object(data) = data else {
                unreachable!("built as an object above");
            };
            let event = NewEvent {
                event: PARKED,
                version: 1,
                id: None,
                data,
                occurred_at: None,
                in_response_to: &[],
            };
            writer.append(event).await?;
        }
        let sql = format!("DELETE FROM workers WHERE seen_at < clock_timestamp() - {FORGET_AFTER}");
        writer.tx.execute(&sql, &[]).await?;
        self.commit(writer).await
    }
}

/// What `subscription` selects at `positions`, with the options that get their value
/// there, or why it can't.
async fn deliver(
    tx: &Transaction<'_>,
    subscription: &bound::Subscription,
    positions: &[i64],
) -> Result<Result<(Vec<Object>, Object), String>> {
    let params: &[&(dyn ToSql + Sync)] = &[&positions];
    tx.batch_execute("SAVEPOINT deliver").await?;
    let found = tx.query(&compiler::deliver(subscription), params).await;
    match found.map_err(Error::from) {
        Ok(found) => {
            let query = &subscription.query;
            let options = match found.last().map(|row| row.get(query.outputs.len())) {
                Some(Value::Object(options)) => options,
                _ => Map::new(),
            };
            Ok(Ok((statements::rows(query, &found)?, options)))
        }
        Err(Error::Rejected(problem)) => {
            tx.batch_execute("ROLLBACK TO SAVEPOINT deliver").await?;
            Ok(Err(problem.message))
        }
        Err(error) => Err(error),
    }
}

/// Runs `lease` out now, because of `error`.
async fn fail(tx: &Transaction<'_>, lease: &str, error: &str) -> Result<()> {
    // Postgres text can't hold NUL.
    let error = error.replace('\0', "");
    let sql = "UPDATE subscription_keys SET leased_until = clock_timestamp(), error = $2 \
               WHERE lease = $1";
    ended(tx.execute(sql, &[&lease, &error]).await?)
}

fn ended(leases: u64) -> Result<()> {
    if leases == 0 {
        return Err(Error::LeaseEnded);
    }
    Ok(())
}

/// Notes that `worker` is serving `target`.
async fn saw(tx: &Transaction<'_>, worker: &str, target: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO workers (target, worker, seen_at) VALUES ($1, $2, clock_timestamp()) \
         ON CONFLICT (target, worker) DO UPDATE SET seen_at = excluded.seen_at",
        &[&target, &worker],
    )
    .await?;
    Ok(())
}
