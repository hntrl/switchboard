//! The log as a read-only MCP Events server: every event type can be polled or streamed.
//! A cursor is a position.

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use switchboard_dialect::ast::{BinaryOp, Expr, ExprKind, Literal, Select, Statement};
use switchboard_dialect::catalog::{Catalog, EventType};
use switchboard_dialect::types::{Const, Type};
use switchboard_dialect::{Diagnostic, bind, event_name, expression, ident, parse};
use switchboard_store::{MAX_ROWS, Outcome, Store};
use tokio::sync::watch;

use crate::rpc::{self, Error};
use crate::schema;

/// How long to wait before polling again.
const NEXT_POLL_MS: u64 = 5000;
/// How often a stream with nothing to say says so.
const HEARTBEAT: Duration = Duration::from_secs(15);
/// How often a stream looks for events that another process appended.
const RECHECK: Duration = Duration::from_secs(1);

type Result<T> = std::result::Result<T, Error>;

/// Answers `events/list`.
pub async fn list(store: &Store) -> Result<Value> {
    let catalog = catalog(store).await?;
    let events: Vec<Value> = catalog.events().map(|event| descriptor(event)).collect();
    Ok(json!({ "resultType": "complete", "events": events }))
}

fn descriptor(event: &EventType) -> Value {
    let version = event.latest();
    let mut descriptor = json!({
        "name": event.name,
        "delivery": ["poll", "push"],
        "inputSchema": schema::arguments(version),
        "payloadSchema": schema::payload(version),
    });
    if let Some(description) = &version.description {
        descriptor["description"] = description.as_str().into();
    }
    descriptor
}

/// Answers `events/poll`.
pub async fn poll(store: &Store, params: Value) -> Result<Value> {
    let max = match &params["maxEvents"] {
        Value::Null => MAX_ROWS,
        max => max
            .as_u64()
            .filter(|max| *max > 0)
            .ok_or_else(|| Error::invalid("`maxEvents` has to be a positive integer"))?,
    };
    let (mut tail, truncated) = Tail::open(store, params).await?;
    let (events, has_more) = tail.read(store, max.min(MAX_ROWS)).await?;
    Ok(json!({
        "resultType": "complete",
        "events": events,
        "cursor": tail.cursor(),
        "truncated": truncated,
        "hasMore": has_more,
        "nextPollMs": NEXT_POLL_MS,
    }))
}

/// An `events/stream`: the messages to send, in order.
pub struct Stream {
    tail: Tail,
    truncated: bool,
    opened: bool,
    appended: watch::Receiver<i64>,
    /// There may be events to read now.
    behind: bool,
    ended: bool,
}

