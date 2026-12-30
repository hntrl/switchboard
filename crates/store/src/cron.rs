//! Ticks: the events that `FROM CRON(…)` reads, appended when a subscription's schedule comes
//! up.
//!
//! What's due follows from the clock, the live subscriptions and the ticks in the log, and a
//! tick's id is its schedule and time. So whoever looks, and however often, each is there once.

use std::collections::HashMap;

use deadpool_postgres::Transaction;
use jiff::Timestamp;
use serde_json::{Map, Value};
use switchboard_dialect::TICKED;
use switchboard_dialect::ast::{Cron, Source};
use switchboard_dialect::types::Const;

use crate::error::Result;
use crate::events::{NewEvent, Writer};
use crate::{LAYER, Store};

struct Tick {
    id: String,
    cron: Cron,
    at: Timestamp,
}

impl Store {
    /// Appends the ticks that are due at `now`. After a while without, that's only the last
    /// one of each schedule.
    pub async fn tick(&self, now: Timestamp) -> Result<()> {
        let mut client = self.connection().await?;
        // Without the writer's lock, as there's rarely one.
        let tx = client.transaction().await?;
        let is_due = !self.due(&tx, now).await?.is_empty();
        tx.commit().await?;
        if !is_due {
            return Ok(());
        }
        let mut writer = Writer::begin(client.transaction().await?, LAYER).await?;
        self.append_due(&mut writer, now).await?;
        self.commit(writer).await
    }

    /// [`Self::tick`], in the transaction of `writer`.
    pub(crate) async fn append_due(&self, writer: &mut Writer<'_>, now: Timestamp) -> Result<()> {
        for Tick { id, cron, at } in self.due(&writer.tx, now).await? {
            let data = [
                ("schedule", Value::from(cron.schedule.value)),
                ("time_zone", cron.time_zone.value.into()),
                (
                    "scheduled_at",
                    Const::Timestamptz(at).to_json().expect("not NULL"),
                ),
            ];
            let tick = NewEvent {
                event: TICKED,
                version: 1,
                id: Some(&id),
                data: Map::from_iter(data.map(|(name, value)| (name.to_owned(), value))),
                occurred_at: Some(at),
                in_response_to: &[],
            };
            writer.append_as(LAYER, tick).await?;
        }
        Ok(())
    }

    /// The last time of each live subscription's schedule, in order, unless it was before the
    /// subscription had that schedule or its tick is in the log.
    async fn due(&self, tx: &Transaction<'_>, now: Timestamp) -> Result<Vec<Tick>> {
        let catalog = self.catalog.current(tx).await?.catalog.clone();
        let crons = catalog
            .subscriptions()
            .filter_map(|s| match s.query.from.as_slice() {
                [Source::Cron(cron)] => Some((&s.name, cron)),
                _ => None,
            });
        let crons: Vec<_> = crons.collect();
        if crons.is_empty() {
            return Ok(Vec::new());
        }
        let sql = "SELECT name, defined_at FROM subscriptions";
        let rows = tx.query(sql, &[]).await?;
        let defined: HashMap<String, Timestamp> =
            rows.iter().map(|row| (row.get(0), row.get(1))).collect();
        let mut due: Vec<Tick> = Vec::new();
        for (name, cron) in crons {
            let latest = cron.latest(now);
            let Some(at) = latest.filter(|at| defined.get(name).is_some_and(|from| at > from))
            else {
                continue;
            };
            let id = format!("{} {} {at}", cron.schedule.value, cron.time_zone.value);
            let sql = "SELECT FROM events WHERE appended_by = $1 AND id = $2";
            if due.iter().any(|tick| tick.id == id)
                || tx.query_opt(sql, &[&LAYER, &id]).await?.is_some()
            {
                continue;
            }
            let cron = cron.clone();
            due.push(Tick { id, cron, at });
        }
        due.sort_by_key(|tick| tick.at);
        Ok(due)
    }
}
