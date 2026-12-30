//! The conformance engine: runs sqllogictest records through the `run_statement` tool's own path,
//! on real Postgres.

use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use sqllogictest::{AsyncDB, DBOutput, DefaultColumnType};
use switchboard_mcp_events::{Config as Mcp, Listeners};
use switchboard_postgres::{InUse, Postgres};
use switchboard_server::sql::{self, Failure};
use switchboard_store::{Outcome, Store};
use tokio::net::TcpListener;
use tokio::sync::OnceCell;
use tokio_postgres::{Config, NoTls};
use tokio_util::sync::{CancellationToken, DropGuard};

/// Where this process's Postgres is, which it starts on first use. The data directories are in
/// .postgres, and each process takes the first one that's free. They aren't in target, where CI's
/// cache would restore them without their files.
pub async fn postgres() -> anyhow::Result<&'static str> {
    static POSTGRES: OnceCell<Postgres> = OnceCell::const_new();
    let postgres = POSTGRES.get_or_try_init(|| async {
        let directories = Path::new(env!("CARGO_MANIFEST_DIR")).join("../.postgres");
        for number in 0.. {
            match Postgres::start(&directories.join(number.to_string())).await {
                Err(error) if is_in_use(&error) => {}
                Ok(postgres) => {
                    drop_databases(postgres.url()).await?;
                    return Ok(postgres);
                }
                failed => return failed,
            }
        }
        unreachable!("the numbers don't run out")
    });
    Ok(postgres.await?.url())
}

fn is_in_use(error: &anyhow::Error) -> bool {
    error.downcast_ref::<InUse>().is_some()
}

/// Drops what earlier runs made. They leave their databases behind to look into.
async fn drop_databases(url: &str) -> anyhow::Result<()> {
    let (client, connection) = tokio_postgres::connect(url, NoTls).await?;
    tokio::spawn(connection);
    let names = "SELECT datname FROM pg_database WHERE datname LIKE 'swb%'";
    for row in client.query(names, &[]).await? {
        let name: &str = row.get(0);
        client
            .batch_execute(&format!("DROP DATABASE \"{name}\""))
            .await?;
    }
    Ok(())
}

/// One caller of a log.
pub struct Caller {
    pub log: Arc<Listeners>,
    pub name: String,
}

/// Drops and recreates `database` on this process's Postgres, and opens a log on it.
pub async fn fresh_store(database: &str) -> anyhow::Result<Store> {
    let config: Config = postgres().await?.parse()?;
    let (admin, connection) = config.connect(NoTls).await?;
    tokio::spawn(connection);
    // Separate statements: neither may run inside the implicit transaction of a batch.
    admin
        .batch_execute(&format!(
            "DROP DATABASE IF EXISTS \"{database}\" WITH (FORCE)"
        ))
        .await?;
    admin
        .batch_execute(&format!("CREATE DATABASE \"{database}\""))
        .await?;
    open_store(database).await
}

/// The log in a database that's already there, as after a restart.
pub async fn open_store(database: &str) -> anyhow::Result<Store> {
    let mut config: Config = postgres().await?.parse()?;
    Ok(Store::connect(config.dbname(database).clone()).await?)
}

/// [`fresh_store`], with what `ATTACH MCP SERVER` needs.
pub async fn fresh_log(database: &str) -> anyhow::Result<Arc<Listeners>> {
    let store = fresh_store(database).await?;
    Ok(Arc::new(Listeners::new(Arc::new(store), Mcp::default())))
}

/// Serves `log` on `port`, or any if it's 0, until the guard is dropped, to web pages from
/// `origins` too. Returns the URL to attach it by.
pub async fn serve(log: Arc<Listeners>, port: u16, origins: Vec<String>) -> (String, DropGuard) {
    let socket = TcpListener::bind(("127.0.0.1", port))
        .await
        .expect("a port");
    let address = socket.local_addr().expect("an address");
    let stopping = CancellationToken::new();
    let router = switchboard_server::router(log, Vec::new(), origins, stopping.clone());
    let stopped = stopping.clone().cancelled_owned();
    tokio::spawn(
        axum::serve(socket, router)
            .with_graceful_shutdown(stopped)
            .into_future(),
    );
    (format!("http://{address}/mcp"), stopping.drop_guard())
}

#[async_trait::async_trait]
impl AsyncDB for Caller {
    type Error = Failure;
    type ColumnType = DefaultColumnType;

    /// `statement count` counts the events an INSERT added, so not the duplicates.
    async fn run(&mut self, text: &str) -> Result<DBOutput<DefaultColumnType>, Failure> {
        let mut outcomes = sql::run(&self.log, &self.name, None, text).await?;
        Ok(match outcomes.pop().expect("one outcome per statement") {
            Outcome::Changed { .. }
            | Outcome::McpServer { .. }
            | Outcome::Defined { .. }
            | Outcome::Key { .. } => DBOutput::StatementComplete(0),
            Outcome::Inserted(events) => DBOutput::StatementComplete(
                events.iter().filter(|event| !event.duplicate).count() as u64,
            ),
            Outcome::Rows { rows, .. } => DBOutput::Rows {
                types: vec![DefaultColumnType::Any; rows.first().map_or(0, |row| row.len())],
                rows: rows
                    .iter()
                    .map(|row| row.values().map(cell).collect())
                    .collect(),
            },
        })
    }

    async fn shutdown(&mut self) {}

    fn engine_name(&self) -> &str {
        "switchboard"
    }

    async fn sleep(duration: std::time::Duration) {
        tokio::time::sleep(duration).await;
    }
}

fn cell(value: &Value) -> String {
    match value {
        Value::Null => "NULL".to_owned(),
        Value::String(text) if text.is_empty() => "(empty)".to_owned(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}