/// A notification's method and params.
pub type Message = (&'static str, Value);

impl Stream {
    pub async fn open(store: &Store, params: Value) -> Result<Self> {
        let appended = store.appended();
        let (tail, truncated) = Tail::open(store, params).await?;
        Ok(Self {
            tail,
            truncated,
            opened: false,
            appended,
            behind: true,
            ended: false,
        })
    }

    /// The next messages, once there are any. `None` once the event type is gone or changed.
    pub async fn next(&mut self, store: &Store) -> Result<Option<Vec<Message>>> {
        if self.ended {
            return Ok(None);
        }
        if !self.opened {
            self.opened = true;
            let active = json!({
                "cursor": self.tail.cursor(),
                "truncated": self.truncated,
                "heartbeatMs": HEARTBEAT.as_millis(),
            });
            return Ok(Some(vec![("notifications/events/active", active)]));
        }
        let heartbeat = tokio::time::sleep(HEARTBEAT);
        tokio::pin!(heartbeat);
        loop {
            if !self.behind {
                tokio::select! {
                    () = &mut heartbeat => {
                        let heartbeat = json!({ "cursor": self.tail.cursor() });
                        return Ok(Some(vec![("notifications/events/heartbeat", heartbeat)]));
                    }
                    // The sender is the store's, which outlives this.
                    _ = self.appended.changed() => {}
                    () = tokio::time::sleep(RECHECK) => {}
                }
            }
            self.appended.borrow_and_update();
            let (events, has_more) = match self.tail.read(store, MAX_ROWS).await {
                Err(error) if error.code != rpc::INTERNAL => {
                    self.ended = true;
                    let terminated = json!({ "error": error });
                    return Ok(Some(vec![("notifications/events/terminated", terminated)]));
                }
                read => read?,
            };
            self.behind = has_more;
            if !events.is_empty() {
                let messages = events.into_iter();
                let messages = messages.map(|event| ("notifications/events/event", event));
                return Ok(Some(messages.collect()));
            }
        }
    }
}

/// A place in the log, and which events to read after it.
struct Tail {
    event: String,
    /// The event type's columns at the start.
    columns: Vec<(String, Type)>,
    /// The equality arguments, as conditions to add to a WHERE.
    filter: String,
    /// The `_where` argument.
    condition: Option<Expr>,
    position: i64,
}

impl Tail {
    /// Starts where `params` say, and says whether that skips events after their cursor.
    async fn open(store: &Store, params: Value) -> Result<(Self, bool)> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Params {
            name: String,
            #[serde(default)]
            arguments: Option<Map<String, Value>>,
            #[serde(default)]
            cursor: Option<String>,
            #[serde(default)]
            max_age_ms: Option<u32>,
        }
        let params: Params =
            serde_json::from_value(params).map_err(|error| Error::invalid(error.to_string()))?;
        let catalog = catalog(store).await?;
        let mut events = catalog.events();
        let Some(event) = events.find(|event| event.name == params.name) else {
            return Err(Error::no_event(&params.name));
        };
        let head = first(
            store,
            "SELECT _position FROM log ORDER BY _position DESC LIMIT 1",
        )
        .await?;
        let head = head.unwrap_or_default();
        let mut arguments = params.arguments.unwrap_or_default();
        let condition = match arguments.shift_remove(schema::WHERE) {
            None => None,
            Some(Value::String(text)) => Some(expression(&text).map_err(invalid)?),
            Some(_) => return Err(Error::invalid("`_where` has to be a string")),
        };
        let filter = filter(event, arguments)?;
        let columns = event.latest().columns.iter();
        let mut tail = Self {
            event: event.name.clone(),
            columns: columns
                .map(|column| (column.name.clone(), column.ty))
                .collect(),
            filter,
            condition,
            position: head,
        };
        bind::select(&catalog, &tail.select(event, 1)?).map_err(invalid)?;
        let Some(cursor) = params.cursor else {
            return Ok((tail, false));
        };
        let after = cursor
            .parse()
            .ok()
            .filter(|after| (0..=head).contains(after));
        let after = after.ok_or_else(|| Error::invalid(format!("no such cursor: {cursor}")))?;
        tail.position = after;
        let Some(age) = params.max_age_ms else {
            return Ok((tail, false));
        };
        let oldest = Timestamp::now() - SignedDuration::from_millis(age.into());
        let old = format!(
            "SELECT _position FROM log WHERE _position > {after} AND _recorded_at < '{oldest}' \
             ORDER BY _position DESC LIMIT 1"
        );
        let skipped = first(store, &old).await?;
        tail.position = skipped.unwrap_or(after);
        Ok((tail, skipped.is_some()))
    }

    fn cursor(&self) -> String {
        self.position.to_string()
    }

    /// The next events, at most `max`, and whether there are more.
    async fn read(&mut self, store: &Store, max: u64) -> Result<(Vec<Value>, bool)> {
        // Looked up each time: the type may have a new version, or be gone.
        let catalog = catalog(store).await?;
        let mut events = catalog.events();
        let Some(event) = events.find(|event| event.name == self.event) else {
            return Err(Error::no_event(&self.event));
        };
        let columns = &event.latest().columns;
        let kept = |(name, ty): &(String, Type)| {
            columns
                .iter()
                .any(|column| column.name == *name && column.ty == *ty)
        };
        if !self.columns.iter().all(kept) {
            return Err(Error::changed(&self.event));
        }
        let select = self.select(event, max)?;
        let rows = rows(store, select).await.map_err(|error| match error {
            // The condition can fail on an event, such as with a cast.
            switchboard_store::Error::Rejected(problem) if self.condition.is_some() => {
                invalid(problem)
            }
            error => internal(error),
        })?;
        let has_more = rows.len() as u64 == max;
        let events = rows.into_iter().map(|mut data| {
            let position = data
                .shift_remove("_position")
                .and_then(|value| value.as_i64());
            self.position = position.expect("every event has a position");
            let occurred_at = data.shift_remove("_occurred_at").unwrap_or_default();
            let recorded_at = data.shift_remove("_recorded_at").unwrap_or_default();
            let at = if occurred_at.is_null() {
                recorded_at
            } else {
                occurred_at
            };
            json!({
                // `_id` is unique only within a writer.
                "eventId": self.cursor(),
                "name": self.event,
                "timestamp": timestamp(at),
                "data": data,
                "cursor": self.cursor(),
            })
        });
        Ok((events.collect(), has_more))
    }

    /// The next events of `event`, at most `max`.
    fn select(&self, event: &EventType, max: u64) -> Result<Select> {
        let columns = event.latest().columns.iter();
        let columns: String = columns
            .map(|column| format!(", {}", ident(&column.name)))
            .collect();
        let mut select = parsed(&format!(
            "SELECT _position, _occurred_at, _recorded_at{columns} FROM {} \
             WHERE _position > {}{} ORDER BY _position LIMIT {max}",
            event_name(&self.event),
            self.position,
            self.filter,
        ))?;
        // Joined as it was parsed, so it can't get out of its place, and errors point into it.
        if let (Some(filter), Some(condition)) = (&mut select.filter, &self.condition) {
            *filter = Expr::from(ExprKind::Binary {
                op: BinaryOp::And,
                left: filter.clone(),
                right: condition.clone(),
            });
        }
        Ok(select)
    }
}

