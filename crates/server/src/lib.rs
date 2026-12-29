//! The Switchboard service: the `switchboard_run_statement` MCP tool, the read-only MCP Events
//! surface and the worker protocol (JSON-RPC over HTTP).

mod mcp;
pub mod sql;

use std::sync::Arc;

use axum::Router;
use switchboard_mcp_events::Listeners;
use tokio_util::sync::CancellationToken;

/// The service's routes. `/mcp` serves the `switchboard_run_statement` tool and the read-only
/// MCP Events surface, and answers only requests whose `Host` is loopback or in
/// `allowed_hosts`. `/webhooks/mcp` takes signed deliveries from attached MCP servers.
/// `stopping` ends the open event streams.
pub fn router(
    listeners: Arc<Listeners>,
    allowed_hosts: Vec<String>,
    stopping: CancellationToken,
) -> Router {
    Router::new()
        .route_service(
            "/mcp",
            mcp::service(listeners.clone(), allowed_hosts, stopping),
        )
        .merge(listeners.webhooks())
}
