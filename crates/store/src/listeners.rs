//! Attached MCP servers: what each listener has read so far. A listener's cursor moves in
//! the transaction that appends what it read, so a restart resumes exactly there.

use std::sync::Arc;

use deadpool_postgres::ClientWrapper;
use jiff::Timestamp;
use serde_json::{Map, Value};
use switchboard_dialect::ast::{Secret, Statement};
use switchboard_dialect::catalog::{Change, McpServer, Offer};
use switchboard_dialect::{Diagnostic, SqlState, bind};
use tokio_postgres::types::ToSql;

use crate::error::{Error, Result};
use crate::events::{NewEvent, Writer};
use crate::failures::{self, Failure};
use crate::projections::replan;
use crate::statements::{Outcome, define, record};
use crate::{LAYER, Store};

/// `since` is the position of the statement that started the listener. `listening_since` is when
/// it last began to listen, and `failing` whether it has failed since it last worked.
const TABLE: &str = "
CREATE TABLE IF NOT EXISTS mcp_listeners (
  event text PRIMARY KEY,
  server text NOT NULL,
  offered text NOT NULL,
  since bigint NOT NULL,
  cursor text,
  last_append timestamptz,
  last_gap timestamptz,
  last_skip timestamptz,
  skipped_id text,
  skip_reason text,
  status text NOT NULL,
  listening_since timestamptz,
  failing boolean NOT NULL DEFAULT FALSE,
  error text,
  refresh_error text
);

-- The log and the catalog never hold these. A token is only for the URL it was given with.
CREATE TABLE IF NOT EXISTS mcp_tokens (
  server text PRIMARY KEY,
  url text NOT NULL,
  token text NOT NULL
);
";

pub(crate) async fn create_table(client: &mut ClientWrapper) -> Result<()> {
    Ok(client.batch_execute(TABLE).await?)
}

/// One event type of an attached MCP server, and where to resume it.
#[derive(Debug, Clone)]
pub struct Listener {
    pub server: Arc<McpServer>,
    /// The server's own name for the event type.
    pub offered: String,
    /// The position of the ATTACH or REFRESH that started it.
    pub since: i64,
    pub cursor: Option<String>,
}

impl Listener {
    /// The event it appends.
    pub fn event(&self) -> String {
        self.server.event(&self.offered)
    }

    /// The writer it appends as. An upstream id is unique only within one subscription, so
    /// this names the subscription: the server, the event type and the arguments.
    fn caller(&self) -> String {
        let listen = self.server.listen.iter();
        let mut listen = listen.filter(|listen| listen.event.value == self.offered);
        let subscription = listen.next().map(ToString::to_string);
        let subscription =
            subscription.unwrap_or_else(|| switchboard_dialect::event_name(&self.offered));
        format!("mcp:{} {subscription}", self.server.name)
    }
}

/// An event as the MCP server sent it.
#[derive(Debug, Clone)]
pub struct Arrival {
    pub id: String,
    pub occurred_at: Option<Timestamp>,
    pub data: Map<String, Value>,
    /// The whole message it came in.
    pub message: Value,
}

/// An event that couldn't be stored.
#[derive(Debug, Clone)]
pub struct Skipped {
    /// The server's id for it, if it has one.
    pub id: Option<String>,
    pub code: SqlState,
    pub reason: String,
    /// The whole message it came in.
    pub message: Value,
}

/// What a listener read in one go.
#[derive(Debug, Clone, Default)]
pub struct Batch {
    /// An `Err` couldn't be read.
    pub events: Vec<Result<Arrival, Box<Skipped>>>,
    /// Where to resume after `events`. The inner `None` is an event type with no replay.
    pub cursor: Option<Option<String>>,
    /// The server skipped events before these.
    pub gap: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Listening,
    /// The server ended a stream that worked, as it may. It's shown as retrying.
    Reopening,
    Retrying,
    /// It won't try again until the server is refreshed or the service restarts.
    Stopped,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Self::Listening => "listening",
            Self::Reopening | Self::Retrying => "retrying",
            Self::Stopped => "stopped",
        }
    }
}