/// A time from a row, as the protocol spells it.
fn timestamp(at: Value) -> String {
    match Const::from_json(at, Type::Timestamptz) {
        Ok(Const::Timestamptz(at)) => at.to_string(),
        other => unreachable!("every event has a time, not {other:?}"),
    }
}

/// `arguments` as conditions, to add to a WHERE.
fn filter(event: &EventType, arguments: Map<String, Value>) -> Result<String> {
    let mut filter = String::new();
    for (name, value) in arguments {
        let mut columns = schema::filterable(event.latest());
        let Some(column) = columns.find(|column| column.name == name) else {
            return Err(Error::invalid(format!("there's no argument `{name}`")));
        };
        let literal = literal(value, column.ty)
            .map_err(|problem| Error::invalid(format!("`{name}` is {}: {problem}", column.ty)))?;
        filter.push_str(&format!(" AND {} = {literal}", ident(&name)));
    }
    Ok(filter)
}

fn literal(value: Value, ty: Type) -> std::result::Result<Literal, String> {
    let value = Const::from_json(value, ty).map_err(|problem| problem.to_string())?;
    Ok(match value.to_json() {
        Some(Value::Bool(value)) => Literal::Bool(value),
        Some(Value::String(text)) => Literal::String(text),
        Some(Value::Number(number)) => match number.as_i64() {
            Some(number) => Literal::Int(number),
            None => Literal::Float(number.as_f64().unwrap_or(f64::NAN)),
        },
        _ => return Err("got null".to_owned()),
    })
}

async fn catalog(store: &Store) -> Result<std::sync::Arc<Catalog>> {
    store.catalog().await.map_err(internal)
}

/// The position in the only row of `select`, if there is one.
async fn first(store: &Store, select: &str) -> Result<Option<i64>> {
    let rows = rows(store, parsed(select)?).await.map_err(internal)?;
    Ok(rows.first().and_then(|row| row["_position"].as_i64()))
}

async fn rows(store: &Store, select: Select) -> switchboard_store::Result<Vec<Map<String, Value>>> {
    // A SELECT appends nothing, so it has no caller to record.
    match store.execute("", &Statement::Select(select)).await? {
        Outcome::Rows { rows, .. } => Ok(rows),
        outcome => unreachable!("a SELECT returns rows, not {outcome:?}"),
    }
}

fn parsed(select: &str) -> Result<Select> {
    match parse(select).map_err(internal)?.remove(0) {
        Statement::Select(select) => Ok(select),
        other => unreachable!("a SELECT, not {other}"),
    }
}

fn invalid(problem: Diagnostic) -> Error {
    Error::invalid(problem.to_string())
}

fn internal(error: impl std::fmt::Display) -> Error {
    Error {
        code: rpc::INTERNAL,
        message: error.to_string(),
        data: Value::Null,
    }
}
