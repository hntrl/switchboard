//! An in-memory log that runs bound statements the obvious way: a list of events, scanned.
//! The differential runner checks that the store, which compiles them to SQL, agrees.
//!
//! It shares the dialect with the store, so it checks what statements do, not how they
//! parse or bind.

mod eval;
mod fold;
mod queue;

use std::cmp::Ordering;
use std::collections::BTreeMap;

use jiff::Timestamp;
use serde_json::{Map, Value, json};
use switchboard_dialect::ast::{self, Statement};
use switchboard_dialect::bound::{PAYLOAD, Read, Relation};
use switchboard_dialect::catalog::{Catalog, Change, EventType, Version};
use switchboard_dialect::types::Const;
use switchboard_dialect::{Diagnostic, bind};

pub use eval::json_equal;
use eval::{eval, holds};
use queue::Queue;

/// What a caller can't predict: the ids the layer generates start with this.
pub const GENERATED: &str = "generated-";

/// A row under evaluation, by column key.
type Row = BTreeMap<String, Const>;

#[derive(Default)]
pub struct Log {
    catalog: Catalog,
    events: Vec<Event>,
    /// By subscription.
    queues: BTreeMap<String, Queue>,
}

#[derive(Clone, Default)]
struct Event {
    name: String,
    version: u32,
    id: String,
    data: Map<String, Value>,
    occurred_at: Option<Timestamp>,
    /// Close to when the store recorded its own, and never shown.
    recorded_at: Timestamp,
    appended_by: String,
    in_response_to: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Changed {
        position: usize,
    },
    /// `IF NOT EXISTS` left it alone.
    Kept,
    /// A key skipped an event, and `next` is the first one still waiting.
    Skipped {
        next: Option<usize>,
    },
    /// Each row's position, and whether it was there already.
    Inserted(Vec<(usize, bool)>),
    /// Without `_recorded_at`, which only the store knows.
    Rows(Vec<Map<String, Value>>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// The statement can't run.
    Rejected(String),
    /// An expression fails on some row, like a division by zero. SQL doesn't say which
    /// expressions get evaluated, so Postgres may fail or not.
    MayFail(String),
}

type Result<T, E = Error> = std::result::Result<T, E>;

impl From<Diagnostic> for Error {
    fn from(problem: Diagnostic) -> Self {
        Self::Rejected(problem.to_string())
    }
}

impl Log {
    pub fn execute(&mut self, caller: &str, statement: &Statement) -> Result<Outcome> {
        match statement {
            Statement::Select(select) => {
                self.route_for(select)?;
                self.select(select).map(Outcome::Rows)
            }
            Statement::ResumeKey { .. } | Statement::SkipEvent { .. } => self.skip(statement),
            Statement::Insert(insert) => self.insert(caller, insert),
            Statement::AttachMcpServer { .. } | Statement::RefreshMcpServer { .. } => {
                Err(Error::Rejected("there are no MCP servers here".to_owned()))
            }
            _ => self.change(caller, statement),
        }
    }

    /// The position of the last event.
    pub fn head(&self) -> usize {
        self.events.len()
    }

    /// Appends a `system.error` the store recorded: a projection that stopped. Which
    /// expressions fail is up to Postgres, so this can only check that the projection may
    /// fail at the position the event names.
    pub fn stopped(&mut self, id: String, data: Map<String, Value>) -> Result<()> {
        let name = data.get("name").and_then(Value::as_str).unwrap_or_default();
        let until = data.get("position").and_then(Value::as_u64).unwrap_or(0);
        let projection = self.catalog.projected(&name.into())?;
        let until = usize::try_from(until).expect("64 bits");
        if self.projection(&projection, until).is_ok() {
            return Err(Error::Rejected(format!("{name} can't fail at {until}")));
        }
        self.append("system.error", id, data, "switchboard");
        Ok(())
    }