impl Store {
    /// Runs `statement`, an ATTACH or a REFRESH, given the event types its server offers.
    pub async fn attach(
        &self,
        caller: &str,
        statement: &Statement,
        offers: &[Offer],
    ) -> Result<Outcome> {
        let mut client = self.connection().await?;
        let mut writer = Writer::begin(client.transaction().await?, caller).await?;
        let folded = self.catalog.current(&writer.tx).await?;
        let attachment = folded.catalog.attach(statement, offers)?;
        let changes = attachment.events.iter().map(|s| folded.catalog.check(s));
        let changes = changes.collect::<Result<Vec<_>, _>>()?;
        folded.catalog.keeps_dependents(&changes)?;
        for (statement, change) in attachment.events.iter().zip(&changes) {
            define(&mut writer, &folded, statement, change).await?;
        }
        let server = attachment.server;
        let position = record(&mut writer, statement, &Change::Attached(server.clone())).await?;
        replan(&writer, &folded.catalog, &changes, position).await?;
        let events = names(&server);
        writer
            .tx
            .execute(
                "DELETE FROM mcp_listeners WHERE server = $1 AND NOT event = ANY($2)",
                &[&server.name, &events],
            )
            .await?;
        for (event, offered) in events.iter().zip(&server.events) {
            // A refresh keeps the cursor.
            writer
                .tx
                .execute(
                    "INSERT INTO mcp_listeners (event, server, offered, since, status) \
                     VALUES ($1, $2, $3, $4, 'starting') \
                     ON CONFLICT (event) DO UPDATE \
                     SET since = excluded.since, status = excluded.status, error = NULL, \
                     failing = FALSE, refresh_error = NULL",
                    &[event, &server.name, offered, &position],
                )
                .await?;
        }
        if let Statement::AttachMcpServer {
            token: Some(token), ..
        } = statement
        {
            keep_token(&writer.tx, &server, token).await?;
        }
        self.commit(writer).await?;
        Ok(Outcome::McpServer {
            server: server.name.clone(),
            events,
            position,
        })
    }

    /// Runs `statement`, which changes one of its server's settings.
    pub(crate) async fn alter_server(
        &self,
        caller: &str,
        statement: &Statement,
    ) -> Result<Outcome> {
        let mut client = self.connection().await?;
        let mut writer = Writer::begin(client.transaction().await?, caller).await?;
        let folded = self.catalog.current(&writer.tx).await?;
        let change = folded.catalog.change(statement)?;
        let Change::Attached(server) = &change else {
            unreachable!("the statement is an ALTER");
        };
        let position = record(&mut writer, statement, &change).await?;
        if let Statement::SetMcpToken { token, .. } = statement {
            keep_token(&writer.tx, server, token).await?;
            // Its listeners start again, with the new token.
            let sql = "UPDATE mcp_listeners SET since = $2, status = 'starting', error = NULL, \
                       failing = FALSE \
                       WHERE server = $1";
            writer.tx.execute(sql, &[&server.name, &position]).await?;
        }
        if !server.auto_refresh {
            let sql = "UPDATE mcp_listeners SET refresh_error = NULL WHERE server = $1";
            writer.tx.execute(sql, &[&server.name]).await?;
        }
        self.commit(writer).await?;
        Ok(Outcome::McpServer {
            server: server.name.clone(),
            events: names(server),
            position,
        })
    }

    /// The token to send `server`, if it has one.
    pub async fn token(&self, server: &McpServer) -> Result<Option<Secret>> {
        let mut client = self.connection().await?;
        let tx = client.transaction().await?;
        token(&tx, server).await
    }

    pub(crate) async fn detach(&self, caller: &str, statement: &Statement) -> Result<Outcome> {
        let mut client = self.connection().await?;
        let mut writer = Writer::begin(client.transaction().await?, caller).await?;
        let folded = self.catalog.current(&writer.tx).await?;
        let change = folded.catalog.change(statement)?;
        let Change::Detached(server) = &change else {
            unreachable!("the statement is a DETACH");
        };
        let position = record(&mut writer, statement, &change).await?;
        writer
            .tx
            .execute(
                "DELETE FROM mcp_listeners WHERE server = $1",
                &[&server.name],
            )
            .await?;
        let forget = "DELETE FROM mcp_tokens WHERE server = $1";
        writer.tx.execute(forget, &[&server.name]).await?;
        self.commit(writer).await?;
        Ok(Outcome::McpServer {
            server: server.name.clone(),
            events: names(server),
            position,
        })
    }

