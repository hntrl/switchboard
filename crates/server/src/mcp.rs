//! The `switchboard_run_statement` tool and the read-only MCP Events surface, over MCP's
//! streamable HTTP transport.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::http::request::Parts;
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolResult, ContentBlock, CustomNotification, CustomRequest, CustomResult, ErrorCode,
    Implementation, JsonObject, ServerCapabilities, ServerConfig, ServerNotification,
};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData, RoleServer, ServerHandler, schemars, tool, tool_handler, tool_router};
use serde_json::{Value, json};
use switchboard_mcp_events::{Listeners, rpc, surface};
use tokio_util::sync::CancellationToken;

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
    listeners: Arc<Listeners>,
    allowed_hosts: Vec<String>,
    stopping: CancellationToken,
) -> StreamableHttpService<Tools, LocalSessionManager> {
    let mut config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        // Event streams send heartbeats of their own, and nothing else streams.
        .with_sse_keep_alive(None)
        .with_json_response(true);
    config.allowed_hosts.extend(allowed_hosts);
    let tools = Tools {
        listeners,
        stopping,
    };
    StreamableHttpService::new(move || Ok(tools.clone()), Arc::default(), config)
}

#[derive(Clone)]
pub struct Tools {
    listeners: Arc<Listeners>,
    stopping: CancellationToken,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
struct RunStatement {
    /// One or more statements, separated by `;`.
    sql: String,
}

#[tool_router]
impl Tools {
    /// Run Switchboard SQL against the event log: CREATE / ALTER / DROP EVENT, INSERT,
    /// SELECT, and ATTACH / ALTER / DETACH MCP SERVER. It's a small dialect, not Postgres; the server's instructions describe it.
    /// Statements run in order, each on its own, and stop at the first error. Returns one
    /// result per statement.
    #[tool]
    async fn switchboard_run_statement(
        &self,
        Parameters(request): Parameters<RunStatement>,
        context: RequestContext<RoleServer>,
    ) -> CallToolResult {
        match sql::run(&self.listeners, &caller(&context), &request.sql).await {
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
        let events = BTreeMap::from([(rpc::EXTENSION.to_owned(), JsonObject::default())]);
        let capabilities = ServerCapabilities::builder()
            .enable_tools()
            .enable_extensions_with(events)
            .build();
        ServerConfig::new(capabilities)
            .with_server_info(Implementation::new(
                "switchboard",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(skill)
    }

    /// Serves `events/*`, which the transport knows nothing about.
    async fn on_custom_request(
        &self,
        request: CustomRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        let store = self.listeners.store();
        let params = request.params.unwrap_or_default();
        let result = match request.method.as_str() {
            "events/list" => surface::list(store).await,
            "events/poll" => {
                check_name(&context, &params)?;
                surface::poll(store, params).await
            }
            "events/stream" => {
                check_name(&context, &params)?;
                self.stream(params, &context).await
            }
            method => Err(rpc::Error {
                code: rpc::METHOD_NOT_FOUND,
                message: format!("there's no method `{method}`"),
                data: Value::Null,
            }),
        };
        result.map(CustomResult::new).map_err(refused)
    }
}

impl Tools {
    /// Sends events until the client leaves or the service stops.
    async fn stream(
        &self,
        params: Value,
        context: &RequestContext<RoleServer>,
    ) -> Result<Value, rpc::Error> {
        let store = self.listeners.store();
        let mut stream = surface::Stream::open(store, params).await?;
        let id = json!({ rpc::SUBSCRIPTION_ID: context.id });
        let done = json!({ "resultType": "complete", "_meta": id });
        loop {
            let messages = tokio::select! {
                messages = stream.next(store) => messages?,
                () = context.ct.cancelled() => return Ok(done),
                () = self.stopping.cancelled() => return Ok(done),
            };
            let Some(messages) = messages else {
                return Ok(done);
            };
            for (method, mut params) in messages {
                params["_meta"] = id.clone();
                let notification = CustomNotification::new(method, Some(params));
                let notification = ServerNotification::CustomNotification(notification);
                if context.peer.send_notification(notification).await.is_err() {
                    return Ok(done);
                }
            }
        }
    }
}

/// `Mcp-Name` has to repeat the event's name, as the transport checks for a tool's.
fn check_name(context: &RequestContext<RoleServer>, params: &Value) -> Result<(), ErrorData> {
    let name = context
        .extensions
        .get::<Parts>()
        .and_then(|parts| parts.headers.get("mcp-name"))
        .and_then(|value| value.to_str().ok());
    let encoded = |name: &str| {
        let text = name.strip_prefix("=?base64?")?.strip_suffix("?=")?;
        String::from_utf8(BASE64_STANDARD.decode(text).ok()?).ok()
    };
    let name = name.map(|name| encoded(name).unwrap_or_else(|| name.to_owned()));
    if name.is_some() && name.as_deref() == params["name"].as_str() {
        return Ok(());
    }
    Err(ErrorData::new(
        ErrorCode::HEADER_MISMATCH,
        "the `Mcp-Name` header has to match `name`",
        None,
    ))
}

fn refused(error: rpc::Error) -> ErrorData {
    let data = (!error.data.is_null()).then_some(error.data);
    ErrorData::new(ErrorCode(error.code), error.message, data)
}

fn caller(context: &RequestContext<RoleServer>) -> String {
    context
        .extensions
        .get::<Parts>()
        .and_then(|parts| parts.headers.get(CALLER_HEADER))
        .and_then(|value| value.to_str().ok())
        .filter(|name| !name.is_empty())
        .unwrap_or(ANONYMOUS)
        .to_owned()
}
