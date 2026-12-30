//! Runs statements against the log.

use serde_json::{Map, Value};
use switchboard_compiler as compiler;
use switchboard_dialect::ast::{self, Statement};
use switchboard_dialect::catalog::{Change, EventType, Version};
use switchboard_dialect::{Diagnostic, bind, bound, event_name};
use tokio_postgres::error::SqlState;
use tokio_postgres::{IsolationLevel, Row};

use crate::Store;
use crate::catalog::{self, Folded};
use crate::error::{Error, Result};
use crate::events::{Appended, NewEvent, Writer};
use crate::projections::{reads, replan};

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

impl Store {
    /// Runs one statement in its own transaction, as `caller`.
    pub async fn execute(&self, caller: &str, statement: &Statement) -> Result<Outcome> {
        match statement {
            Statement::Select(select) => self.select(select).await,
            Statement::Insert(insert) => self.insert(caller, insert).await,
            Statement::CreateEvent { .. }
            | Statement::AddVersion { .. }
            | Statement::DropEvent { .. } => self.change(caller, statement).await,
            Statement::CreateTargetType { .. }
            | Statement::DropTargetType { .. }
            | Statement::CreateTarget { .. }
            | Statement::AlterTarget { .. }
            | Statement::DropTarget { .. }
            | Statement::CreateSubscription(_)
            | Statement::AlterSubscription(_)
            | Statement::DropSubscription { .. } => self.define(caller, statement).await,
            Statement::CreateProjection { .. }
            | Statement::AlterProjection { .. }
            | Statement::DropProjection { .. }
            | Statement::CreateAggregate(_) => self.project_as(caller, statement).await,
            Statement::ResumeKey { .. } | Statement::SkipEvent { .. } => {
                self.recover(statement).await
            }
            Statement::SetMcpToken { .. } | Statement::SetAutoRefresh { .. } => {
                self.alter_server(caller, statement).await
            }
            Statement::DetachMcpServer { .. } => self.detach(caller, statement).await,
            Statement::AttachMcpServer { server, .. } | Statement::RefreshMcpServer { server } => {
                Err(Error::Rejected(Diagnostic::new(
                    "only the service can call an MCP server",
                    server.at,
                )))
            }
        }
    }

    pub(crate) async fn select(&self, select: &ast::Select) -> Result<Outcome> {
        self.route_for(select).await?;
        if let Some(position) = select.min_position {
            self.wait_for(select, position.cast_signed()).await?;
        }
        let mut client = self.connection().await?;
        // One snapshot, so the catalog matches the events it describes.
        let tx = client
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .await?;
        let catalog = self.catalog.current(&tx).await?;
        let (serving, reads) = reads(&tx, &catalog.catalog, select).await?;
        let bound = bind::select(serving.as_ref().unwrap_or(&catalog.catalog), select)?;
        let found = tx
            .query(&compiler::select(&bound, &reads, MAX_ROWS + 1), &[])
            .await?;
        let mut rows = rows(&bound, &found)?;
        let truncated = rows.len() as u64 > MAX_ROWS;
        if truncated {
            rows.pop();
        }
        Ok(Outcome::Rows { rows, truncated })
    }

    async fn insert(&self, caller: &str, insert: &ast::Insert) -> Result<Outcome> {
        let mut client = self.connection().await?;
        let mut writer = Writer::begin(client.transaction().await?, caller).await?;
        let catalog = self.catalog.current(&writer.tx).await?;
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
            check(&writer, version, &data).await?;
            unique(&writer, &bound.event, &data).await?;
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
        self.commit(writer).await?;
        Ok(Outcome::Inserted(appended))
    }

    async fn change(&self, caller: &str, statement: &Statement) -> Result<Outcome> {
        let mut client = self.connection().await?;
        let mut writer = Writer::begin(client.transaction().await?, caller).await?;
        let folded = self.catalog.current(&writer.tx).await?;
        let change = folded.catalog.change(statement)?;
        let (event, position) = define(&mut writer, &folded, statement, &change).await?;
        replan(&writer, &folded.catalog, [&change], position).await?;
        self.commit(writer).await?;
        Ok(Outcome::Changed {
            event: event.name.clone(),
            version: event.latest().number,
            position,
        })
    }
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
            verify_upcast(writer, event).await?;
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

/// Older events are all in the log already, so an upcast that reads every one of them now
/// can't fail later.
async fn verify_upcast(writer: &Writer<'_>, event: &EventType) -> Result<()> {
    let version = event.latest().number;
    let nulls: i64 = match writer
        .tx
        .query_one(&compiler::verify_upcast(event), &[])
        .await
        .map_err(Error::from)
    {
        Ok(row) => row.get(0),
        Err(Error::Rejected(problem)) => {
            return Err(Error::rejected(format!(
                "the UPCAST fails on a stored event: {}",
                problem.message
            )));
        }
        Err(error) => return Err(error),
    };
    if nulls > 0 {
        return Err(Error::rejected(format!(
            "the UPCAST leaves a NOT NULL column of version {version} NULL on {nulls} stored \
             events"
        )));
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
