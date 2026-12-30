//! One Switchboard attached to another, over HTTP: the listeners against the read-only
//! surface.

use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Json, Response};
use futures_util::{StreamExt, stream};
use serde_json::{Map, Value, json};
use switchboard_conformance::{fresh_log, fresh_store, serve};
use switchboard_mcp_events::{Config, Listeners};
use switchboard_server::sql;
use switchboard_store::Outcome;
use tokio::net::TcpListener;
use tokio::sync::watch;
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
    assert_eq!(rows[0]["_occurred_at"], "2026-01-02 03:04:05+00");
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

#[tokio::test]
async fn an_attach_is_undone_with_its_call() {
    let upstream = log("swb_undone_upstream").await;
    run(&upstream, "CREATE EVENT a.b VERSION 1 (n INT)").await;
    let (url, _server) = serve(upstream, 0, Vec::new()).await;
    let log = log("swb_undone_log").await;
    let attach = format!("ATTACH MCP SERVER up URL '{url}'");
    for (then, problem) in [
        ("SELECT m FROM up.a.b", "statement 2 failed"),
        ("ALTER MCP SERVER up REFRESH", "send this one by itself"),
    ] {
        let failed = sql::run(&log, "test", None, &format!("{attach}; {then}")).await;
        let said = failed.expect_err("fails").to_string();
        assert!(said.contains(problem), "{said}");
        assert!(run(&log, "SELECT _event FROM log").await.is_empty());
        assert!(
            run(&log, "SELECT event FROM system.mcp_servers")
                .await
                .is_empty()
        );
    }
    let events = run(&log, &format!("{attach}; SHOW MCP SERVERS")).await;
    assert_eq!(events[0]["event"], "up.a.b");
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
    listen(router.layer(from_fn_with_state(wanted, guard))).await
}

/// Answers `subscriptions/listen`, which Switchboard doesn't, and says that the event types
/// changed each time `changed` does.
async fn announce(
    State(changed): State<watch::Receiver<()>>,
    request: Request,
    next: Next,
) -> Response {
    let method = request.headers().get("mcp-method");
    if method.is_none_or(|method| method != "subscriptions/listen") {
        return next.run(request).await;
    }
    let message = |method: &str, params: Value| {
        let message = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        Ok::<_, Infallible>(format!("data: {message}\n\n"))
    };
    let agreed = json!({ "notifications": { "eventsListChanged": true } });
    let agreed = message("notifications/subscriptions/acknowledged", agreed);
    let changes = stream::unfold(changed, move |mut changed| async move {
        changed.changed().await.ok()?;
        let said = message("notifications/events/list_changed", json!({}));
        Some((said, changed))
    });
    let messages = stream::iter([agreed]).chain(changes);
    (
        [(CONTENT_TYPE, "text/event-stream")],
        Body::from_stream(messages),
    )
        .into_response()
}

/// Serves `router` on any port. Returns the URL to attach it by.
async fn listen(router: Router) -> String {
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

const ALTERED: &str = "SELECT _appended_by FROM system.mcp_server.altered ORDER BY _position";

#[tokio::test]
async fn event_types_are_read_again_when_the_server_says() {
    let upstream = log("swb_announce_upstream").await;
    run(&upstream, "CREATE EVENT a.b VERSION 1 (n INT)").await;
    let (say, changed) = watch::channel(());
    let router = switchboard_server::router(
        upstream.clone(),
        Vec::new(),
        Vec::new(),
        CancellationToken::new(),
    );
    let url = listen(router.layer(from_fn_with_state(changed, announce))).await;
    let log = log("swb_announce_log").await;
    run(
        &log,
        &format!("ATTACH MCP SERVER up URL '{url}' AUTO REFRESH ON"),
    )
    .await;
    let _listening = tokio::spawn(log.clone().run());
    let up = "SELECT status FROM system.mcp_servers WHERE event = 'up.a.b'";
    eventually(&log, up, &[json!("listening")]).await;
    let until = Instant::now() + Duration::from_secs(20);
    while say.receiver_count() < 2 {
        assert!(Instant::now() < until, "nobody asked for changes");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    run(&upstream, "CREATE EVENT a.c VERSION 1 (n INT)").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let new = "SELECT event FROM system.mcp_servers WHERE event = 'up.a.c'";
    eventually(&log, new, &[]).await;
    say.send_replace(());
    eventually(&log, new, &[json!("up.a.c")]).await;
    eventually(&log, ALTERED, &[json!("mcp:up")]).await;
}

#[tokio::test]
async fn event_types_are_read_again_on_an_interval() {
    let upstream = log("swb_reread_upstream").await;
    run(&upstream, "CREATE EVENT a.b VERSION 1 (n INT)").await;
    let (url, _server) = serve(upstream.clone(), 0, Vec::new()).await;
    let store = fresh_store("swb_reread_log").await.expect("a fresh log");
    let config = Config {
        refresh_every: Duration::from_millis(100),
        ..Config::default()
    };
    let log = Arc::new(Listeners::new(Arc::new(store), config));
    let attach = format!("ATTACH MCP SERVER up URL '{url}' LISTEN a.b");
    run(&log, &attach).await;
    let _listening = tokio::spawn(log.clone().run());

    // It's off until someone turns it on.
    let wider = "ALTER EVENT a.b ADD VERSION 2 (n INT, note TEXT)";
    run(&upstream, wider).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    eventually(&log, ALTERED, &[]).await;
    run(&log, "ALTER MCP SERVER up AUTO REFRESH ON").await;
    let refreshed = [json!("test"), json!("mcp:up")];
    eventually(&log, ALTERED, &refreshed).await;

    // Reading the same types again adds nothing.
    tokio::time::sleep(Duration::from_millis(500)).await;
    eventually(&log, ALTERED, &refreshed).await;
    let definition = "SELECT definition FROM system.mcp_server.altered \
                      ORDER BY _position DESC LIMIT 1";
    let recorded = json!(format!("{attach} AUTO REFRESH ON"));
    eventually(&log, definition, &[recorded]).await;

    // A refresh that can't be made says why, and the listener goes on.
    run(
        &log,
        "CREATE TARGET TYPE t VERSION 1; CREATE TARGET t TYPE t;
         CREATE SUBSCRIPTION s AS SELECT note FROM up.a.b DELIVER TO t",
    )
    .await;
    let narrower = "ALTER EVENT a.b ADD VERSION 3 (n INT) UPCAST FROM 2 AS SELECT n";
    run(&upstream, narrower).await;
    let give_up = Instant::now() + Duration::from_secs(20);
    let error = loop {
        let row = run(&log, "SELECT * FROM system.mcp_servers")
            .await
            .remove(0);
        if let Some(error) = row["refresh_error"].as_str() {
            break error.to_owned();
        }
        assert!(Instant::now() < give_up, "{row:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(error.contains("note"), "{error}");
    run(&log, "ALTER MCP SERVER up AUTO REFRESH OFF").await;
    let error = "SELECT refresh_error FROM system.mcp_servers";
    eventually(&log, error, &[Value::Null]).await;
}
