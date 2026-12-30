//! The catalog, folded from the layer's `system.*` events. The log is its only source: a DDL statement appends an event, and the next statement folds it in.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use deadpool_postgres::Transaction;
use serde_json::{Map, Value, json};
use switchboard_dialect::ast::{Name, Statement, TargetType};
use switchboard_dialect::catalog::{Catalog, Change, McpServer, Subscription, Target};
use switchboard_dialect::parse;

use crate::Store;
use crate::error::{Error, Result};

const CREATED: &str = "system.event.created";
const ALTERED: &str = "system.event.altered";
const DROPPED: &str = "system.event.dropped";
const ATTACHED: &str = "system.mcp_server.attached";
const REATTACHED: &str = "system.mcp_server.altered";
const DETACHED: &str = "system.mcp_server.detached";

const TYPE_CREATED: &str = "system.target_type.created";
const TYPE_ALTERED: &str = "system.target_type.altered";
const TYPE_DROPPED: &str = "system.target_type.dropped";
const TARGET_CREATED: &str = "system.target.created";
const TARGET_ALTERED: &str = "system.target.altered";
const TARGET_DROPPED: &str = "system.target.dropped";
const SUBSCRIBED: &str = "system.subscription.created";
const RESUBSCRIBED: &str = "system.subscription.altered";
const UNSUBSCRIBED: &str = "system.subscription.dropped";

const PROJECTED: &str = "system.projection.created";
const REPROJECTED: &str = "system.projection.altered";
const UNPROJECTED: &str = "system.projection.dropped";
const AGGREGATE_CREATED: &str = "system.aggregate.created";

const ALL: &[&str] = &[
    CREATED,
    ALTERED,
    DROPPED,
    ATTACHED,
    REATTACHED,
    DETACHED,
    TYPE_CREATED,
    TYPE_ALTERED,
    TYPE_DROPPED,
    TARGET_CREATED,
    TARGET_ALTERED,
    TARGET_DROPPED,
    SUBSCRIBED,
    RESUBSCRIBED,
    UNSUBSCRIBED,
    PROJECTED,
    REPROJECTED,
    UNPROJECTED,
    AGGREGATE_CREATED,
];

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

impl Store {
    /// The catalog as `tx` sees it.
    pub(crate) async fn folded(&self, tx: &Transaction<'_>) -> Result<Arc<Folded>> {
        let committed = *self.appended.borrow();
        self.catalog.current(tx, committed).await
    }
}