    /// Every listener of every attached server.
    pub async fn listeners(&self) -> Result<Vec<Listener>> {
        let mut client = self.connection().await?;
        let tx = client.transaction().await?;
        let rows = tx
            .query(
                "SELECT server, offered, since, cursor FROM mcp_listeners ORDER BY event",
                &[],
            )
            .await?;
        // Read second, so it has every server the rows name unless one was just detached.
        let folded = self.catalog.current(&tx).await?;
        let listeners = rows.into_iter().filter_map(|row| {
            let name: String = row.get(0);
            let server = folded.catalog.server(&name.as_str().into()).ok()?;
            Some(Listener {
                server: server.clone(),
                offered: row.get(1),
                since: row.get(2),
                cursor: row.get(3),
            })
        });
        Ok(listeners.collect())
    }

    /// Appends what `listener` read and moves its cursor, together. It passes over events it
    /// already appended, and ones that can't be stored, and records each of those, and a gap
    /// before them. Returns whether the listener is still wanted; if not, nothing was stored.
    pub async fn receive(&self, listener: &Listener, batch: Batch) -> Result<bool> {
        let mut client = self.connection().await?;
        let tx = client.transaction().await?;
        // Nothing to append, so there's no need to hold up other writers.
        if batch.events.is_empty() && !batch.gap {
            let wanted = advance(&tx, listener, &batch).await?;
            tx.commit().await?;
            return Ok(wanted);
        }
        let caller = listener.caller();
        let mut writer = Writer::begin(tx, &caller).await?;
        if !advance(&writer.tx, listener, &batch).await? {
            return Ok(false);
        }
        if batch.gap {
            record_gap(&mut writer, listener, &batch).await?;
        }
        let folded = self.catalog.current(&writer.tx).await?;
        let name = listener.event();
        let version = folded.catalog.event(&name.as_str().into())?.latest();
        let mut appended = false;
        let mut last_skipped = None;
        for arrival in batch.events {
            let arrival = match arrival {
                Ok(arrival) => arrival,
                Err(unreadable) => {
                    last_skipped = Some(record_skip(&mut writer, listener, *unreadable).await?);
                    continue;
                }
            };
            if writer.existing(&arrival.id).await?.is_some() {
                continue;
            }
            let stored = match bind::payload(version, arrival.data) {
                Ok(data) => {
                    let event = NewEvent {
                        event: &name,
                        version: version.number,
                        id: Some(&arrival.id),
                        data,
                        occurred_at: arrival.occurred_at,
                        in_response_to: &[],
                    };
                    writer.try_append_as(&caller, event).await
                }
                Err(problem) => Err(problem.into()),
            };
            match stored {
                Ok(_) => appended = true,
                Err(Error::Rejected(problem)) => {
                    let skipped = Skipped {
                        id: Some(arrival.id),
                        code: problem.code,
                        reason: problem.message,
                        message: arrival.message,
                    };
                    last_skipped = Some(record_skip(&mut writer, listener, skipped).await?);
                }
                Err(error) => return Err(error),
            }
        }
        if let Some(Skipped { id, reason, .. }) = last_skipped {
            let sql = "UPDATE mcp_listeners SET last_skip = clock_timestamp(), skipped_id = $2, \
                       skip_reason = $3 WHERE event = $1";
            writer.tx.execute(sql, &[&name, &id, &reason]).await?;
        }
        if appended {
            let sql = "UPDATE mcp_listeners SET last_append = clock_timestamp() WHERE event = $1";
            writer.tx.execute(sql, &[&name]).await?;
        }
        self.commit(writer).await?;
        Ok(true)
    }

