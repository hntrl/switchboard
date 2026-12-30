//! Runs statements against the log.

use std::collections::HashMap;
use std::slice;

use deadpool_postgres::Transaction;
use serde_json::{Map, Value};
use switchboard_compiler as compiler;
use switchboard_dialect::ast::{self, Statement};
use switchboard_dialect::catalog::{Catalog, Change, EventType, Offer, Version};
use switchboard_dialect::{Diagnostic, bind, bound, event_name};
use tokio_postgres::error::SqlState;
use tokio_postgres::{IsolationLevel, Row};

use crate::Store;
use crate::catalog::{self, Folded};
use crate::error::{Error, Failure, Result};
use crate::events::{Appended, NewEvent, Writer};
use crate::projections::{hold_for, reads, replan};

/// The most rows one SELECT returns.
pub const MAX_ROWS: u64 = 1000;

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// A DDL statement, recorded in the log at `position`.
    Changed {
        event: String,
        /// The type's latest version, now or when it was dropped.
        version: u32,
        position: i64,
    },
    /// An MCP server was attached, altered or detached, recorded at `position`.
    McpServer {
        server: String,
        /// The events it writes, or wrote until now.
        events: Vec<String>,
        position: i64,
    },
    /// A target type, a target, a subscription, a projection or an aggregate was created,
    /// altered or dropped.
    Defined {
        /// `target_type`, `target`, `subscription`, `projection` or `aggregate`.
        resource: &'static str,
        name: String,
        /// `None` if `IF NOT EXISTS` left it alone.
        position: Option<i64>,
    },
    /// A key was resumed.
    Key {
        subscription: String,
        key: String,
        /// The event it delivers next.
        next: Option<i64>,
    },
    Inserted(Vec<Appended>),
    Rows {
        rows: Vec<Map<String, Value>>,
        /// More rows matched than [`MAX_ROWS`].
        truncated: bool,
    },
}

/// What the MCP server of an ATTACH or a REFRESH offers, by the statement's index in its call.
pub type Offers = HashMap<usize, Vec<Offer>>;

impl Store {
    /// Runs one statement, as `caller`.
    pub async fn execute(&self, caller: &str, statement: &Statement) -> Result<Outcome> {
        let offers = Offers::new();
        let ran = self.run(caller, slice::from_ref(statement), &offers).await;
        let mut outcomes = ran.map_err(|failure| failure.error)?;
        Ok(outcomes.pop().expect("one outcome per statement"))
    }

    /// Runs `statements` in order, as `caller`, in one transaction. Each sees what the ones
    /// before it did, and if one fails, nothing any of them did stays.
    pub async fn run(
        &self,
        caller: &str,
        statements: &[Statement],
        offers: &Offers,
    ) -> Result<Vec<Outcome>, Failure> {
        let selects: Vec<_> = statements
            .iter()
            .enumerate()
            .filter_map(|(n, statement)| match statement {
                Statement::Select(select) => Some((n, select)),
                _ => None,
            })
            .collect();
        let failed = |n, error| Failure::at(statements, n, error);
        if selects.len() == statements.len() {
            for &(n, select) in &selects {
                if let Some(position) = select.min_position {
                    let waited = self.wait_for(select, position.cast_signed()).await;
                    waited.map_err(|error| failed(n, error))?;
                }
            }
            for &(n, select) in &selects {
                let routed = self.route_for(select).await;
                routed.map_err(|error| failed(n, error))?;
            }
            // One snapshot, so the catalog matches the events it describes.
            let mut client = self.connection().await?;
            let tx = client
                .build_transaction()
                .isolation_level(IsolationLevel::RepeatableRead)
                .read_only(true)
                .start()
                .await?;
            let folded = self.folded(&tx).await?;
            let mut outcomes = Vec::with_capacity(selects.len());
            for (n, select) in selects {
                let read = read(&tx, &folded.catalog, select).await;
                outcomes.push(read.map_err(|error| failed(n, error))?);
            }
            return Ok(outcomes);
        }
        // Before the writer's lock, which nothing should wait with.
        for (n, select) in selects {
            if let Some(position) = select.min_position {
                let waited = self.wait_before_writing(select, position.cast_signed());
                waited.await.map_err(|error| failed(n, error))?;
            }
        }
        let mut client = self.connection().await?;
        let mut writer = self.begin(client.transaction().await?, caller).await?;
        let mut outcomes = Vec::with_capacity(statements.len());
        for (n, statement) in statements.iter().enumerate() {
            let applied = self.apply(&mut writer, statement, offers.get(&n)).await;
            outcomes.push(applied.map_err(|error| failed(n, error))?);
        }
        self.commit(writer).await?;
        let frees = |statement: &Statement| {
            matches!(
                statement,
                Statement::ResumeKey { .. } | Statement::SkipEvent { .. }
            )
        };
        if statements.iter().any(frees) {
            // A parked key that's free again is work for whoever is waiting.
            self.wake();
        }
        Ok(outcomes)
    }