    /// Appends an event of the log's own.
    fn append(&mut self, name: &str, id: String, data: Map<String, Value>, by: &str) {
        self.events.push(Event {
            name: name.to_owned(),
            version: 1,
            id,
            data,
            occurred_at: None,
            recorded_at: Timestamp::now(),
            appended_by: by.to_owned(),
            in_response_to: Vec::new(),
        });
    }

    fn select(&self, select: &ast::Select) -> Result<Vec<Map<String, Value>>> {
        let bound = bind::select(&self.catalog, select)?;
        let head = self.events.len();
        let until = select.as_of.map(|at| usize::try_from(at).expect("64 bits"));
        let until = until.unwrap_or(head);
        if until > head {
            return Err(Error::Rejected(format!("the log is only at {head}")));
        }
        // Evaluated for every row, kept or not: Postgres may, and then it fails if one does.
        let evaluate = |row: &Row| -> Result<Option<Vec<Const>>> {
            let passes = match &bound.filter {
                Some(filter) => holds(filter, row)? == Some(true),
                None => true,
            };
            let keys = bound.order_by.iter().map(|order| eval(&order.expr, row));
            let keys = keys.collect::<Result<Vec<_>>>()?;
            for output in &bound.outputs {
                eval(&output.expr, row)?;
            }
            Ok(passes.then_some(keys))
        };
        for row in blanks(&bound.relation)? {
            evaluate(&row)?;
        }
        let mut kept: Vec<(Vec<Const>, Row)> = Vec::new();
        for row in self.relation(&bound.relation, until)? {
            if let Some(keys) = evaluate(&row)? {
                kept.push((keys, row));
            }
        }
        kept.sort_by(|(left, _), (right, _)| {
            let keys = left.iter().zip(right).zip(&bound.order_by);
            keys.map(|((left, right), order)| match (left, right) {
                (Const::Null, Const::Null) => Ordering::Equal,
                (Const::Null, _) if order.nulls_first => Ordering::Less,
                (Const::Null, _) => Ordering::Greater,
                (_, Const::Null) if order.nulls_first => Ordering::Greater,
                (_, Const::Null) => Ordering::Less,
                _ if order.descending => eval::compare(right, left),
                _ => eval::compare(left, right),
            })
            .find(|ordering| ordering.is_ne())
            .unwrap_or(Ordering::Equal)
        });
        let offset = usize::try_from(bound.offset).unwrap_or(usize::MAX);
        kept.drain(..offset.min(kept.len()));
        if let Some(limit) = bound.limit {
            kept.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        }
        kept.iter()
            .map(|(_, row)| {
                let outputs = bound.outputs.iter().filter(|o| o.name != "_recorded_at");
                outputs
                    .map(|output| {
                        let value = eval(&output.expr, row)?.to_json().unwrap_or_default();
                        Ok((output.name.clone(), value))
                    })
                    .collect()
            })
            .collect()
    }

    /// The rows of a FROM, as of the position `until`.
    fn relation(&self, relation: &Relation, until: usize) -> Result<Vec<Row>> {
        match relation {
            Relation::View { view, rows } => return self.view(*view, rows),
            Relation::Projection(projection) => return self.projection(projection, until),
            Relation::Fold(fold) => return self.groups(fold, until),
            Relation::Join(join) => return self.join(join, until),
            Relation::Log | Relation::Events { .. } => {}
        }
        let events = self.events.iter().take(until).enumerate();
        let rows = events.filter_map(|(n, event)| {
            let declared = match relation {
                Relation::Log => Ok(Row::new()),
                Relation::Events { reads, .. } => {
                    declared(event, reads.iter().find(|read| reads_event(read, event))?)
                }
                _ => unreachable!("handled above"),
            };
            Some(declared.map(|mut row| {
                row.extend(system(n + 1, event));
                row
            }))
        });
        rows.collect()
    }

