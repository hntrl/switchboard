//! The Switchboard server.

use std::collections::HashMap;
use std::future::{Future, IntoFuture, pending};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;
use std::{env, io};

use anyhow::{Context, Result, anyhow};
use clap::Parser;
use switchboard_mcp_events::{Config, Listeners};
use switchboard_postgres::Postgres;
use switchboard_store::Store;
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;

/// How long calls that are under way get to finish once the server is asked to stop. `docker stop`
/// kills it after 10 seconds.
const DRAIN: Duration = Duration::from_secs(5);

/// Serves Switchboard: MCP at `/mcp`, workers at `/worker`, and a map of what's defined at `/map`. It runs
/// its own Postgres.
#[derive(Parser)]
#[command(name = "switchboard-server", version)]
struct Args {
    /// The folder that holds the log. It's `switchboard` in your user's data folder by default.
    #[arg(long, env = "SWITCHBOARD_DATA_DIR")]
    data_dir: Option<PathBuf>,

    /// A Postgres 17 database to use instead of a data directory.
    #[arg(
        long,
        env = "SWITCHBOARD_DATABASE_URL",
        hide_env_values = true,
        conflicts_with = "data_dir"
    )]
    database_url: Option<String>,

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
    let mut stop = pin!(stop_signal()?);
    if let Some(url) = &args.database_url {
        return serve(&args, url, None, stop).await;
    }
    let data = args.data_dir.clone().map_or_else(default_data_dir, Ok)?;
    println!("the log is in {}", data.display());
    let mut postgres = tokio::select! {
        started = Postgres::start(&data) => started?,
        () = &mut stop => return Ok(()),
    };
    let url = postgres.url().to_owned();
    let served = serve(&args, &url, Some(&mut postgres), stop).await;
    let stopped = postgres.stop().await;
    served.and(stopped)
}

/// Serves the log in the database at `url` until `stop`, or until `postgres` stops by itself.
async fn serve(
    args: &Args,
    url: &str,
    postgres: Option<&mut Postgres>,
    mut stop: impl Future<Output = ()> + Unpin,
) -> Result<()> {
    let tokens = args.mcp_tokens.as_deref();
    let config = Config {
        tokens: tokens.map_or(Ok(HashMap::new()), read_tokens)?,
        public_url: args.public_url.clone(),
    };
    let store = tokio::select! {
        store = Store::open(url) => store.context("couldn't open the log")?,
        () = &mut stop => return Ok(()),
    };
    let listener = tokio::net::TcpListener::bind(args.listen)
        .await
        .with_context(|| format!("couldn't listen on {}", args.listen))?;
    let address = listener.local_addr()?;
    println!("the map is at http://{address}/map");
    println!("listening on http://{address}/mcp");
    let store = Arc::new(store);
    tokio::spawn(switchboard_server::expire_leases(store.clone()));
    tokio::spawn(switchboard_server::tick(store.clone()));
    tokio::spawn(switchboard_server::project(store.clone()));
    let listeners = Arc::new(Listeners::new(store, config));
    tokio::spawn(listeners.clone().run());
    let stopping = CancellationToken::new();
    let router = switchboard_server::router(
        listeners,
        args.allowed_hosts.clone(),
        args.allowed_origins.clone(),
        stopping.clone(),
    );
    let serving =
        axum::serve(listener, router).with_graceful_shutdown(stopping.clone().cancelled_owned());
    let mut serving = pin!(serving.into_future());
    let gone = async {
        match postgres {
            Some(postgres) => postgres.exited().await,
            None => pending().await,
        }
    };
    tokio::select! {
        served = &mut serving => return Ok(served?),
        error = gone => return Err(error.context(
            "the log's Postgres is gone; start Switchboard again to recover the log",
        )),
        () = stop => {}
    }
    stopping.cancel();
    // A client that never finishes can't keep the server up.
    let _ = tokio::time::timeout(DRAIN, serving).await;
    Ok(())
}

/// Resolves on Ctrl-C, or when the system asks the process to stop.
fn stop_signal() -> io::Result<impl Future<Output = ()>> {
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
    })
}

/// `switchboard`, where the system keeps a user's data.
fn default_data_dir() -> Result<PathBuf> {
    let home = || env::home_dir().context("there's no home folder: set --data-dir");
    let data = match env::var_os("XDG_DATA_HOME").map(PathBuf::from) {
        _ if cfg!(target_os = "macos") => home()?.join("Library/Application Support"),
        Some(data) if data.is_absolute() => data,
        _ => home()?.join(".local/share"),
    };
    Ok(data.join("switchboard"))
}

fn read_tokens(path: &Path) -> Result<HashMap<String, String>> {
    let text = std::fs::read_to_string(path);
    let text = text.with_context(|| format!("couldn't read {}", path.display()))?;
    // The error could quote a token.
    serde_json::from_str(&text)
        .map_err(|_| anyhow!("{} isn't a JSON object of tokens by URL", path.display()))
}
