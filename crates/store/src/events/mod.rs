//! The `events` table: one log ordered by `_position`, appended by one writer.

use deadpool_postgres::{ClientWrapper, Transaction};
use jiff::Timestamp;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::error::{Error, Result};

const TABLE: &str = "
CREATE TABLE IF NOT EXISTS events (
  position bigint PRIMARY KEY,
  event text NOT NULL,
  version int NOT NULL,
  id text NOT NULL,
  data jsonb NOT NULL,
  occurred_at timestamptz,
  recorded_at timestamptz NOT NULL,
  appended_by text NOT NULL,
  in_response_to text[] NOT NULL,
  UNIQUE (appended_by, id)
);
CREATE INDEX IF NOT EXISTS events_by_type ON events (event, position);
";

/// The advisory lock a writer holds until it commits.
const WRITER_LOCK: i64 = 0x0073_7762; // "swb"

pub(crate) async fn create_table(client: &mut ClientWrapper) -> Result<()> {
    let tx = client.transaction().await?;
    // `IF NOT EXISTS` still races between two sessions.
    lock(&tx).await?;
    tx.batch_execute(TABLE).await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn lock(tx: &Transaction<'_>) -> Result<()> {
    tx.execute("SELECT pg_advisory_xact_lock($1)", &[&WRITER_LOCK])
        .await?;
    Ok(())
}

pub(crate) struct NewEvent<'a> {
    pub event: &'a str,
    pub version: u32,
    /// Generated when the writer doesn't supply one.
    pub id: Option<&'a str>,
    pub data: Map<String, Value>,
    pub occurred_at: Option<Timestamp>,
    pub in_response_to: &'a [String],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Appended {
    pub id: String,
    pub position: i64,
    /// The caller had already appended this id, so nothing was added.
    pub duplicate: bool,
}

/// The log's one writer, for the length of a transaction. Other writers wait for it to
/// commit, so positions have no gaps and become visible in order, and anything read through
/// `tx` stays true until then.
pub(crate) struct Writer<'a> {
    pub tx: Transaction<'a>,
    caller: &'a str,
    head: i64,
}

impl<'a> Writer<'a> {
    pub async fn begin(tx: Transaction<'a>, caller: &'a str) -> Result<Self> {
        lock(&tx).await?;
        let head = tx
            .query_one("SELECT coalesce(max(position), 0) FROM events", &[])
            .await?
            .get(0);
        Ok(Self { tx, caller, head })
    }

    /// The log's last position.
    pub fn head(&self) -> i64 {
        self.head
    }

    /// The position the next event gets.
    pub fn next_position(&self) -> i64 {
        self.head + 1
    }

    /// The event this caller already appended as `id`.
    pub async fn existing(&self, id: &str) -> Result<Option<Appended>> {
        self.existing_as(self.caller, id).await
    }

    /// [`Self::existing`], for someone else.
    pub async fn existing_as(&self, caller: &str, id: &str) -> Result<Option<Appended>> {
        let row = self
            .tx
            .query_opt(
                "SELECT position FROM events WHERE appended_by = $1 AND id = $2",
                &[&caller, &id],
            )
            .await?;
        Ok(row.map(|row| Appended {
            id: id.to_owned(),
            position: row.get(0),
            duplicate: true,
        }))
    }

    /// Appends `event`. The caller has checked [`Self::existing`].
    pub async fn append(&mut self, event: NewEvent<'_>) -> Result<Appended> {
        self.append_as(self.caller, event).await
    }

    /// [`Self::append`], as someone else.
    pub async fn append_as(&mut self, caller: &str, event: NewEvent<'_>) -> Result<Appended> {
        let id = match event.id {
            Some(id) => id.to_owned(),
            None => Uuid::now_v7().to_string(),
        };
        let position = self.next_position();
        self.tx
            .execute(
                "INSERT INTO events (position, event, version, id, data, occurred_at, \
                 recorded_at, appended_by, in_response_to) \
                 VALUES ($1, $2, $3, $4, $5, $6, clock_timestamp(), $7, $8)",
                &[
                    &position,
                    &event.event,
                    &event.version.cast_signed(),
                    &id,
                    &Value::Object(event.data),
                    &event.occurred_at,
                    &caller,
                    &event.in_response_to,
                ],
            )
            .await?;
        self.head = position;
        Ok(Appended {
            id,
            position,
            duplicate: false,
        })
    }

    /// [`Self::append_as`], undone by itself if Postgres refuses the event, so the transaction
    /// goes on.
    pub async fn try_append_as(&mut self, caller: &str, event: NewEvent<'_>) -> Result<Appended> {
        self.tx.batch_execute("SAVEPOINT append").await?;
        let appended = self.append_as(caller, event).await;
        let end = match &appended {
            Ok(_) => "RELEASE SAVEPOINT append",
            Err(Error::Rejected(_)) => "ROLLBACK TO SAVEPOINT append; RELEASE SAVEPOINT append",
            Err(_) => return appended,
        };
        self.tx.batch_execute(end).await?;
        appended
    }

    /// Commits, and returns the log's last position.
    pub async fn commit(self) -> Result<i64> {
        self.tx.commit().await?;
        Ok(self.head)
    }
}
