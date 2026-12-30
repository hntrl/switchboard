//! What the map can read, and who else can't. crates/server/page has the page.

use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use serde_json::{Value, json};
use switchboard_conformance::fresh_log;
use switchboard_mcp_events::Listeners;
use switchboard_server::sql;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const ALLOWED: &str = "http://localhost:5173";

const SETUP: &str = "
    CREATE EVENT job.started VERSION 1 (id INT NOT NULL);
    CREATE EVENT job.ended VERSION 1 (id INT NOT NULL);
    CREATE TARGET TYPE graph VERSION 1 TARGET OPTIONS (url TEXT) SUBSCRIPTION OPTIONS (prompt TEXT);
    CREATE TARGET runner TYPE graph OPTIONS (url = 'http://a');
    CREATE SUBSCRIPTION jobs AS SELECT * FROM job.started PARTITION BY id DELIVER TO runner;
    CREATE PROJECTION open AS SELECT id, count(*) AS n FROM job.started, job.ended GROUP BY id;
    ALTER SUBSCRIPTION jobs AS SELECT * FROM job.* PARTITION BY id DELIVER TO runner;
    ALTER PROJECTION open AS SELECT s.id FROM job.started s JOIN job.ended e ON e.id = s.id;
    DROP SUBSCRIPTION jobs;
    DROP PROJECTION open";

struct Server {
    log: Arc<Listeners>,
    router: Router,
}

impl Server {
    async fn new(database: &str) -> Self {
        let log = fresh_log(database).await.expect("a fresh log");
        let origins = vec![ALLOWED.to_owned()];
        let hosts = vec!["switchboard.internal".to_owned()];
        let stopping = CancellationToken::new();
        let router = switchboard_server::router(log.clone(), hosts, origins, stopping);
        sql::run(&log, "test", None, SETUP).await.expect("sets up");
        Self { log, router }
    }

    /// Answers a GET with `headers`. `Host` is `localhost` unless they say.
    async fn get(&self, path: &str, headers: &[(&str, &str)]) -> Response {
        self.send(Method::GET, path, headers).await
    }

    async fn send(&self, method: Method, path: &str, headers: &[(&str, &str)]) -> Response {
        let mut request = Request::builder().method(method).uri(path);
        if !headers.iter().any(|(name, _)| *name == "host") {
            request = request.header(header::HOST, "localhost");
        }
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let request = request.body(Body::empty()).expect("valid");
        let response = self.router.clone().oneshot(request).await;
        response.expect("infallible")
    }

    async fn rows(&self, path: &str) -> Value {
        let response = self.get(path, &[]).await;
        let status = response.status();
        let body = text(response).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        serde_json::from_str::<Value>(&body).expect("JSON")["rows"].take()
    }
}

fn read(sql: &str) -> String {
    let encoded: String = sql.bytes().map(|byte| format!("%{byte:02X}")).collect();
    format!("/map/read?sql={encoded}")
}

async fn text(response: Response) -> String {
    let body = to_bytes(response.into_body(), usize::MAX).await;
    String::from_utf8(body.expect("a body").to_vec()).expect("text")
}

#[tokio::test]
async fn past_definitions_say_what_they_read() {
    let server = Server::new("swb_map_wiring").await;
    let rows = server.rows("/map/wiring?after=0").await;
    let rows = rows.as_array().expect("rows");
    let read: Vec<_> = rows
        .iter()
        .map(|row| json!([row["_position"], row["_event"], row["sources"]]))
        .collect();
    assert_eq!(
        json!(read),
        json!([
            [4, "system.target.created", null],
            [5, "system.subscription.created", ["job.started"]],
            [6, "system.projection.created", ["job.started", "job.ended"]],
            [7, "system.subscription.altered", ["job.*"]],
            [8, "system.projection.altered", ["job.started", "job.ended"]],
            [9, "system.subscription.dropped", null],
            [10, "system.projection.dropped", null],
        ])
    );
    let later = server.rows("/map/wiring?after=8").await;
    assert_eq!(later.as_array().map(Vec::len), Some(2));
}

#[tokio::test]
async fn the_page_reads_views_and_writes_nothing() {
    let server = Server::new("swb_map_reads").await;
    let targets = server.rows(&read("SELECT name FROM system.targets")).await;
    assert_eq!(targets, json!([{ "name": "runner" }]));
    for sql in [
        "INSERT INTO job.started (id) VALUES (1)",
        "SELECT * FROM log; INSERT INTO job.started (id) VALUES (1)",
        "DROP TARGET runner",
        "RESUME KEY jobs '1'",
        "",
    ] {
        let response = server.get(&read(sql), &[]).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{sql}");
    }
    let response = server.send(Method::POST, "/map/read", &[]).await;
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    let last = "SELECT max(_position) AS last FROM log";
    let last = sql::run(&server.log, "test", None, last).await;
    let last = sql::to_json(&last.expect("reads")[0]);
    assert_eq!(last["rows"], json!([{ "last": 10 }]));
}

#[tokio::test]
async fn no_other_page_can_read_through_it() {
    let server = Server::new("swb_map_origins").await;
    let reads = [read("SELECT * FROM log"), "/map/wiring?after=0".to_owned()];
    for path in &reads {
        for headers in [
            // What a page on another site sends, allowed to read `/live` or not.
            [("origin", "https://evil.example")],
            [("origin", ALLOWED)],
            [("origin", "null")],
            // An image or a script has no origin.
            [("sec-fetch-site", "cross-site")],
            [("sec-fetch-site", "same-site")],
            // A name of theirs that resolves to 127.0.0.1 is the same origin to a browser.
            [("host", "evil.example:7922")],
        ] {
            let response = server.get(path, &headers).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{headers:?}");
            let allowed = response.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN);
            assert_eq!(allowed, None);
        }
        for headers in [
            [("sec-fetch-site", "same-origin")],
            [("host", "127.0.0.1:7922")],
            [("host", "switchboard.internal:7922")],
        ] {
            let response = server.get(path, &headers).await;
            assert_eq!(response.status(), StatusCode::OK, "{headers:?}");
        }
    }
    let response = server.get("/map", &[("host", "evil.example")]).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_page_runs_only_its_own_files() {
    let server = Server::new("swb_map_files").await;
    // A link from another site opens it.
    let page = server
        .get("/map", &[("sec-fetch-site", "cross-site")])
        .await;
    assert_eq!(page.status(), StatusCode::OK);
    let policy = page.headers()[header::CONTENT_SECURITY_POLICY].to_str();
    let policy = policy.expect("text").to_owned();
    for rule in [
        "default-src 'none'",
        "script-src 'self'",
        "frame-ancestors 'none'",
    ] {
        assert!(policy.contains(rule), "{policy}");
    }
    let html = text(page).await;
    // Each module's imports, from the page's own on.
    let mut files = vec!["main.js".to_owned()];
    assert!(html.contains("map/main.js") && html.contains("map/map.css"));
    let mut at = 0;
    while let Some(file) = files.get(at).cloned() {
        let response = server.get(&format!("/map/{file}"), &[]).await;
        assert_eq!(response.status(), StatusCode::OK, "{file}");
        let kind = &response.headers()[header::CONTENT_TYPE];
        assert_eq!(kind, "text/javascript; charset=utf-8");
        let script = text(response).await;
        for import in script.split("from \"./").skip(1) {
            let (name, _) = import.split_once('"').expect("a name");
            if !files.iter().any(|file| file == name) {
                files.push(name.to_owned());
            }
        }
        at += 1;
    }
    assert_eq!(files.len(), 6, "{files:?}");
    let missing = server.get("/map/nope.js", &[]).await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}