    fn insert(&mut self, caller: &str, insert: &ast::Insert) -> Result<Outcome> {
        let bound = bind::insert(&self.catalog, insert)?;
        let version = bound.event.latest();
        let mut events = self.events.clone();
        let mut inserted = Vec::new();
        for row in bound.rows {
            let existing = events
                .iter()
                .position(|e| e.appended_by == caller && Some(&e.id) == row.id.as_ref());
            if let Some(n) = existing {
                inserted.push((n + 1, true));
                continue;
            }
            let position = events.len() + 1;
            let event = Event {
                name: bound.event.name.clone(),
                version: version.number,
                id: row.id.unwrap_or_else(|| format!("{GENERATED}{position}")),
                data: row.data,
                occurred_at: row.occurred_at,
                recorded_at: Timestamp::now(),
                appended_by: caller.to_owned(),
                in_response_to: bound.in_response_to.clone(),
            };
            let columns = stored(&event, version);
            for column in &version.columns {
                if let Some(check) = &column.check
                    && holds(&check.expr, &columns)? == Some(false)
                {
                    return Err(Error::Rejected(format!("{} fails its CHECK", column.name)));
                }
            }
            events.push(event);
            unique(&events, &bound.event)?;
            inserted.push((position, false));
        }
        self.events = events;
        Ok(Outcome::Inserted(inserted))
    }