    /// Notes how `listener` is doing, and `problem` if it isn't well. It's recorded when the
    /// listener stops, and when it starts to fail, unless another one did for the same reason: a
    /// server that can't be reached fails all of them.
    pub async fn report(
        &self,
        listener: &Listener,
        status: Status,
        problem: Option<&Diagnostic>,
    ) -> Result<()> {
        let (event, server) = (listener.event(), &listener.server);
        let mut client = self.connection().await?;
        let tx = client.transaction().await?;
        let sql = "UPDATE mcp_listeners SET status = $3, error = $4, \
                   listening_since = CASE WHEN $3 = 'listening' AND status <> 'listening' \
                   THEN clock_timestamp() \
                   ELSE listening_since END, failing = $5 WHERE event = $1 AND since = $2";
        let Some(problem) = problem else {
            let sql = sql.replace("$5", "failing");
            let no_error = None::<&str>;
            let params: &[&(dyn ToSql + Sync)] =
                &[&event, &listener.since, &status.as_str(), &no_error];
            tx.execute(&sql, params).await?;
            return Ok(tx.commit().await?);
        };
        let mut writer = Writer::begin(tx, LAYER).await?;
        let error = quotable(&writer.tx, server, &problem.message).await?;
        // One that keeps breaking off soon after it's opened hasn't recovered in between.
        let known = "SELECT status = 'stopped' AND error = $3, \
                     failing AND (status <> 'listening' \
                     OR listening_since > clock_timestamp() - interval '1 minute'), \
                     EXISTS (SELECT FROM mcp_listeners AS other WHERE other.server = held.server \
                     AND other.event <> held.event AND other.failing \
                     AND other.status = 'retrying' AND other.error = $3) \
                     FROM mcp_listeners AS held WHERE event = $1 AND since = $2 FOR UPDATE";
        let known = writer
            .tx
            .query_opt(known, &[&event, &listener.since, &error])
            .await?;
        let Some(known) = known else {
            // Replaced or detached just now.
            return Ok(());
        };
        let had_stopped: Option<bool> = known.get(0);
        let (was_failing, others_are): (bool, bool) = (known.get(1), known.get(2));
        let outcome = match status {
            Status::Stopped if had_stopped != Some(true) => Some("stopped"),
            Status::Retrying if !was_failing && !others_are => Some("retrying"),
            _ => None,
        };
        let failing = was_failing || matches!(status, Status::Retrying | Status::Stopped);
        let params: &[&(dyn ToSql + Sync)] =
            &[&event, &listener.since, &status.as_str(), &error, &failing];
        writer.tx.execute(sql, params).await?;
        if let Some(outcome) = outcome {
            let failure = Failure {
                event: Some(&event),
                ..Failure::new("mcp_server", &server.name, outcome, &problem.code, &error)
            };
            failures::record(&mut writer, None, failure).await?;
        }
        self.commit(writer).await
    }

    /// Notes whether the last automatic refresh of `server` failed. It's recorded when they start
    /// to, unless a listener did for the same reason.
    pub async fn report_refresh(
        &self,
        server: &McpServer,
        problem: Option<&Diagnostic>,
    ) -> Result<()> {
        let mut client = self.connection().await?;
        let tx = client.transaction().await?;
        let sql = "UPDATE mcp_listeners SET refresh_error = $2 WHERE server = $1";
        let Some(problem) = problem else {
            tx.execute(sql, &[&server.name, &None::<&str>]).await?;
            return Ok(tx.commit().await?);
        };
        let mut writer = Writer::begin(tx, LAYER).await?;
        let error = quotable(&writer.tx, server, &problem.message).await?;
        let known = "SELECT coalesce(bool_or(refresh_error IS NOT NULL \
                     OR failing AND status = 'retrying' AND error = $2), TRUE) \
                     FROM mcp_listeners WHERE server = $1";
        let params: &[&(dyn ToSql + Sync)] = &[&server.name, &error];
        let is_known: bool = writer.tx.query_one(known, params).await?.get(0);
        writer.tx.execute(sql, params).await?;
        if !is_known {
            let (name, code) = (&server.name, &problem.code);
            let failure = Failure::new("mcp_server", name, "refresh_failed", code, &error);
            failures::record(&mut writer, None, failure).await?;
        }
        self.commit(writer).await
    }
}

/// `error`, which may quote `server`, without its token and without NUL, which Postgres text
/// can't hold.
async fn quotable(
    tx: &deadpool_postgres::Transaction<'_>,
    server: &McpServer,
    error: &str,
) -> Result<String> {
    let error = error.replace('\0', "");
    Ok(match token(tx, server).await? {
        Some(token) => token.hide_in(&error),
        None => error,
    })
}

async fn token(
    tx: &deadpool_postgres::Transaction<'_>,
    server: &McpServer,
) -> Result<Option<Secret>> {
    let sql = "SELECT token FROM mcp_tokens WHERE server = $1 AND url = $2";
    let row = tx.query_opt(sql, &[&server.name, &server.url]).await?;
    Ok(row.map(|row| Secret::new(row.get::<_, String>(0))))
}

async fn keep_token(
    tx: &deadpool_postgres::Transaction<'_>,
    server: &McpServer,
    token: &Secret,
) -> Result<()> {
    let sql = "INSERT INTO mcp_tokens (server, url, token) VALUES ($1, $2, $3) \
               ON CONFLICT (server) DO UPDATE SET url = excluded.url, token = excluded.token";
    let token = token.reveal();
    tx.execute(sql, &[&server.name, &server.url, &token])
        .await?;
    Ok(())
}

