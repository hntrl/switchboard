//! The catalog, folded from `system.event.*` and `system.mcp_server.*`. The log is its only
//! source: a DDL statement appends an event, and the next statement folds it in.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use deadpool_postgres::Transaction;
use serde_json::{Map, Value, json};
use switchboard_dialect::ast::{Name, Statement};
use switchboard_dialect::catalog::{Catalog, Change, McpServer};
use switchboard_dialect::parse;

use crate::error::{Error, Result};

const CREATED: &str = "system.event.created";
const ALTERED: &str = "system.event.altered";
const DROPPED: &str = "system.event.dropped";
const ATTACHED: &str = "system.mcp_server.attached";
const REFRESHED: &str = "system.mcp_server.altered";
const DETACHED: &str = "system.mcp_server.detached";

const ALL: &[&str] = &[CREATED, ALTERED, DROPPED, ATTACHED, REFRESHED, DETACHED];

/// The catalog as of a position.
#[derive(Clone, Default)]
pub struct Folded {
    pub catalog: Arc<Catalog>,
    /// Where each live type's latest version was defined.
    pub defined_at: HashMap<String, i64>,
    position: i64,
}

#[derive(Default)]
pub struct Cache(Mutex<Arc<Folded>>);

impl Cache {
    /// The catalog as `tx` sees it.
    pub async fn current(&self, tx: &Transaction<'_>) -> Result<Arc<Folded>> {
        let cached = self.lock().clone();
        let rows = tx
            .query(
                "SELECT position, event, data FROM events \
                 WHERE event = ANY($1) AND position > $2 ORDER BY position",
                &[&ALL, &cached.position],
            )
            .await?;
        if rows.is_empty() {
            return Ok(cached);
        }
        let mut folded = Folded::clone(&cached);
        for row in rows {
            let position = row.get(0);
            folded.fold(position, row.get(1), &row.get(2))?;
        }
        let folded = Arc::new(folded);
        let mut cached = self.lock();
        if folded.position > cached.position {
            *cached = folded.clone();
        }
        Ok(folded)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Arc<Folded>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Folded {
    fn fold(&mut self, position: i64, event: &str, data: &Value) -> Result<()> {
        let text = |key: &str| data[key].as_str().unwrap_or_default();
        let name = || Name::from(text("name"));
        let change = match event {
            DROPPED => self
                .catalog
                .check(&Statement::DropEvent { event: name() })?,
            DETACHED => self
                .catalog
                .check(&Statement::DetachMcpServer { server: name() })?,
            ATTACHED | REFRESHED => {
                let events = data["events"].as_array().into_iter().flatten();
                let events = events.filter_map(|e| e.as_str().map(str::to_owned));
                let definition = parse(text("definition"))?.remove(0);
                let server = McpServer::from_definition(definition, events.collect());
                Change::Attached(Arc::new(server.expect("recorded from an ATTACH")))
            }
            _ => self.catalog.check(&parse(text("definition"))?.remove(0))?,
        };
        match &change {
            Change::Created(event) | Change::Altered(event) => {
                self.defined_at.insert(event.name.clone(), position);
            }
            Change::Dropped(event) => {
                self.defined_at.remove(&event.name);
            }
            Change::Attached(_) | Change::Detached(_) => {}
        }
        Arc::make_mut(&mut self.catalog).apply(change);
        self.position = position;
        Ok(())
    }
}

/// The catalog event that records `statement`, as its type and payload.
pub fn event(statement: &Statement, change: &Change) -> Result<(&'static str, Map<String, Value>)> {
    let (event, data) = match change {
        Change::Dropped(event) => return Ok((DROPPED, object(json!({ "name": event.name })))),
        Change::Created(event) => (CREATED, event),
        Change::Altered(event) => (ALTERED, event),
        Change::Attached(server) => {
            let event = match statement {
                Statement::RefreshMcpServer { .. } => REFRESHED,
                _ => ATTACHED,
            };
            let data = json!({
                "name": server.name,
                "url": server.url,
                "definition": definition(&server.definition())?,
                "events": server.events,
            });
            return Ok((event, object(data)));
        }
        Change::Detached(server) => {
            return Ok((DETACHED, object(json!({ "name": server.name }))));
        }
    };
    Ok((
        event,
        object(json!({
            "name": data.name,
            "version": data.latest().number,
            "definition": definition(statement)?,
        })),
    ))
}

/// `statement` as text. Every later fold reads it back, so it has to say exactly what was
/// written.
fn definition(statement: &Statement) -> Result<String> {
    let text = statement.to_string();
    if parse(&text).as_deref() != Ok(std::slice::from_ref(statement)) {
        return Err(Error::rejected(
            "this definition is too complex to store: simplify its expressions",
        ));
    }
    Ok(text)
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => unreachable!("built as an object, got {other}"),
    }
}
