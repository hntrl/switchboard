//! The conformance engine: runs sqllogictest records against real Postgres.
//!
//! Statements go straight to Postgres until the dialect has statements, which proves the
//! harness and its database handling. Then they go through the layer's `sql` path.

use sqllogictest::{AsyncDB, DBOutput, DefaultColumnType};
use tokio_postgres::{Client, Config, Error, NoTls, SimpleQueryMessage};

/// The variable that names the Postgres server conformance runs on.
pub const DATABASE_URL: &str = "SWITCHBOARD_DATABASE_URL";

/// One connection to a conformance database.
pub struct Postgres {
    client: Client,
}

impl Postgres {
    /// Drops and recreates `database` on the server at `url`, and returns its config.
    pub async fn recreate(url: &str, database: &str) -> Result<Config, Error> {
        let admin = Self::connect(&url.parse()?).await?;
        // Separate statements: neither may run inside the implicit transaction of a batch.
        let admin = &admin.client;
        admin
            .batch_execute(&format!(
                "DROP DATABASE IF EXISTS \"{database}\" WITH (FORCE)"
            ))
            .await?;
        admin
            .batch_execute(&format!("CREATE DATABASE \"{database}\""))
            .await?;
        let mut config: Config = url.parse()?;
        config.dbname(database);
        Ok(config)
    }

    /// Connects to `config`, driving the connection on the current runtime.
    pub async fn connect(config: &Config) -> Result<Self, Error> {
        let (client, connection) = config.connect(NoTls).await?;
        tokio::spawn(connection);
        Ok(Self { client })
    }
}

#[async_trait::async_trait]
impl AsyncDB for Postgres {
    type Error = Error;
    type ColumnType = DefaultColumnType;

    async fn run(&mut self, sql: &str) -> Result<DBOutput<DefaultColumnType>, Error> {
        let mut columns = None;
        let mut rows = Vec::new();
        let mut affected = 0;
        for message in self.client.simple_query(sql).await? {
            match message {
                SimpleQueryMessage::RowDescription(description) => {
                    columns = Some(description.len())
                }
                SimpleQueryMessage::Row(row) => rows.push(
                    (0..row.len())
                        .map(|i| match row.get(i) {
                            None => "NULL".to_owned(),
                            Some("") => "(empty)".to_owned(),
                            Some(value) => value.to_owned(),
                        })
                        .collect(),
                ),
                SimpleQueryMessage::CommandComplete(n) => affected = n,
                _ => {}
            }
        }
        Ok(match columns {
            Some(n) => DBOutput::Rows {
                types: vec![DefaultColumnType::Any; n],
                rows,
            },
            None => DBOutput::StatementComplete(affected),
        })
    }

    async fn shutdown(&mut self) {}

    fn engine_name(&self) -> &str {
        "postgres"
    }

    async fn sleep(duration: std::time::Duration) {
        tokio::time::sleep(duration).await;
    }

    fn error_sql_state(error: &Error) -> Option<String> {
        error.code().map(|code| code.code().to_owned())
    }
}
