//! The Switchboard service: the `switchboard_run_statement` MCP tool and the worker protocol (JSON-RPC over HTTP).

mod mcp;
pub mod sql;

use std::sync::Arc;

use axum::Router;
use switchboard_store::Store;

/// The service's routes. `/mcp` serves the `switchboard_run_statement` tool, and answers only requests whose
/// `Host` is loopback or in `allowed_hosts`.
pub fn router(store: Arc<Store>, allowed_hosts: Vec<String>) -> Router {
    Router::new().route_service("/mcp", mcp::service(store, allowed_hosts))
}