    /// Runs one statement of a call that writes.
    async fn apply(
        &self,
        writer: &mut Writer<'_>,
        statement: &Statement,
        offers: Option<&Vec<Offer>>,
    ) -> Result<Outcome> {
        match statement {
            Statement::Select(select) => {
                self.route_within(writer, select).await?;
                // The writer has the log, so nothing has been committed since it began.
                let committed = *self.appended.borrow();
                hold_for(&writer.tx, select, committed).await?;
                let folded = self.folded(&writer.tx).await?;
                read(&writer.tx, &folded.catalog, select).await
            }
            Statement::Insert(insert) => self.insert(writer, insert).await,
            Statement::CreateEvent { .. }
            | Statement::AddVersion { .. }
            | Statement::DropEvent { .. } => self.change(writer, statement).await,
            Statement::CreateTargetType { .. }
            | Statement::DropTargetType { .. }
            | Statement::CreateTarget { .. }
            | Statement::AlterTarget { .. }
            | Statement::DropTarget { .. }
            | Statement::CreateSubscription(_)
            | Statement::AlterSubscription(_)
            | Statement::DropSubscription { .. } => self.define(writer, statement).await,
            Statement::CreateProjection { .. }
            | Statement::AlterProjection { .. }
            | Statement::DropProjection { .. }
            | Statement::CreateAggregate(_) => self.project_as(writer, statement).await,
            Statement::ResumeKey { .. } | Statement::SkipEvent { .. } => {
                self.recover(writer, statement).await
            }
            Statement::SetMcpToken { .. } | Statement::SetAutoRefresh { .. } => {
                self.alter_server(writer, statement).await
            }
            Statement::DetachMcpServer { .. } => self.detach(writer, statement).await,
            Statement::AttachMcpServer { server, .. } | Statement::RefreshMcpServer { server } => {
                let Some(offers) = offers else {
                    return Err(Error::Rejected(Diagnostic::new(
                        "only the service can call an MCP server",
                        server.at,
                    )));
                };
                self.attach(writer, statement, offers).await
            }
        }
    }

    pub(crate) async fn select(&self, select: &ast::Select) -> Result<Outcome> {
        // It names no caller, as a SELECT appends nothing.
        self.execute("", &Statement::Select(select.clone())).await
    }

    async fn insert(&self, writer: &mut Writer<'_>, insert: &ast::Insert) -> Result<Outcome> {
        let catalog = self.folded(&writer.tx).await?;
        let bound = bind::insert(&catalog.catalog, insert)?;
        let version = bound.event.latest();
        let mut appended = Vec::with_capacity(bound.rows.len());
        for row in bound.rows {
            if let Some(id) = &row.id
                && let Some(existing) = writer.existing(id).await?
            {
                appended.push(existing);
                continue;
            }
            let data = Value::Object(row.data);
            check(writer, version, &data).await?;
            unique(writer, &bound.event, &data).await?;
            let Value::Object(data) = data else {
                unreachable!("built as an object above");
            };
            let event = NewEvent {
                event: &bound.event.name,
                version: version.number,
                id: row.id.as_deref(),
                data,
                occurred_at: row.occurred_at,
                in_response_to: &bound.in_response_to,
            };
            appended.push(writer.append(event).await?);
        }
        Ok(Outcome::Inserted(appended))
    }

    async fn change(&self, writer: &mut Writer<'_>, statement: &Statement) -> Result<Outcome> {
        let folded = self.folded(&writer.tx).await?;
        let change = folded.catalog.change(statement)?;
        let (event, position) = define(writer, &folded, statement, &change).await?;
        replan(writer, &folded.catalog, [&change], position).await?;
        Ok(Outcome::Changed {
            event: event.name.clone(),
            version: event.latest().number,
            position,
        })
    }
}

/// The rows of `select`, as `tx` sees things.
async fn read(tx: &Transaction<'_>, catalog: &Catalog, select: &ast::Select) -> Result<Outcome> {
    let bound = bind::select(catalog, select)?;
    let reads = reads(tx, select).await?;
    let sql = compiler::select(&bound, &reads, MAX_ROWS + 1);
    let explained = compiler::select(&bound, &reads.explained(), MAX_ROWS + 1);
    let found = if explained == sql {
        tx.query(&sql, &[]).await?
    } else {
        tx.batch_execute("SAVEPOINT read").await?;
        let found = match tx.query(&sql, &[]).await.map_err(Error::from) {
            // Again, to say which event an upcast fails on.
            Err(Error::Rejected(_)) => {
                tx.batch_execute("ROLLBACK TO SAVEPOINT read").await?;
                tx.query(&explained, &[]).await?
            }
            found => found?,
        };
        tx.batch_execute("RELEASE SAVEPOINT read").await?;
        found
    };
    let mut rows = rows(&bound, &found)?;
    let truncated = rows.len() as u64 > MAX_ROWS;
    if truncated {
        rows.pop();
    }
    Ok(Outcome::Rows { rows, truncated })
}

