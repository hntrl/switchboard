//! One Switchboard attached to another, over HTTP: the listeners against the read-only
//! surface.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::http::header::AUTHORIZATION;
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Json, Response};
use serde_json::{Map, Value, json};
use switchboard_conformance::{fresh_log, fresh_store, serve};
use switchboard_mcp_events::{Config, Listeners};
use switchboard_server::sql;
use switchboard_store::Outcome;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

async fn log(database: &str) -> Arc<Listeners> {
    fresh_log(database).await.expect("a fresh log")
}

async fn run(log: &Listeners, text: &str) -> Vec<Map<String, Value>> {
    let outcomes = sql::run(log, "test", None, text).await;
    let outcomes = outcomes.unwrap_or_else(|failure| panic!("{text}: {failure}"));
    match outcomes.into_iter().last() {
        Some(Outcome::Rows { rows, .. }) => rows,
        _ => Vec::new(),
    }
}

/// Waits for `select` to return `expected`, one value a row.
async fn eventually(log: &Listeners, select: &str, expected: &[Value]) {
    let give_up = Instant::now() + Duration::from_secs(20);
    loop {
        let rows = run(log, select).await;
        let values: Vec<&Value> = rows.iter().flat_map(Map::values).collect();
        if values.iter().copied().eq(expected) {
            return;
        }
        assert!(Instant::now() < give_up, "{select}: {values:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

const STATUS: &str = "SELECT status FROM system.mcp_servers";

#[tokio::test]
async fn a_restart_loses_and_repeats_nothing() {
    let upstream = log("swb_attach_upstream").await;
    run(
        &upstream,
        "CREATE EVENT pr.opened VERSION 1 (n INT NOT NULL, repo TEXT)
           DESCRIPTION 'A pull request opened.';
         INSERT INTO pr.opened (n, repo) VALUES (0, 'a');",
    )
    .await;
    let (url, server) = serve(upstream.clone(), 0, Vec::new()).await;
    let log = log("swb_attach_log").await;
    run(
        &log,
        &format!("ATTACH MCP SERVER up URL '{url}' LISTEN pr.opened (repo = 'a')"),
    )
    .await;

    // Attaching starts from now, and only what the arguments ask for arrives.
    let listening = tokio::spawn(log.clone().run());
    eventually(&log, STATUS, &[json!("listening")]).await;
    let add = "INSERT INTO pr.opened (n, repo, _occurred_at) \
               VALUES (1, 'a', '2026-01-02T03:04:05Z'), (2, 'b', NULL), (3, 'a', NULL)";
    run(&upstream, add).await;
    let numbers = "SELECT n FROM up.pr.opened ORDER BY _position";
    eventually(&log, numbers, &[json!(1), json!(3)]).await;
    let rows = run(
        &log,
        "SELECT _occurred_at, _appended_by FROM up.pr.opened LIMIT 1",
    )
    .await;
    assert_eq!(rows[0]["_occurred_at"], "2026-01-02T03:04:05.000000Z");
    assert_eq!(rows[0]["_appended_by"], "mcp:up pr.opened (repo = 'a')");

    // The listeners stop, and then the server does.
    listening.abort();
    run(
        &upstream,
        "INSERT INTO pr.opened (n, repo) VALUES (4, 'a'), (5, 'a')",
    )
    .await;
    let _listening = tokio::spawn(log.clone().run());
    let all: Vec<Value> = [1, 3, 4, 5].map(Value::from).into();
    eventually(&log, numbers, &all).await;
    drop(server);
    eventually(&log, STATUS, &[json!("retrying")]).await;
    run(&upstream, "INSERT INTO pr.opened (n, repo) VALUES (6, 'a')").await;
    let port = url
        .split([':', '/'])
        .nth(4)
        .and_then(|port| port.parse().ok());
    let _server = serve(upstream.clone(), port.expect("a port"), Vec::new()).await;
    let all: Vec<Value> = [1, 3, 4, 5, 6].map(Value::from).into();
    eventually(&log, numbers, &all).await;
}

#[tokio::test]
async fn a_refresh_adds_versions_and_keeps_its_place() {
    let upstream = log("swb_refresh_upstream").await;
    run(&upstream, "CREATE EVENT a.b VERSION 1 (n INT)").await;
    let (url, _server) = serve(upstream.clone(), 0, Vec::new()).await;
    let log = log("swb_refresh_log").await;
    run(
        &log,
        &format!("ATTACH MCP SERVER up URL '{url}' LISTEN a.b"),
    )
    .await;
    let _listening = tokio::spawn(log.clone().run());
    eventually(&log, STATUS, &[json!("listening")]).await;
    run(&upstream, "INSERT INTO a.b (n) VALUES (1)").await;
    eventually(&log, "SELECT n FROM up.a.b", &[json!(1)]).await;

    run(
        &upstream,
        "ALTER EVENT a.b ADD VERSION 2 (n INT, note TEXT);
         INSERT INTO a.b (n, note) VALUES (2, 'x')",
    )
    .await;
    run(&log, "ALTER MCP SERVER up REFRESH").await;
    run(&upstream, "INSERT INTO a.b (n, note) VALUES (3, 'y')").await;
    let numbers = "SELECT n FROM up.a.b ORDER BY _position";
    eventually(&log, numbers, &[json!(1), json!(2), json!(3)]).await;
    let notes = run(&log, "SELECT note FROM up.a.b WHERE n = 3").await;
    assert_eq!(notes[0]["note"], "y");

    run(&log, "DETACH MCP SERVER up").await;
    eventually(&log, STATUS, &[]).await;
    run(&upstream, "INSERT INTO a.b (n) VALUES (4)").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(run(&log, numbers).await.len(), 3);
}

/// The `Authorization` header that a [`guarded`] server wants.
type Wanted = Arc<Mutex<&'static str>>;

/// Refuses a request without the right token, and quotes the one it got.
async fn guard(State(wanted): State<Wanted>, request: Request, next: Next) -> Response {
    let sent = request.headers().get(AUTHORIZATION);
    let sent = sent
        .and_then(|sent| sent.to_str().ok())
        .unwrap_or("nothing");
    if sent == *wanted.lock().expect("unpoisoned") {
        return next.run(request).await;
    }
    let error = json!({ "code": -32024, "message": format!("{sent} won't do") });
    Json(json!({ "jsonrpc": "2.0", "id": 1, "error": error })).into_response()
}

/// Serves `log` to whoever has the token. Returns the URL to attach it by.
async fn guarded(log: Arc<Listeners>, wanted: Wanted) -> String {
    let router = switchboard_server::router(log, Vec::new(), Vec::new(), CancellationToken::new());
    let router = router.layer(from_fn_with_state(wanted, guard));
    let socket = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let address = socket.local_addr().expect("an address");
    tokio::spawn(axum::serve(socket, router).into_future());
    format!("http://{address}/mcp")
}

#[tokio::test]
async fn a_token_is_sent_and_never_shown() {
    let upstream = log("swb_token_upstream").await;
    run(&upstream, "CREATE EVENT a.b VERSION 1 (n INT)").await;
    let wanted = Wanted::new(Mutex::new("Bearer hunter2-first"));
    let url = guarded(upstream.clone(), wanted.clone()).await;
    let store = Arc::new(fresh_store("swb_token_log").await.expect("a fresh log"));
    let log = Arc::new(Listeners::new(store.clone(), Config::default()));

    let mut said = Vec::new();
    for attach in [
        format!("ATTACH MCP SERVER up URL '{url}' TOKEN 'hunter2-wrong'"),
        format!("ATTACH MCP SERVER up URL '{url}' TOKEN 'hunter2-first' LISTEN a.b"),
        format!("ATTACH MCP SERVER up URL '{url}' TOKEN hunter2-first"),
        format!("ATTACH MCP SERVER up URL '{url}' TOKEN 'hunter2-' first"),
        format!("ATTACH MCP SERVER up URL '{url}' TOKEN 'hunter2 first'"),
    ] {
        let refused = sql::run(&log, "test", None, &attach).await;
        said.push(refused.expect_err("refused").to_string());
    }
    assert_eq!(
        said[0],
        "1:19: the MCP server said: Bearer <hidden> won't do"
    );

    run(
        &log,
        &format!("ATTACH MCP SERVER up URL '{url}' TOKEN 'hunter2-first'"),
    )
    .await;
    let listening = tokio::spawn(log.clone().run());
    let up = "SELECT status FROM system.mcp_servers WHERE event = 'up.a.b'";
    eventually(&log, up, &[json!("listening")]).await;

    // The next time it's opened, the log still has the token, until the server wants another.
    listening.abort();
    let log = Arc::new(Listeners::new(store.clone(), Config::default()));
    let listening = tokio::spawn(log.clone().run());
    run(&log, "ALTER MCP SERVER up REFRESH").await;
    eventually(&log, up, &[json!("listening")]).await;
    listening.abort();
    *wanted.lock().expect("unpoisoned") = "Bearer hunter2-second";
    let _listening = tokio::spawn(log.clone().run());
    eventually(&log, up, &[json!("stopped")]).await;
    let views = [
        "log",
        "system.events",
        "system.mcp_servers",
        "system.mcp_server.*",
    ];
    for view in views {
        said.push(format!(
            "{:?}",
            run(&log, &format!("SELECT * FROM {view}")).await
        ));
    }
    assert!(said.iter().any(|said| said.contains("Bearer <hidden>")));

    run(&log, "ALTER MCP SERVER up TOKEN 'hunter2-second'").await;
    eventually(&log, up, &[json!("listening")]).await;
    run(&upstream, "INSERT INTO a.b (n) VALUES (1)").await;
    eventually(&log, "SELECT n FROM up.a.b", &[json!(1)]).await;
    for view in views {
        said.push(format!(
            "{:?}",
            run(&log, &format!("SELECT * FROM {view}")).await
        ));
    }
    said.push(format!("{:?}", run(&log, "SHOW MCP SERVERS").await));
    for said in said {
        assert!(!said.contains("hunter2"), "{said}");
    }

    let set = "SELECT has_token FROM system.mcp_server.altered ORDER BY _position";
    eventually(&log, set, &[json!(true), json!(true)]).await;
    let server = log.store().listeners().await.expect("listeners").remove(0);
    let token = async || log.store().token(&server.server).await.expect("read");
    assert!(token().await.is_some());
    run(&log, "DETACH MCP SERVER up").await;
    assert!(token().await.is_none());
}
