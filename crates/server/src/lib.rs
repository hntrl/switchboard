//! The Switchboard service: the `run_statement` MCP tool, the read-only MCP Events surface, the
//! worker protocol (JSON-RPC over HTTP), live reads and the map.

mod live;
mod map;
mod mcp;
pub mod sql;
mod worker;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use switchboard_mcp_events::Listeners;
use switchboard_store::Store;
use tokio_util::sync::CancellationToken;

pub use live::origin;

/// Names the caller, recorded as `_appended_by` and `leased_by`. It's taken on trust.
const CALLER_HEADER: &str = "switchboard-caller";

/// A lease's token. The statements that come with it are its run's.
const TOKEN_HEADER: &str = "switchboard-token";

/// The caller when the header doesn't say. Requests stand alone, so the client's own name,
/// sent once on connect, isn't known here.
const ANONYMOUS: &str = "anonymous";

/// How often leases that ran out are ended.
const EXPIRE_EVERY: Duration = Duration::from_secs(1);

/// How often subscriptions' schedules are looked at.
const TICK_EVERY: Duration = Duration::from_secs(1);

/// How often projections look for events that another process appended.
const PROJECT_EVERY: Duration = Duration::from_secs(1);

/// The service's routes. `/mcp` serves the `run_statement` tool and the read-only MCP Events
/// surface, `/worker` the worker protocol, `/live` live reads, and `/map` a page that draws what's
/// defined. They answer only requests whose `Host` is loopback or in `allowed_hosts`. `/live` also
/// answers web pages, from `allowed_origins`. `/webhooks/mcp` takes signed deliveries from attached
/// MCP servers. `stopping` ends the open streams and waiting workers' calls.
pub fn router(
    listeners: Arc<Listeners>,
    allowed_hosts: Vec<String>,
    allowed_origins: Vec<String>,
    stopping: CancellationToken,
) -> Router {
    let hosts = Arc::new(allowed_hosts.clone());
    let known_host = middleware::from_fn(move |request: Request, next: Next| {
        let hosts = hosts.clone();
        async move { check_host(&hosts, request, next).await }
    });
    let worker = worker::routes(listeners.clone(), stopping.clone());
    let live = live::routes(listeners.clone(), allowed_origins, stopping.clone());
    Router::new()
        .merge(
            worker
                .merge(live)
                .merge(map::routes(listeners.clone()))
                .layer(known_host),
        )
        .route_service(
            "/mcp",
            mcp::service(listeners.clone(), allowed_hosts, stopping),
        )
        .merge(listeners.webhooks())
}

/// Ends leases that run out, for as long as the service runs.
pub async fn expire_leases(store: Arc<Store>) {
    loop {
        if let Err(error) = store.expire().await {
            eprintln!("couldn't end expired leases: {error}");
        }
        tokio::time::sleep(EXPIRE_EVERY).await;
    }
}

/// Appends the ticks of subscriptions' schedules, for as long as the service runs.
pub async fn tick(store: Arc<Store>) {
    loop {
        if let Err(error) = store.tick(Timestamp::now()).await {
            eprintln!("couldn't append ticks: {error}");
        }
        tokio::time::sleep(TICK_EVERY).await;
    }
}

/// Keeps every projection up with the log, for as long as the service runs.
pub async fn project(store: Arc<Store>) {
    let mut appended = store.appended();
    loop {
        match store.project().await {
            Ok(true) => continue,
            Ok(false) => {}
            Err(error) => eprintln!("couldn't move the projections on: {error}"),
        }
        // Another process may append, and an error may pass.
        let _ = tokio::time::timeout(PROJECT_EVERY, appended.changed()).await;
    }
}

/// Keeps a web page from calling the service through a name that resolves to it.
async fn check_host(allowed: &[String], request: Request, next: Next) -> Response {
    let host = request.headers().get(header::HOST);
    let host = host.and_then(|host| host.to_str().ok()?.parse::<Uri>().ok());
    let name = host.as_ref().and_then(Uri::host).unwrap_or_default();
    let is_loopback = ["localhost", "127.0.0.1", "[::1]"].contains(&name);
    if is_loopback || allowed.iter().any(|allowed| allowed == name) {
        return next.run(request).await;
    }
    (StatusCode::FORBIDDEN, "this `Host` isn't allowed").into_response()
}

fn caller(headers: &HeaderMap) -> &str {
    let name = headers.get(CALLER_HEADER);
    let name = name.and_then(|value| value.to_str().ok());
    name.filter(|name| !name.is_empty()).unwrap_or(ANONYMOUS)
}

fn token(headers: &HeaderMap) -> Option<&str> {
    let token = headers.get(TOKEN_HEADER)?;
    // One that isn't text is no lease's either.
    Some(token.to_str().unwrap_or_default())
}