/// What `select` found, by output name.
pub(crate) fn rows(select: &bound::Select, found: &[Row]) -> Result<Vec<Map<String, Value>>> {
    let row = |row: &Row| {
        let outputs = select.outputs.iter().enumerate();
        let value = |(n, output): (usize, &bound::Output)| {
            let value: Option<Value> = row.try_get(n)?;
            Ok((output.name.clone(), value.unwrap_or_default()))
        };
        outputs.map(value).collect()
    };
    found.iter().map(row).collect()
}

/// Makes an event type's change to the indexes, and records it.
pub(crate) async fn define<'c>(
    writer: &mut Writer<'_>,
    folded: &Folded,
    statement: &Statement,
    change: &'c Change,
) -> Result<(&'c EventType, i64)> {
    let event = match change {
        Change::Created(event) => {
            create_indexes(writer, event).await?;
            event
        }
        Change::Altered(event) => {
            writer
                .tx
                .batch_execute(&compiler::plan_upcast(event))
                .await?;
            drop_indexes(writer, folded, &event.name).await?;
            create_indexes(writer, event).await?;
            event
        }
        Change::Dropped(event) => {
            drop_indexes(writer, folded, &event.name).await?;
            event
        }
        _ => unreachable!("not an event type's change"),
    };
    let position = record(writer, statement, change).await?;
    Ok((event, position))
}

/// Appends the catalog event for `change`, and returns its position.
pub(crate) async fn record(
    writer: &mut Writer<'_>,
    statement: &Statement,
    change: &Change,
) -> Result<i64> {
    let (name, data) = catalog::event(statement, change)?;
    let recorded = writer
        .append(NewEvent {
            event: name,
            version: 1,
            id: None,
            data,
            occurred_at: None,
            in_response_to: &[],
        })
        .await?;
    Ok(recorded.position)
}

async fn check(writer: &Writer<'_>, version: &Version, data: &Value) -> Result<()> {
    let Some(sql) = compiler::checks(version) else {
        return Ok(());
    };
    let results: Vec<Option<bool>> = writer.tx.query_one(&sql, &[data]).await?.get(0);
    let checks = version
        .columns
        .iter()
        .filter_map(|column| Some((&column.name, column.check.as_ref()?)));
    for ((column, check), passed) in checks.zip(results) {
        // As in Postgres, a NULL result passes.
        if passed == Some(false) {
            return Err(Error::rejected(format!(
                "`{column}` is {}, which fails CHECK ({})",
                data[column], check.text
            )));
        }
    }
    Ok(())
}

async fn unique(writer: &Writer<'_>, event: &EventType, data: &Value) -> Result<()> {
    for columns in &event.latest().unique {
        let holder = writer
            .tx
            .query_opt(&compiler::unique_holder(event, columns), &[data])
            .await?;
        if let Some(holder) = holder {
            let (id, position): (String, i64) = (holder.get(0), holder.get(1));
            return Err(Error::Rejected(
                Diagnostic::new(
                    format!(
                        "UNIQUE ({}) on {} is already taken by the event at _position \
                         {position}, _id '{id}'",
                        columns.join(", "),
                        event_name(&event.name)
                    ),
                    None,
                )
                .hint(format!(
                    "read it: SELECT * FROM {} WHERE _position = {position}",
                    event_name(&event.name)
                )),
            ));
        }
    }
    Ok(())
}

async fn create_indexes(writer: &Writer<'_>, event: &EventType) -> Result<()> {
    for (n, columns) in event.latest().unique.iter().enumerate() {
        let sql =
            compiler::create_unique_index(&index_name(writer.next_position(), n), event, columns);
        writer.tx.batch_execute(&sql).await.map_err(|error| {
            if error.code() == Some(&SqlState::UNIQUE_VIOLATION) {
                Error::rejected(format!(
                    "stored events already repeat UNIQUE ({})",
                    columns.join(", ")
                ))
            } else {
                error.into()
            }
        })?;
    }
    Ok(())
}

async fn drop_indexes(writer: &Writer<'_>, folded: &Folded, event: &str) -> Result<()> {
    let event = folded.catalog.event(&event.into())?;
    for n in 0..event.latest().unique.len() {
        let name = index_name(folded.defined_at[&event.name], n);
        writer
            .tx
            .batch_execute(&compiler::drop_index(&name))
            .await?;
    }
    Ok(())
}

/// Named for the catalog event that defined it.
fn index_name(defined_at: i64, n: usize) -> String {
    format!("unique_{defined_at}_{n}")
}
