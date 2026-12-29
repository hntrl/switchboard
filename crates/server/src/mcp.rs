//! The `switchboard_run_statement` tool over MCP's streamable HTTP transport.

use std::sync::Arc;

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{RoleServer, ServerHandler, schemars, tool, tool_handler, tool_router};
use serde_json::{Value, json};
use switchboard_store::Store;

use crate::sql;

/// Names the caller, recorded as `_appended_by`. It's taken on trust.
const CALLER_HEADER: &str = "switchboard-caller";

/// The caller when the header doesn't say. Requests stand alone, so the client's own name,
/// sent once on connect, isn't known here.
const ANONYMOUS: &str = "anonymous";

/// How to write the dialect, sent to every client that connects.
const SKILL: &str = include_str!("../../../skills/switchboard/SKILL.md");

/// Every request stands alone, so a restart drops no sessions.
pub fn service(
    store: Arc<Store>,
    allowed_hosts: Vec<String>,
) -> StreamableHttpService<Tools, LocalSessionManager> {
    let mut config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true);
    config.allowed_hosts.extend(allowed_hosts);
    let tools = Tools { store };
    StreamableHttpService::new(move || Ok(tools.clone()), Arc::default(), config)
}

#[derive(Clone)]
pub struct Tools {
    store: Arc<Store>,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
struct RunStatement {
    /// One or more statements, separated by `;`.
    sql: String,
}

#[tool_router]
impl Tools {
    /// Run Switchboard SQL against the event log: CREATE / ALTER / DROP EVENT, INSERT and
    /// SELECT. It's a small dialect, not Postgres; the server's instructions describe it.
    /// Statements run in order, each on its own, and stop at the first error. Returns one
    /// result per statement.
    #[tool]
    async fn switchboard_run_statement(
        &self,
        Parameters(request): Parameters<RunStatement>,
        context: RequestContext<RoleServer>,
    ) -> CallToolResult {
        match sql::run(&self.store, &caller(&context), &request.sql).await {
            Ok(outcomes) => {
                let results: Vec<Value> = outcomes.iter().map(sql::to_json).collect();
                CallToolResult::structured(json!({ "results": results }))
            }
            Err(failure) => CallToolResult::error(vec![ContentBlock::text(failure.to_string())]),
        }
    }
}

#[tool_handler]
impl ServerHandler for Tools {
    fn get_info(&self) -> ServerConfig {
        let skill = SKILL.splitn(3, "---\n").last().unwrap_or(SKILL).trim();
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "switchboard",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(skill)
    }
}

fn caller(context: &RequestContext<RoleServer>) -> String {
    context
        .extensions
        .get::<axum::http::request::Parts>()
        .and_then(|parts| parts.headers.get(CALLER_HEADER))
        .and_then(|value| value.to_str().ok())
        .filter(|name| !name.is_empty())
        .unwrap_or(ANONYMOUS)
        .to_owned()
}
