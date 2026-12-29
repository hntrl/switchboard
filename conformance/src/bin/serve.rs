//! Serves a fresh log until stdin closes, for the suites of sdks/ and workers/. Prints its URL.

use std::sync::Arc;

use anyhow::{Context, Result};
use switchboard_conformance::{DATABASE_URL, fresh_store, serve};
use switchboard_mcp_events::{Config, Listeners};

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let database = args.next().context("usage: serve <database> [origin…]")?;
    let url = std::env::var(DATABASE_URL).context("run `cargo xtask db` first")?;
    let store = Arc::new(fresh_store(&url, &database).await?);
    tokio::spawn(switchboard_server::expire_leases(store.clone()));
    tokio::spawn(switchboard_server::project(store.clone()));
    let log = Arc::new(Listeners::new(store, Config::default()));
    let (url, _serving) = serve(log, 0, args.collect()).await;
    println!("{}", url.trim_end_matches("/mcp"));
    // The suite holds the other end, so the server never outlives it.
    tokio::task::spawn_blocking(|| std::io::copy(&mut std::io::stdin(), &mut std::io::sink()))
        .await??;
    Ok(())
}