    fn change(&mut self, caller: &str, statement: &Statement) -> Result<Outcome> {
        let change = self.catalog.change(statement)?;
        if let Change::Subscribed(new) = &change
            && let Ok(old) = self.catalog.subscription(&new.name.as_str().into())
            && old.query != new.query
        {
            self.route(&new.name)?;
        }
        let (name, data) = match &change {
            Change::Kept(_) => return Ok(Outcome::Kept),
            Change::Dropped(event) => ("system.event.dropped", json!({ "name": event.name })),
            Change::Created(event) | Change::Altered(event) => {
                let latest = event.latest();
                // Stored events are upcast only when something reads them.
                blanks(&Relation::Events {
                    reads: vec![Read {
                        event: event.clone(),
                        version: latest.number,
                    }],
                    columns: Vec::new(),
                })?;
                unique(&self.events, event)?;
                let name = match &change {
                    Change::Created(_) => "system.event.created",
                    _ => "system.event.altered",
                };
                let data = json!({
                    "name": event.name,
                    "version": latest.number,
                    "definition": statement.to_string(),
                });
                (name, data)
            }
            Change::Projected(projection) => {
                let name = match projection.version {
                    1 => "system.projection.created",
                    _ => "system.projection.altered",
                };
                let data = json!({
                    "name": projection.name,
                    "version": projection.version,
                    "definition": statement.to_string(),
                });
                (name, data)
            }
            Change::DroppedProjection(old) => {
                ("system.projection.dropped", json!({ "name": old.name }))
            }
            Change::Aggregate(aggregate) => {
                let definition = statement.to_string();
                let data = json!({ "name": aggregate.name, "definition": definition });
                ("system.aggregate.created", data)
            }
            change => self.delivery(change),
        };
        let Value::Object(data) = data else {
            unreachable!("built as an object above");
        };
        let position = self.events.len() + 1;
        self.append(name, format!("{GENERATED}{position}"), data, caller);
        self.catalog.apply(change.clone());
        match change {
            Change::Subscribed(new) => self.subscribed(&new.name, position)?,
            Change::Unsubscribed(old) => drop(self.queues.remove(&old.name)),
            _ => {}
        }
        Ok(Outcome::Changed { position })
    }
}

/// An all-NULL event at each version `relation` reads. Postgres works out constants while
/// planning, so `1 / 0` can fail even where there are no rows.
fn blanks(relation: &Relation) -> Result<Vec<Row>> {
    let system = || {
        let columns = system(0, &Event::default());
        columns
            .into_keys()
            .map(|key| (key, Const::Null))
            .collect::<Row>()
    };
    let reads = match relation {
        Relation::Events { reads, .. } => reads,
        Relation::Log => return Ok(vec![system()]),
        Relation::View { view, .. } => {
            let columns = view.columns().iter();
            let blank = columns.map(|(name, _)| ((*name).to_owned(), Const::Null));
            return Ok(vec![blank.collect()]);
        }
        _ => return Ok(vec![fold::blank(relation)?]),
    };
    let versions = reads.iter().flat_map(|read| {
        let versions = read.event.versions.iter().map(|version| version.number);
        versions
            .filter(|n| *n <= read.version)
            .map(move |n| (read, n))
    });
    versions
        .map(|(read, version)| {
            let blank = Event {
                version,
                ..Event::default()
            };
            let mut row = upcast(&blank, read, false)?;
            row.extend(system());
            Ok(row)
        })
        .collect()
}

/// Whether `read` covers `event`: the type, at a version it reaches.
fn reads_event(read: &Read, event: &Event) -> bool {
    event.name == read.event.name
        && (read.event.first().number..=read.version).contains(&event.version)
}

/// The declared columns of `event`, upcast to the version `read` asks for.
fn declared(event: &Event, read: &Read) -> Result<Row> {
    upcast(event, read, true)
}

/// [`declared`], which `checks` that no `NOT NULL` column is NULL.
fn upcast(event: &Event, read: &Read, checks: bool) -> Result<Row> {
    let written = read.event.version(event.version).expect("reads_event");
    let mut row = stored(event, written);
    for next in &read.event.versions {
        if (event.version + 1..=read.version).contains(&next.number) {
            let columns = next.columns.iter().zip(&next.upcast);
            row = columns
                .map(|(column, value)| {
                    let value = eval(value, &row)?;
                    if checks && column.not_null && value == Const::Null {
                        return Err(Error::MayFail(format!("{} would be NULL", column.name)));
                    }
                    Ok((column.name.clone(), value))
                })
                .collect::<Result<_>>()?;
        }
    }
    Ok(row)
}

/// The declared columns of `event`, at the version it was written with.
fn stored(event: &Event, version: &Version) -> Row {
    let columns = version.columns.iter().map(|column| {
        let value = event.data.get(&column.name);
        let value = value.map_or(Const::Null, |value| eval::from_json(value, column.ty));
        (column.name.clone(), value)
    });
    columns.collect()
}

fn system(position: usize, event: &Event) -> Row {
    let text = |text: &str| Const::Text(text.to_owned());
    let ids = event.in_response_to.iter().map(|id| text(id)).collect();
    let position = i64::try_from(position).expect("a short log");
    let columns = [
        ("_position", Const::Int(position)),
        ("_event", text(&event.name)),
        ("_version", Const::Int(event.version.into())),
        ("_id", text(&event.id)),
        (
            "_occurred_at",
            event.occurred_at.map_or(Const::Null, Const::Timestamptz),
        ),
        ("_recorded_at", Const::Timestamptz(event.recorded_at)),
        ("_appended_by", text(&event.appended_by)),
        ("_in_response_to", Const::Array(ids)),
        (PAYLOAD, Const::Json(Value::Object(event.data.clone()))),
    ];
    columns.map(|(key, value)| (key.to_owned(), value)).into()
}

/// Fails if two stored events share a `UNIQUE` key. A key with a NULL in it is never shared.
fn unique(events: &[Event], event: &EventType) -> Result<()> {
    for columns in &event.latest().unique {
        let mut seen: Vec<Vec<&Value>> = Vec::new();
        for stored in events {
            if stored.name != event.name || stored.version < event.first().number {
                continue;
            }
            let key: Option<Vec<&Value>> = columns.iter().map(|c| stored.data.get(c)).collect();
            let Some(key) = key else { continue };
            if seen.contains(&key) {
                return Err(Error::Rejected(format!("UNIQUE ({})", columns.join(", "))));
            }
            seen.push(key);
        }
    }
    Ok(())
}
