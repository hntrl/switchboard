//! Attached MCP servers: what each listener has read so far. A listener's cursor moves in
//! the transaction that appends what it read, so a restart resumes exactly there.

use std::sync::Arc;

use deadpool_postgres::ClientWrapper;
use jiff::Timestamp;
use serde_json::{Map, Value};
use switchboard_dialect::ast::{Secret, Statement};
use switchboard_dialect::bind;
use switchboard_dialect::catalog::{Change, McpServer, Offer};

use crate::Store;
use crate::error::Result;
use crate::events::{NewEvent, Writer};
use crate::projections::replan;
use crate::statements::{Outcome, define, record};

/// `since` is the position of the statement that started the listener.
const TABLE: &str = "
CREATE TABLE IF NOT EXISTS mcp_listeners (
  event text PRIMARY KEY,
  server text NOT NULL,
  offered text NOT NULL,
  since bigint NOT NULL,
  cursor text,
  last_append timestamptz,
  last_gap timestamptz,
  status text NOT NULL,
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
}

/// What a listener read in one go.
#[derive(Debug, Clone, Default)]
pub struct Batch {
    pub events: Vec<Arrival>,
    /// Where to resume after `events`. The inner `None` is an event type with no replay.
    pub cursor: Option<Option<String>>,
    /// The server skipped events before these.
    pub gap: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Listening,
    Retrying,
    /// It won't try again until the server is refreshed or the service restarts.
    Stopped,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Self::Listening => "listening",
            Self::Retrying => "retrying",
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
                     refresh_error = NULL",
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
            let sql = "UPDATE mcp_listeners SET since = $2, status = 'starting', error = NULL \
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
        let sql = "SELECT token FROM mcp_tokens WHERE server = $1 AND url = $2";
        let client = self.connection().await?;
        let row = client.query_opt(sql, &[&server.name, &server.url]).await?;
        Ok(row.map(|row| Secret::new(row.get::<_, String>(0))))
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

    /// Appends what `listener` read and moves its cursor, together. Events it already
    /// appended are skipped. Returns whether the listener is still wanted; if not, nothing
    /// was stored.
    pub async fn receive(&self, listener: &Listener, batch: Batch) -> Result<bool> {
        let mut client = self.connection().await?;
        let tx = client.transaction().await?;
        // Nothing to append, so there's no need to hold up other writers.
        if batch.events.is_empty() {
            let wanted = advance(&tx, listener, &batch).await?;
            tx.commit().await?;
            return Ok(wanted);
        }
        let caller = listener.caller();
        let mut writer = Writer::begin(tx, &caller).await?;
        if !advance(&writer.tx, listener, &batch).await? {
            return Ok(false);
        }
        let folded = self.catalog.current(&writer.tx).await?;
        let name = listener.event();
        let version = folded.catalog.event(&name.as_str().into())?.latest();
        let mut appended = false;
        for arrival in batch.events {
            if writer.existing(&arrival.id).await?.is_some() {
                continue;
            }
            let event = NewEvent {
                event: &name,
                version: version.number,
                id: Some(&arrival.id),
                data: bind::payload(version, arrival.data)?,
                occurred_at: arrival.occurred_at,
                in_response_to: &[],
            };
            writer.append(event).await?;
            appended = true;
        }
        if appended {
            let sql = "UPDATE mcp_listeners SET last_append = clock_timestamp() WHERE event = $1";
            writer.tx.execute(sql, &[&name]).await?;
        }
        self.commit(writer).await?;
        Ok(true)
    }

    /// Records how `listener` is doing.
    pub async fn report(
        &self,
        listener: &Listener,
        status: Status,
        error: Option<&str>,
    ) -> Result<()> {
        let error = self.quotable(&listener.server, error).await?;
        self.connection()
            .await?
            .execute(
                "UPDATE mcp_listeners SET status = $3, error = $4 WHERE event = $1 AND since = $2",
                &[&listener.event(), &listener.since, &status.as_str(), &error],
            )
            .await?;
        Ok(())
    }

    /// Records whether the last automatic refresh of `server` failed.
    pub async fn report_refresh(&self, server: &McpServer, error: Option<&str>) -> Result<()> {
        let error = self.quotable(server, error).await?;
        let sql = "UPDATE mcp_listeners SET refresh_error = $2 WHERE server = $1";
        let client = self.connection().await?;
        client.execute(sql, &[&server.name, &error]).await?;
        Ok(())
    }

    /// `error`, which may quote `server`, without its token and without NUL, which Postgres
    /// text can't hold.
    async fn quotable(&self, server: &McpServer, error: Option<&str>) -> Result<Option<String>> {
        let Some(error) = error else {
            return Ok(None);
        };
        let error = error.replace('\0', "");
        Ok(Some(match self.token(server).await? {
            Some(token) => token.hide_in(&error),
            None => error,
        }))
    }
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
