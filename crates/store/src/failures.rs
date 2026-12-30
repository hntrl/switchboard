//! What fails while the layer works by itself, recorded in the log as `system.error`.

use serde_json::{Map, Value};
use switchboard_dialect::SqlState;

use crate::LAYER;
use crate::error::{Error, Result};
use crate::events::{NewEvent, Writer};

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
    /// The event it failed on: where that is, if it's in the log.
    pub position: Option<i64>,
    pub event: Option<&'a str>,
    pub event_id: Option<&'a str>,
    pub key: Option<&'a str>,
    /// The event as it was received, if it isn't in the log.
    pub payload: Option<&'a Value>,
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
            position: None,
            event: None,
            event_id: None,
            key: None,
            payload: None,
        }
    }

    fn data(&self) -> Map<String, Value> {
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
        ];
        let columns = columns.into_iter();
        let columns = columns.filter_map(|(name, value)| Some((name.to_owned(), value?)));
        columns.collect()
    }
}

/// Appends `failure`, once if it has an `id`. A failure on a `system.error` isn't recorded:
/// that could fail the same way, for ever.
pub(crate) async fn record(
    writer: &mut Writer<'_>,
    id: Option<&str>,
    failure: Failure<'_>,
) -> Result<()> {
    if failure.event == Some(ERROR) {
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
        occurred_at: None,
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
