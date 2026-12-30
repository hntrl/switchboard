//! Every named resource, and the rules for changing event types. This is the pure part of the
//! catalog: the store owns the instance and folds it from `system.*` events.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::ast::{Name, Schema, Statement, TargetType, Upcast};
use crate::bind::{self, Scope};
use crate::bound::Expr;
use crate::diagnostic::{Diagnostic, Result};
use crate::print::event_name;
use crate::types::Type;

pub use crate::delivery::{Options, Subscription, Target};
pub use crate::mcp::{Attachment, McpServer, Offer};
pub use crate::projections::{Aggregate, Projection};

const SYSTEM_EVENTS: &str = include_str!("system.sql");

/// The namespace only the layer writes to.
const RESERVED: &str = "system";

#[derive(Debug, Clone)]
pub struct Catalog {
    events: BTreeMap<String, Arc<EventType>>,
    /// The last version of each dropped name. Its events are still in the log, so a new type
    /// under that name has to start after it.
    pub(crate) dropped: BTreeMap<String, u32>,
    pub(crate) servers: BTreeMap<String, Arc<McpServer>>,
    pub(crate) target_types: BTreeMap<String, Arc<TargetType>>,
    pub(crate) targets: BTreeMap<String, Arc<Target>>,
    pub(crate) subscriptions: BTreeMap<String, Arc<Subscription>>,
    pub(crate) projections: BTreeMap<String, Arc<Projection>>,
    pub(crate) aggregates: BTreeMap<String, Arc<Aggregate>>,
    /// The columns of each projection that's still read as an earlier version of it.
    pub(crate) serving: BTreeMap<String, Vec<(String, Type)>>,
}

#[derive(Debug, Clone)]
pub struct EventType {
    pub name: String,
    /// Consecutive, oldest first, never empty.
    pub versions: Vec<Version>,
}

#[derive(Debug, Clone)]
pub struct Version {
    pub number: u32,
    pub columns: Vec<Column>,
    pub unique: Vec<Vec<String>>,
    pub description: Option<String>,
    /// How to read the version before this one as this one: an expression over its columns
    /// for each of `columns`. Empty on the first version.
    pub upcast: Vec<Expr>,
}

#[derive(Debug, Clone)]
pub struct Column {
    pub name: String,
    pub ty: Type,
    pub not_null: bool,
    pub check: Option<Check>,
}

#[derive(Debug, Clone)]
pub struct Check {
    pub text: String,
    pub expr: Expr,
}

impl EventType {
    pub fn first(&self) -> &Version {
        &self.versions[0]
    }

    pub fn latest(&self) -> &Version {
        &self.versions[self.versions.len() - 1]
    }

    pub fn version(&self, number: u32) -> Option<&Version> {
        self.versions.iter().find(|v| v.number == number)
    }
}

impl Version {
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|column| column.name == name)
    }
}

/// A catalog change, checked but not applied.
#[derive(Debug, Clone)]
pub enum Change {
    Created(Arc<EventType>),
    /// The type with its new version last.
    Altered(Arc<EventType>),
    Dropped(Arc<EventType>),
    /// The server as it now stands, whether it's new or was altered.
    Attached(Arc<McpServer>),
    Detached(Arc<McpServer>),
    /// The type at its new version, whether or not there was one before.
    TargetType(Arc<TargetType>),
    /// `IF NOT EXISTS`, and it does.
    Kept(Arc<TargetType>),
    DroppedTargetType(Arc<TargetType>),
    /// The target as it now stands, whether it's new or was altered.
    Target(Arc<Target>),
    DroppedTarget(Arc<Target>),
    /// The subscription as it now stands, whether it's new or was altered.
    Subscribed(Arc<Subscription>),
    Unsubscribed(Arc<Subscription>),
    /// The projection as it now stands, whether it's new or was altered.
    Projected(Arc<Projection>),
    DroppedProjection(Arc<Projection>),
    Aggregate(Arc<Aggregate>),
}