/// Appends that `listener` skipped an event, unless that's in the log already, because the
/// server sent it again. Returns `skipped` as it can be shown: without the server's token, which
/// it could have quoted, and without NUL, which Postgres text can't hold.
async fn record_skip(
    writer: &mut Writer<'_>,
    listener: &Listener,
    mut skipped: Skipped,
) -> Result<Skipped> {
    skipped.reason = skipped.reason.replace('\0', "");
    if let Some(token) = token(&writer.tx, &listener.server).await? {
        skipped.id = skipped.id.map(|id| token.hide_in(&id));
        skipped.reason = token.hide_in(&skipped.reason);
        replace_text(&mut skipped.message, token.reveal(), &token.to_string());
    }
    let caller = listener.caller();
    // Hashed, as an id can be too long for an index, which is one reason to be here.
    let key = match &skipped.id {
        Some(id) => format!("{caller} {id}"),
        None => format!("{caller} {}", skipped.message),
    };
    let id = hashed(writer, &key).await?;
    let failure = Failure {
        event: Some(&listener.event()),
        event_id: skipped.id.as_deref(),
        payload: Some(&skipped.message),
        ..Failure::new(
            "mcp_server",
            &listener.server.name,
            "event_skipped",
            &skipped.code,
            &skipped.reason,
        )
    };
    failures::record(writer, Some(&id), failure).await?;
    Ok(skipped)
}

/// Appends that the server skipped events before `batch`, unless it said so about the same place
/// already.
async fn record_gap(writer: &mut Writer<'_>, listener: &Listener, batch: &Batch) -> Result<()> {
    // An event type with no replay has no places to tell apart.
    let id = match (&listener.cursor, &batch.cursor) {
        (Some(from), Some(Some(to))) => {
            let place = format!("{} {} {from} {to}", listener.caller(), listener.since);
            Some(hashed(writer, &place).await?)
        }
        _ => None,
    };
    let failure = Failure {
        event: Some(&listener.event()),
        ..Failure::new(
            "mcp_server",
            &listener.server.name,
            "events_missed",
            &SqlState::EVENTS_MISSED,
            "the MCP server skipped some events",
        )
    };
    failures::record(writer, id.as_deref(), failure).await
}

/// `key` as an id that's short enough for an index.
async fn hashed(writer: &Writer<'_>, key: &str) -> Result<String> {
    let sql = "SELECT encode(sha256(convert_to($1, 'UTF8')), 'hex')";
    Ok(writer.tx.query_one(sql, &[&key]).await?.get(0))
}

/// Replaces `from` in every string and key of `value`.
pub fn replace_text(value: &mut Value, from: &str, to: &str) {
    match value {
        Value::String(text) if text.contains(from) => *text = text.replace(from, to),
        Value::Array(items) => {
            for item in items {
                replace_text(item, from, to);
            }
        }
        Value::Object(fields) => {
            if fields.keys().any(|name| name.contains(from)) {
                let fixed = std::mem::take(fields).into_iter();
                *fields = fixed
                    .map(|(name, value)| (name.replace(from, to), value))
                    .collect();
            }
            for value in fields.values_mut() {
                replace_text(value, from, to);
            }
        }
        _ => {}
    }
}

/// Moves the cursor to the end of `batch`. False if `listener` was replaced or detached.
async fn advance(
    tx: &deadpool_postgres::Transaction<'_>,
    listener: &Listener,
    batch: &Batch,
) -> Result<bool> {
    let cursor = batch.cursor.as_ref().and_then(Option::as_ref);
    let moved = tx
        .execute(
            "UPDATE mcp_listeners SET cursor = CASE WHEN $3 THEN $4 ELSE cursor END, \
             failing = failing AND NOT ($3 AND cursor IS DISTINCT FROM $4), \
             last_gap = CASE WHEN $5 THEN clock_timestamp() ELSE last_gap END \
             WHERE event = $1 AND since = $2",
            &[
                &listener.event(),
                &listener.since,
                &batch.cursor.is_some(),
                &cursor,
                &batch.gap,
            ],
        )
        .await?;
    Ok(moved == 1)
}

fn names(server: &McpServer) -> Vec<String> {
    let events = server.events.iter();
    events.map(|offered| server.event(offered)).collect()
}
