//! What fails while the layer works by itself, recorded in the log as `system.error`.

use jiff::Timestamp;
use serde_json::{Map, Value};
use switchboard_dialect::SqlState;

use crate::error::{Error, Result};
use crate::events::{NewEvent, Writer};
use crate::{LAYER, Store};

const ERROR: &str = "system.error";

/// One failure. Its fields are the columns of `system.error`.
#[derive(Debug)]
pub(crate) struct Failure<'a> {
    /// The sort of thing that failed, such as `subscription`.
    pub kind: &'static str,
    /// The name of the thing that failed.
    pub name: &'a str,
    /// What came of it, such as `event_skipped`.
    pub outcome: &'static str,
    /// Why it failed.
    pub code: &'a SqlState,
    pub error: &'a str,
    /// When, if that was a while ago.
    pub occurred_at: Option<Timestamp>,
    /// The event it failed on: where that is, if it's in the log.
    pub position: Option<i64>,
    pub event: Option<&'a str>,
    pub event_id: Option<&'a str>,
    pub key: Option<&'a str>,
    /// The event as it was received, if it isn't in the log.
    pub payload: Option<&'a Value>,
    /// The delivery that failed, if that's what did.
    pub delivery: Option<Delivery<'a>>,
}

#[derive(Debug)]
pub(crate) struct Delivery<'a> {
    pub positions: &'a [i64],
    /// The type of each of those.
    pub events: &'a [String],
    /// How many times it has failed, with this one.
    pub attempts: i32,
    /// Whether that was the last time.
    pub parked: bool,
}

impl<'a> Failure<'a> {
    pub fn new(
        kind: &'static str,
        name: &'a str,
        outcome: &'static str,
        code: &'a SqlState,
        error: &'a str,
    ) -> Self {
        Self {
            kind,
            name,
            outcome,
            code,
            error,
            occurred_at: None,
            position: None,
            event: None,
            event_id: None,
            key: None,
            payload: None,
            delivery: None,
        }
    }

    fn data(&self) -> Map<String, Value> {
        let delivery = self.delivery.as_ref();
        let columns = [
            ("kind", Some(self.kind.into())),
            ("name", Some(self.name.into())),
            ("outcome", Some(self.outcome.into())),
            ("code", Some(self.code.as_str().into())),
            // Postgres text can't hold NUL, and the error quotes what it's about.
            ("error", Some(self.error.replace('\0', "").into())),
            ("position", self.position.map(Value::from)),
            ("event", self.event.map(Value::from)),
            ("event_id", self.event_id.map(Value::from)),
            ("key", self.key.map(Value::from)),
            ("payload", self.payload.cloned()),
            ("positions", delivery.map(|d| d.positions.into())),
            ("attempts", delivery.map(|d| d.attempts.into())),
            ("parked", delivery.map(|d| d.parked.into())),
        ];
        let columns = columns.into_iter();
        let columns = columns.filter_map(|(name, value)| Some((name.to_owned(), value?)));
        columns.collect()
    }
}

/// Whether one of the service's loops works. When it fails, that's recorded once, and as soon as
/// Postgres lets it: usually Postgres is why.
#[derive(Debug)]
pub struct Outage {
    name: &'static str,
    began: Option<Began>,
}

#[derive(Debug)]
struct Began {
    at: Timestamp,
    code: SqlState,
    error: String,
    is_recorded: bool,
}

impl Outage {
    /// For the loop called `name`.
    pub fn new(name: &'static str) -> Self {
        Self { name, began: None }
    }

    /// Notes how the loop's last round went.
    pub async fn note<T>(&mut self, store: &Store, went: &Result<T>) {
        if let (Err(error), None) = (went, &self.began) {
            eprintln!("the {} loop fails, and tries again: {error}", self.name);
            self.began = Some(Began {
                at: Timestamp::now(),
                code: error.code(),
                error: error.to_string(),
                is_recorded: false,
            });
        }
        let Some(began) = &mut self.began else {
            return;
        };
        if !began.is_recorded {
            let id = format!("service {} {}", self.name, began.at);
            let failure = Failure {
                occurred_at: Some(began.at),
                ..Failure::new("service", self.name, "retrying", &began.code, &began.error)
            };
            began.is_recorded = store.record(&id, failure).await.is_ok();
        }
        if went.is_ok() && began.is_recorded {
            self.began = None;
        }
    }
}

impl Store {
    /// Appends `failure` in a transaction of its own, once for each `id`.
    pub(crate) async fn record(&self, id: &str, failure: Failure<'_>) -> Result<()> {
        let mut client = self.connection().await?;
        // Without the writer's lock, as it's usually there already.
        let sql = "SELECT FROM events WHERE appended_by = $1 AND id = $2";
        if client.query_opt(sql, &[&LAYER, &id]).await?.is_some() {
            return Ok(());
        }
        let mut writer = Writer::begin(client.transaction().await?, LAYER).await?;
        record(&mut writer, Some(id), failure).await?;
        self.commit(writer).await
    }
}

/// Appends `failure`, once if it has an `id`. A failure on a `system.error`, or on a delivery that
/// has one, isn't recorded: that could fail the same way, for ever.
pub(crate) async fn record(
    writer: &mut Writer<'_>,
    id: Option<&str>,
    failure: Failure<'_>,
) -> Result<()> {
    let delivered = failure.delivery.iter().flat_map(|delivery| delivery.events);
    let mut on = delivered.map(String::as_str).chain(failure.event);
    if on.any(|event| event == ERROR) {
        return Ok(());
    }
    if let Some(id) = id
        && writer.existing_as(LAYER, id).await?.is_some()
    {
        return Ok(());
    }
    let event = |data| NewEvent {
        event: ERROR,
        version: 1,
        id,
        data,
        occurred_at: failure.occurred_at,
        in_response_to: &[],
    };
    match writer.try_append_as(LAYER, event(failure.data())).await {
        // Whatever Postgres won't take is in the payload.
        Err(Error::Rejected(problem)) if failure.payload.is_some() => {
            let error = format!(
                "{}, and its payload can't be kept: {}",
                failure.error, problem.message
            );
            let failure = Failure {
                error: &error,
                payload: None,
                ..failure
            };
            writer.append_as(LAYER, event(failure.data())).await?;
        }
        recorded => {
            recorded?;
        }
    }
    Ok(())
}