impl Default for Catalog {
    fn default() -> Self {
        let mut catalog = Self {
            events: BTreeMap::new(),
            dropped: BTreeMap::new(),
            servers: BTreeMap::new(),
            target_types: BTreeMap::new(),
            targets: BTreeMap::new(),
            subscriptions: BTreeMap::new(),
            projections: BTreeMap::new(),
            aggregates: BTreeMap::new(),
            serving: BTreeMap::new(),
        };
        for statement in crate::parse(SYSTEM_EVENTS).expect("system.sql parses") {
            let change = catalog.check(&statement).expect("system.sql is valid");
            catalog.apply(change);
        }
        catalog
    }
}

impl Catalog {
    /// Checks a caller's DDL statement against the catalog.
    pub fn change(&self, statement: &Statement) -> Result<Change> {
        if let Statement::CreateEvent { event, .. }
        | Statement::AddVersion { event, .. }
        | Statement::DropEvent { event } = statement
        {
            writable(event)?;
            if !matches!(statement, Statement::CreateEvent { .. }) {
                self.not_attached(event)?;
            }
            let change = self.check(statement)?;
            self.keeps_dependents([&change])?;
            return Ok(change);
        }
        self.check(statement)
    }

    /// Checks a statement that's in the log, or that the layer is about to put there.
    pub fn check(&self, statement: &Statement) -> Result<Change> {
        match statement {
            Statement::CreateEvent { event, schema } => {
                self.create(event, schema).map(Change::Created)
            }
            Statement::AddVersion {
                event,
                schema,
                upcast,
            } => self
                .add_version(event, schema, upcast.as_ref())
                .map(Change::Altered),
            Statement::DropEvent { event } => self.event(event).cloned().map(Change::Dropped),
            Statement::DetachMcpServer { server } => {
                self.server(server).cloned().map(Change::Detached)
            }
            Statement::SetAutoRefresh { .. } | Statement::SetMcpToken { .. } => {
                let server = self.attaching(statement)?;
                Ok(Change::Attached(Arc::new(server)))
            }
            Statement::AttachMcpServer { server, .. } | Statement::RefreshMcpServer { server } => {
                Err(Diagnostic::new(
                    "attaching takes the event types the MCP server offers",
                    server.at,
                ))
            }
            Statement::CreateTargetType { .. }
            | Statement::DropTargetType { .. }
            | Statement::CreateTarget { .. }
            | Statement::AlterTarget { .. }
            | Statement::DropTarget { .. }
            | Statement::CreateSubscription(_)
            | Statement::AlterSubscription(_)
            | Statement::DropSubscription { .. } => self.delivery(statement),
            Statement::CreateProjection { .. }
            | Statement::AlterProjection { .. }
            | Statement::DropProjection { .. }
            | Statement::CreateAggregate(_) => self.projecting(statement),
            Statement::ResumeKey { .. }
            | Statement::SkipEvent { .. }
            | Statement::Insert(_)
            | Statement::Select(_) => Err(Diagnostic::new(
                "this statement doesn't change the catalog",
                None,
            )),
        }
    }

    pub fn apply(&mut self, change: Change) {
        match change {
            Change::Created(event) | Change::Altered(event) => {
                self.dropped.remove(&event.name);
                self.events.insert(event.name.clone(), event);
            }
            Change::Dropped(event) => {
                self.events.remove(&event.name);
                self.dropped
                    .insert(event.name.clone(), event.latest().number);
            }
            Change::Attached(server) => {
                self.servers.insert(server.name.clone(), server);
            }
            Change::Detached(server) => {
                self.servers.remove(&server.name);
            }
            Change::TargetType(target_type) => {
                self.target_types
                    .insert(target_type.name.value.clone(), target_type);
            }
            Change::Kept(_) => {}
            Change::DroppedTargetType(target_type) => {
                self.target_types.remove(&target_type.name.value);
            }
            Change::Target(target) => {
                self.targets.insert(target.name.clone(), target);
            }
            Change::DroppedTarget(target) => {
                self.targets.remove(&target.name);
            }
            Change::Subscribed(subscription) => {
                self.subscriptions
                    .insert(subscription.name.clone(), subscription);
            }
            Change::Unsubscribed(subscription) => {
                self.subscriptions.remove(&subscription.name);
            }
            Change::Projected(projection) => {
                self.projections.insert(projection.name.clone(), projection);
            }
            Change::DroppedProjection(projection) => {
                self.projections.remove(&projection.name);
            }
            Change::Aggregate(aggregate) => {
                self.aggregates.insert(aggregate.name.clone(), aggregate);
            }
        }
    }