impl Cache {
    /// The catalog as `tx` sees it. What's after `committed` may still be undone, so it isn't
    /// kept.
    async fn current(&self, tx: &Transaction<'_>, committed: i64) -> Result<Arc<Folded>> {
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
        if folded.position > cached.position && folded.position <= committed {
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
            ATTACHED | REATTACHED => {
                let events = data["events"].as_array().into_iter().flatten();
                let events = events.filter_map(|e| e.as_str().map(str::to_owned));
                let definition = parse(text("definition"))?.remove(0);
                let server = McpServer::from_definition(definition, events.collect());
                let mut server = server.expect("recorded from an ATTACH");
                server.has_token = data["has_token"].as_bool().unwrap_or_default();
                Change::Attached(Arc::new(server))
            }
            TYPE_CREATED | TYPE_ALTERED => match parse(text("definition"))?.remove(0) {
                Statement::CreateTargetType { target_type, .. } => {
                    Change::TargetType(Arc::new(target_type))
                }
                other => unreachable!("recorded from a CREATE TARGET TYPE, got {other}"),
            },
            TYPE_DROPPED => self.catalog.check(&Statement::DropTargetType {
                target_type: name(),
            })?,
            TARGET_CREATED | TARGET_ALTERED => Change::Target(Arc::new(Target {
                name: text("name").to_owned(),
                ty: text("type").to_owned(),
                options: data["options"].as_object().cloned().unwrap_or_default(),
            })),
            TARGET_DROPPED => self
                .catalog
                .check(&Statement::DropTarget { target: name() })?,
            SUBSCRIBED | RESUBSCRIBED => {
                let subscription = Subscription::from_json(data);
                Change::Subscribed(Arc::new(subscription.expect("recorded by to_json")))
            }
            UNSUBSCRIBED => self.catalog.check(&Statement::DropSubscription {
                subscription: name(),
            })?,
            UNPROJECTED => self
                .catalog
                .check(&Statement::DropProjection { projection: name() })?,
            _ => self.catalog.check(&parse(text("definition"))?.remove(0))?,
        };
        match &change {
            Change::Created(event) | Change::Altered(event) => {
                self.defined_at.insert(event.name.clone(), position);
            }
            Change::Dropped(event) => {
                self.defined_at.remove(&event.name);
            }
            _ => {}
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
                Statement::AttachMcpServer { .. } => ATTACHED,
                _ => REATTACHED,
            };
            let data = json!({
                "name": server.name,
                "url": server.url,
                "definition": definition(&server.definition())?,
                "events": server.events,
                "has_token": server.has_token,
            });
            return Ok((event, object(data)));
        }
        Change::Detached(server) => {
            return Ok((DETACHED, object(json!({ "name": server.name }))));
        }
        _ => unreachable!("delivery_event records the others"),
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

/// The catalog event for a change to a target type, a target or a subscription, given the
/// catalog before it. `None` if nothing changed.
pub fn delivery_event(
    catalog: &Catalog,
    change: &Change,
) -> Result<Option<(&'static str, Map<String, Value>)>> {
    let dropped = |name: &str| json!({ "name": name });
    let (event, data) = match change {
        Change::Kept(_) => return Ok(None),
        Change::TargetType(ty) => {
            let is_new = catalog.target_type(&ty.name).is_err();
            let statement = Statement::CreateTargetType {
                if_not_exists: false,
                target_type: TargetType::clone(ty),
            };
            let data = json!({
                "name": ty.name.value,
                "version": ty.version,
                "definition": definition(&statement)?,
            });
            (if is_new { TYPE_CREATED } else { TYPE_ALTERED }, data)
        }
        Change::DroppedTargetType(ty) => (TYPE_DROPPED, dropped(&ty.name.value)),
        Change::Target(target) => {
            let is_new = catalog.target(&target.name.as_str().into()).is_err();
            let data = json!({
                "name": target.name,
                "type": target.ty,
                "options": target.options,
            });
            (
                if is_new {
                    TARGET_CREATED
                } else {
                    TARGET_ALTERED
                },
                data,
            )
        }
        Change::DroppedTarget(target) => (TARGET_DROPPED, dropped(&target.name)),
        Change::Subscribed(new) => {
            let is_new = catalog.subscription(&new.name.as_str().into()).is_err();
            definition(&Statement::Select(new.query.clone()))?;
            (
                if is_new { SUBSCRIBED } else { RESUBSCRIBED },
                new.to_json(),
            )
        }
        Change::Unsubscribed(old) => (UNSUBSCRIBED, dropped(&old.name)),
        _ => unreachable!("event records the others"),
    };
    Ok(Some((event, object(data))))
}

/// The catalog event for a change to a projection, or for a new aggregate.
pub fn projection_event(change: &Change) -> Result<(&'static str, Map<String, Value>)> {
    let (event, data) = match change {
        Change::Projected(projection) => {
            let name = Name::from(projection.name.as_str());
            let query = projection.query.clone();
            let is_new = projection.version == 1;
            let statement = if is_new {
                Statement::CreateProjection {
                    projection: name,
                    query,
                }
            } else {
                Statement::AlterProjection {
                    projection: name,
                    query,
                }
            };
            let data = json!({
                "name": projection.name,
                "version": projection.version,
                "definition": definition(&statement)?,
            });
            (if is_new { PROJECTED } else { REPROJECTED }, data)
        }
        Change::DroppedProjection(old) => (UNPROJECTED, json!({ "name": old.name })),
        Change::Aggregate(aggregate) => {
            let statement = Statement::CreateAggregate(aggregate.definition.clone());
            let data = json!({
                "name": aggregate.name,
                "definition": definition(&statement)?,
            });
            (AGGREGATE_CREATED, data)
        }
        _ => unreachable!("the others are recorded elsewhere"),
    };
    Ok((event, object(data)))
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
