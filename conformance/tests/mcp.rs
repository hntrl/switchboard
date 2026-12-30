//! The `run_statement` tool as an MCP client sees it.

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use switchboard_conformance::fresh_log;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

async fn server(database: &str) -> Router {
    let log = fresh_log(database).await.expect("a fresh log");
    let hosts = vec!["switchboard.internal".to_owned()];
    switchboard_server::router(log, hosts, Vec::new(), CancellationToken::new())
}

fn request(host: &str, caller: Option<&str>, method: &str, params: Value) -> Request<Body> {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let mut request = Request::post("/mcp")
        .header(header::HOST, host)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18");
    if let Some(caller) = caller {
        request = request.header("switchboard-caller", caller);
    }
    request.body(Body::from(body.to_string())).expect("valid")
}

async fn call(server: &Router, caller: Option<&str>, method: &str, params: Value) -> Value {
    let request = request("localhost", caller, method, params);
    let response = server.clone().oneshot(request).await.expect("infallible");
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("a body");
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    serde_json::from_slice::<Value>(&body).expect("JSON")["result"].clone()
}

async fn sql(server: &Router, caller: Option<&str>, text: &str) -> Value {
    let params = json!({ "name": "run_statement", "arguments": { "sql": text } });
    call(server, caller, "tools/call", params).await
}

#[tokio::test]
async fn clients_learn_the_dialect_on_connect() {
    let server = server("swb_mcp_connect").await;
    let params = json!({
        "protocolVersion": "2025-06-18",
        "capabilities": {},
        "clientInfo": { "name": "codex", "version": "1" },
    });
    let connected = call(&server, None, "initialize", params).await;
    let instructions = connected["instructions"].as_str().expect("instructions");
    assert!(instructions.starts_with("# Writing Switchboard SQL"));

    let tools = call(&server, None, "tools/list", json!({})).await;
    assert_eq!(tools["tools"].as_array().map(Vec::len), Some(1));
    assert_eq!(tools["tools"][0]["name"], "run_statement");
    assert_eq!(tools["tools"][0]["inputSchema"]["required"], json!(["sql"]));
}

#[tokio::test]
async fn each_statement_has_a_result() {
    let server = server("swb_mcp_results").await;
    let result = sql(
        &server,
        Some("triage"),
        "CREATE EVENT a.noted VERSION 1 (n INT);
         INSERT INTO a.noted (_id, n) VALUES ('x', 1), ('x', 1);
         SELECT n, _appended_by FROM a.noted;",
    )
    .await;
    assert_eq!(
        result["structuredContent"],
        json!({ "results": [
            { "event": "a.noted", "version": 1, "_position": 1 },
            { "inserted": [
                { "_id": "x", "_position": 2, "duplicate": false },
                { "_id": "x", "_position": 2, "duplicate": true },
            ] },
            { "rows": [{ "n": 1, "_appended_by": "triage" }], "truncated": false },
        ] })
    );
}

#[tokio::test]
async fn errors_say_which_statement_failed() {
    let server = server("swb_mcp_errors").await;
    let result = sql(
        &server,
        None,
        "CREATE EVENT a.noted VERSION 1 (n INT); SELECT m FROM a.noted",
    )
    .await;
    assert_eq!(result["isError"], true);
    let text = result["content"][0]["text"].as_str().expect("text");
    assert!(
        text.ends_with("statement 2 failed, so nothing in this call took effect"),
        "{text}"
    );

    // So the type can be created again.
    let result = sql(&server, None, "CREATE EVENT a.noted VERSION 1 (n INT)").await;
    assert_eq!(result["isError"], false);

    // Nothing runs when any of the text doesn't parse.
    let result = sql(&server, None, "INSERT INTO a.noted (n) VALUES (1); SELEC 1").await;
    assert_eq!(result["isError"], true);
    let rows = sql(&server, None, "SELECT n FROM a.noted").await;
    assert_eq!(rows["structuredContent"]["results"][0]["rows"], json!([]));
}

#[tokio::test]
async fn unnamed_callers_are_anonymous() {
    let server = server("swb_mcp_anonymous").await;
    let result = sql(
        &server,
        None,
        "CREATE EVENT a.noted VERSION 1 (n INT); SELECT _appended_by FROM log",
    )
    .await;
    assert_eq!(
        result["structuredContent"]["results"][1]["rows"],
        json!([{ "_appended_by": "anonymous" }])
    );
}

/// A web page that points its own name at this address can't call the tool.
#[tokio::test]
async fn other_hosts_are_refused() {
    let server = server("swb_mcp_hosts").await;
    for (host, status) in [
        ("switchboard.internal", StatusCode::OK),
        ("evil.example", StatusCode::FORBIDDEN),
    ] {
        let request = request(host, None, "tools/list", json!({}));
        let response = server.clone().oneshot(request).await.expect("infallible");
        assert_eq!(response.status(), status, "{host}");
    }
}