    pub fn event(&self, name: &Name) -> Result<&Arc<EventType>> {
        self.events.get(&name.value).ok_or_else(|| {
            Diagnostic::new(
                format!("there's no event `{}`", event_name(&name.value)),
                name.at,
            )
            .did_you_mean(
                &name.value,
                self.events.keys().map(String::as_str),
                event_name,
            )
        })
    }

    /// Every event type, by name.
    pub fn events(&self) -> impl Iterator<Item = &Arc<EventType>> {
        self.events.values()
    }

    /// The event types under `prefix`, at any depth.
    pub fn under(&self, prefix: &Name) -> Result<Vec<&Arc<EventType>>> {
        let start = format!("{}.", prefix.value);
        let events: Vec<_> = self
            .events
            .range(start.clone()..)
            .take_while(|(name, _)| name.starts_with(&start))
            .map(|(_, event)| event)
            .collect();
        if events.is_empty() {
            return Err(Diagnostic::new(
                format!(
                    "there are no events under `{}.*`",
                    event_name(&prefix.value)
                ),
                prefix.at,
            ));
        }
        Ok(events)
    }

    fn create(&self, event: &Name, schema: &Schema) -> Result<Arc<EventType>> {
        let printed = event_name(&event.value);
        if !event.value.contains('.') {
            return Err(Diagnostic::new(
                format!("the event name `{printed}` needs a namespace"),
                event.at,
            )
            .hint(format!("for example `agent.<id>.{printed}`")));
        }
        if self.events.contains_key(&event.value) {
            return Err(
                Diagnostic::new(format!("the event `{printed}` already exists"), event.at).hint(
                    format!("to change it, use `ALTER EVENT {printed} ADD VERSION …`"),
                ),
            );
        }
        if let Some(last) = self.dropped.get(&event.value)
            && schema.version <= *last
        {
            return Err(Diagnostic::new(
                format!(
                    "`{printed}` was dropped at version {last}, and its events are still in the log"
                ),
                event.at,
            )
            .hint(format!("start the new type at VERSION {}", last + 1)));
        }
        Ok(Arc::new(EventType {
            name: event.value.clone(),
            versions: vec![version(schema)?],
        }))
    }

    fn add_version(
        &self,
        event: &Name,
        schema: &Schema,
        upcast: Option<&Upcast>,
    ) -> Result<Arc<EventType>> {
        let current = self.event(event)?;
        let last = current.latest();
        let next = last.number + 1;
        if schema.version != next {
            return Err(Diagnostic::new(
                format!(
                    "`{}` is at version {}, so the next is VERSION {next}",
                    event_name(&event.value),
                    last.number
                ),
                event.at,
            ));
        }
        let mut new = version(schema)?;
        new.upcast = match upcast {
            Some(upcast) if upcast.from != last.number => {
                return Err(Diagnostic::new(
                    format!(
                        "UPCAST reads the version before: use `FROM {}`",
                        last.number
                    ),
                    event.at,
                ));
            }
            Some(upcast) => bind::upcast(upcast, last, &new)?,
            None => additive(last, &new, event)?,
        };
        if new.description.is_none() {
            new.description.clone_from(&last.description);
        }
        let mut altered = EventType::clone(current);
        altered.versions.push(new);
        unique_is_stored(&altered, event)?;
        Ok(Arc::new(altered))
    }
}

/// Fails if `event` is in the layer's own namespace.
pub fn writable(event: &Name) -> Result<()> {
    if event.value.split('.').next() == Some(RESERVED) {
        return Err(Diagnostic::new(
            "only the layer writes `system.*`",
            event.at,
        ));
    }
    Ok(())
}

