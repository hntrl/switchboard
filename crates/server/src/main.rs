//! The Switchboard server.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use clap::Parser;
use switchboard_mcp_events::{Config, Listeners};
use switchboard_store::Store;
use tokio_util::sync::CancellationToken;

/// Serves Switchboard: MCP at `/mcp`, and workers at `/worker`.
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

    /// A web page's origin, such as `http://localhost:5173`. Its pages can read everything in
    /// the log, and nothing else. Repeatable, or separated by commas.
    #[arg(
        long = "allow-origin",
        env = "SWITCHBOARD_ALLOW_ORIGIN",
        value_delimiter = ',',
        value_parser = switchboard_server::origin
    )]
    allowed_origins: Vec<String>,

    /// A JSON file of bearer tokens for attached MCP servers, by URL.
    #[arg(long, env = "SWITCHBOARD_MCP_TOKENS")]
    mcp_tokens: Option<PathBuf>,

    /// The `https` URL where MCP servers can reach this one, for those that deliver by
    /// webhook. Only `/webhooks/mcp` has to be public.
    #[arg(long, env = "SWITCHBOARD_PUBLIC_URL")]
    public_url: Option<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let tokens = args
        .mcp_tokens
        .as_deref()
        .map_or(Ok(HashMap::new()), tokens)?;
    let store = Store::open(&args.database_url)
        .await
        .context("couldn't open the log")?;
    let listener = tokio::net::TcpListener::bind(args.listen)
        .await
        .with_context(|| format!("couldn't listen on {}", args.listen))?;
    println!("listening on http://{}/mcp", listener.local_addr()?);
    let config = Config {
        tokens,
        public_url: args.public_url,
    };
    let store = Arc::new(store);
    tokio::spawn(switchboard_server::expire_leases(store.clone()));
    tokio::spawn(switchboard_server::project(store.clone()));
    let listeners = Arc::new(Listeners::new(store, config));
    tokio::spawn(listeners.clone().run());
    let stopping = CancellationToken::new();
    let router = switchboard_server::router(
        listeners,
        args.allowed_hosts,
        args.allowed_origins,
        stopping.clone(),
    );
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            // Without a signal handler the default still stops the process.
            let _ = tokio::signal::ctrl_c().await;
            stopping.cancel();
        })
        .await?;
    Ok(())
}

fn tokens(path: &Path) -> Result<HashMap<String, String>> {
    let text = std::fs::read_to_string(path);
    let text = text.with_context(|| format!("couldn't read {}", path.display()))?;
    // The error could quote a token.
    serde_json::from_str(&text)
        .map_err(|_| anyhow!("{} isn't a JSON object of tokens by URL", path.display()))
}
