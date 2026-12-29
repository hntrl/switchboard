//! The catalog, folded from `system.event.*`. The log is its only source: a DDL statement
//! appends an event, and the next statement folds it in.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use deadpool_postgres::Transaction;
use serde_json::{Map, Value, json};
use switchboard_dialect::ast::{Name, Statement};
use switchboard_dialect::catalog::{Catalog, Change};
use switchboard_dialect::parse;

use crate::error::{Error, Result};

const CREATED: &str = "system.event.created";
const ALTERED: &str = "system.event.altered";
const DROPPED: &str = "system.event.dropped";

/// The catalog as of a position.
#[derive(Clone, Default)]
pub struct Folded {
    pub catalog: Catalog,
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
                &[&[CREATED, ALTERED, DROPPED].as_slice(), &cached.position],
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
        let statement = if event == DROPPED {
            Statement::DropEvent {
                event: Name::from(text("name")),
            }
        } else {
            parse(text("definition"))?.remove(0)
        };
        let change = self.catalog.change(&statement)?;
        match &change {
            Change::Created(event) | Change::Altered(event) => {
                self.defined_at.insert(event.name.clone(), position);
            }
            Change::Dropped(event) => {
                self.defined_at.remove(&event.name);
            }
        }
        self.catalog.apply(change);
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
    };
    let definition = statement.to_string();
    // Every later fold reads this back, so it has to say exactly what was written.
    if parse(&definition).as_deref() != Ok(std::slice::from_ref(statement)) {
        return Err(Error::rejected(
            "this definition is too complex to store: simplify its expressions",
        ));
    }
    Ok((
        event,
        object(json!({
            "name": data.name,
            "version": data.latest().number,
            "definition": definition,
        })),
    ))
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => unreachable!("built as an object, got {other}"),
    }
}