fn version(schema: &Schema) -> Result<Version> {
    let mut columns: Vec<Column> = Vec::new();
    for def in &schema.columns {
        let name = &def.name;
        if name.value.starts_with('_') {
            return Err(Diagnostic::new(
                format!("`{name}` can't start with `_`: those are the layer's columns"),
                name.at,
            ));
        }
        if columns.iter().any(|column| column.name == name.value) {
            return Err(Diagnostic::new(
                format!("`{name}` is declared twice"),
                name.at,
            ));
        }
        columns.push(Column {
            name: name.value.clone(),
            ty: def.ty,
            not_null: def.not_null,
            check: None,
        });
    }
    let scope = Scope::declared(&columns);
    let checks = schema
        .columns
        .iter()
        .map(|def| {
            let Some(check) = &def.check else {
                return Ok(None);
            };
            Ok(Some(Check {
                text: check.to_string(),
                expr: scope.condition(check)?,
            }))
        })
        .collect::<Result<Vec<_>>>()?;
    for (column, check) in columns.iter_mut().zip(checks) {
        column.check = check;
    }
    let mut unique: Vec<Vec<String>> = Vec::new();
    for names in &schema.unique {
        let mut key: Vec<String> = Vec::new();
        for name in names {
            let Some(column) = columns.iter().find(|column| column.name == name.value) else {
                return Err(Diagnostic::new(
                    format!("UNIQUE names `{name}`, which isn't a column"),
                    name.at,
                )
                .did_you_mean(
                    &name.value,
                    columns.iter().map(|column| column.name.as_str()),
                    crate::print::ident,
                ));
            };
            if matches!(column.ty, Type::Jsonb | Type::Array(_)) {
                return Err(Diagnostic::new(
                    format!("UNIQUE can't use `{name}`: {} has no key order", column.ty),
                    name.at,
                )
                .hint("declare the part you need as its own column"));
            }
            if key.contains(&name.value) {
                return Err(Diagnostic::new(
                    format!("UNIQUE names `{name}` twice"),
                    name.at,
                ));
            }
            key.push(name.value.clone());
        }
        unique.push(key);
    }
    Ok(Version {
        number: schema.version,
        columns,
        unique,
        description: schema.description.clone(),
        upcast: Vec::new(),
    })
}

/// The implied upcast when `new` only adds nullable columns to `old`, or an error naming
/// what breaks.
fn additive(old: &Version, new: &Version, event: &Name) -> Result<Vec<Expr>> {
    let breaking = |what: String| {
        Diagnostic::new(
            format!("version {} {what}, which breaks stored events", new.number),
            event.at,
        )
        .hint(format!(
            "say how to read them: `UPCAST FROM {} AS SELECT …`",
            old.number
        ))
    };
    if let Some(gone) = old.columns.iter().find(|c| new.column(&c.name).is_none()) {
        return Err(breaking(format!("drops `{}`", gone.name)));
    }
    new.columns
        .iter()
        .map(|column| match old.column(&column.name) {
            Some(before) if before.ty != column.ty => Err(breaking(format!(
                "changes `{}` from {} to {}",
                column.name, before.ty, column.ty
            ))),
            Some(before) if column.not_null && !before.not_null => {
                Err(breaking(format!("makes `{}` NOT NULL", column.name)))
            }
            Some(_) => Ok(Expr::column(&column.name, column.ty)),
            None if column.not_null => Err(breaking(format!("adds `{}` as NOT NULL", column.name))),
            None => Ok(Expr::null(column.ty)),
        })
        .collect()
}

/// `UNIQUE` is enforced on what's stored, over every version. So a column in it can't be one
/// an upcast computes: older events would hold a value the constraint doesn't see.
fn unique_is_stored(event: &EventType, name: &Name) -> Result<()> {
    let latest = event.latest();
    for column in latest.unique.iter().flatten() {
        for pair in event.versions.windows(2) {
            let (old, new) = (&pair[0], &pair[1]);
            let Some(at) = new.columns.iter().position(|c| c.name == *column) else {
                if old.column(column).is_some() {
                    return Err(computed(column, new.number, name));
                }
                continue;
            };
            let expected = match old.column(column) {
                Some(before) => Expr::column(column.as_str(), before.ty),
                None => Expr::null(new.columns[at].ty),
            };
            if new.upcast[at] != expected {
                return Err(computed(column, new.number, name));
            }
        }
    }
    Ok(())
}

fn computed(column: &str, version: u32, event: &Name) -> Diagnostic {
    Diagnostic::new(
        format!(
            "UNIQUE can't use `{column}`: version {version} changes how older events read it, \
             and UNIQUE compares what's stored"
        ),
        event.at,
    )
}
