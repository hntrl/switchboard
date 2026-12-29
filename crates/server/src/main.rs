//! The Switchboard server.

use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::Parser;
use switchboard_store::Store;

/// Serves a durable event log over MCP at `/mcp`.
#[derive(Parser)]
#[command(name = "switchboard-server", version)]
struct Args {
    /// The Postgres database that holds the log. Its tables are created if missing.
    #[arg(long, env = "SWITCHBOARD_DATABASE_URL", hide_env_values = true)]
    database_url: String,

    /// The address to listen on. There's no access control, so keep it off public networks.
    #[arg(long, env = "SWITCHBOARD_LISTEN", default_value = "127.0.0.1:7922")]
    listen: SocketAddr,

    /// A `Host` to answer besides loopback, such as `switchboard.internal`. Repeatable.
    #[arg(long = "allow-host")]
    allowed_hosts: Vec<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let store = Store::open(&args.database_url)
        .await
        .context("couldn't open the log")?;
    let listener = tokio::net::TcpListener::bind(args.listen)
        .await
        .with_context(|| format!("couldn't listen on {}", args.listen))?;
    println!("listening on http://{}/mcp", listener.local_addr()?);
    axum::serve(
        listener,
        switchboard_server::router(Arc::new(store), args.allowed_hosts),
    )
    .with_graceful_shutdown(async {
        // Without a signal handler the default still stops the process.
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    Ok(())
}
