//! Live reads as a web page gets them. sdks/ts has the page.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, BodyDataStream, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use axum::response::Response;
use futures_util::StreamExt;
use serde_json::{Value, json};
use switchboard_conformance::{fresh_log, postgres};
use switchboard_mcp_events::Listeners;
use switchboard_server::sql;
use switchboard_store::Store;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const PAGE: &str = "http://localhost:5173";

const SETUP: &str = "
    CREATE EVENT job.started VERSION 1 (id INT NOT NULL, name TEXT);
    CREATE EVENT job.ended VERSION 1 (id INT NOT NULL, name TEXT);
    CREATE EVENT other.noted VERSION 1 (n TEXT);
    CREATE PROJECTION jobs AS
      SELECT id, latest_by_position(name) AS name, latest_by_position(_event) AS last
      FROM job.started, job.ended GROUP BY id;
    INSERT INTO job.started (id, name) VALUES (1, 'a')";

/// With `SETUP` in it.
const HEAD: u32 = 5;

const RUNNING: &str = "SELECT count(*) AS n FROM jobs WHERE last = 'job.started'";

struct Server {
    log: Arc<Listeners>,
    router: Router,
    stopping: CancellationToken,
}

impl Server {
    /// Its projector has read all of `SETUP`.
    async fn new(database: &str) -> Self {
        let log = fresh_log(database).await.expect("a fresh log");
        let stopping = CancellationToken::new();
        let origins = vec![PAGE.to_owned()];
        let router = switchboard_server::router(log.clone(), Vec::new(), origins, stopping.clone());
        let server = Self {
            log,
            router,
            stopping,
        };
        server.sql(SETUP).await;
        server.catch_up().await;
        server
    }

    async fn sql(&self, text: &str) {
        sql::run(&self.log, "test", None, text).await.expect(text);
    }

    async fn catch_up(&self) {
        while self.log.store().project().await.expect("moves on") {}
    }

    async fn send(&self, method: Method, path: &str, origin: Option<&str>) -> Response {
        let mut request = Request::builder().method(method).uri(path);
        request = request.header(header::HOST, "localhost");
        if let Some(origin) = origin {
            request = request.header(header::ORIGIN, origin);
        }
        let request = request.body(Body::empty()).expect("valid");
        let response = self.router.clone().oneshot(request).await;
        response.expect("infallible")
    }

    async fn get(&self, sql: &str, origin: Option<&str>) -> Response {
        self.send(Method::GET, &path(sql), origin).await
    }

    async fn follow(&self, sql: &str) -> Results {
        let response = self.get(sql, Some(PAGE)).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(allowed(response.headers()), Some(PAGE));
        Results(response.into_body().into_data_stream())
    }

    /// Why a live read of `sql` is refused.
    async fn refused(&self, sql: &str) -> String {
        let response = self.get(sql, Some(PAGE)).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{sql}");
        // Or the page couldn't read the reason.
        assert_eq!(allowed(response.headers()), Some(PAGE));
        text(response).await
    }
}

fn path(sql: &str) -> String {
    let encoded: String = sql.bytes().map(|byte| format!("%{byte:02X}")).collect();
    format!("/live?sql={encoded}")
}

fn allowed(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)?
        .to_str()
        .ok()
}

async fn text(response: Response) -> String {
    let body = to_bytes(response.into_body(), usize::MAX).await;
    String::from_utf8(body.expect("a body").to_vec()).expect("text")
}

struct Results(BodyDataStream);

impl Results {
    /// The next result, or `None` at the end.
    async fn next(&mut self) -> Option<Value> {
        let next = tokio::time::timeout(Duration::from_secs(10), self.0.next());
        let message = next.await.expect("in time")?.expect("a message");
        let message = std::str::from_utf8(&message).expect("text");
        let data = message.strip_prefix("data: ").expect("data");
        Some(serde_json::from_str(data).expect("JSON"))
    }

    async fn rows(&mut self) -> Value {
        self.next().await.expect("a result")["rows"].take()
    }

    async fn is_quiet(&mut self) {
        let next = tokio::time::timeout(Duration::from_millis(500), self.0.next()).await;
        assert!(next.is_err(), "{next:?}");
    }
}

#[tokio::test]
async fn a_projection_and_a_count_over_it_follow_the_log() {
    let server = Server::new("swb_live_projection").await;
    let mut jobs = server.follow("SELECT name, last FROM jobs").await;
    let mut running = server.follow(RUNNING).await;
    let first = json!({ "rows": [{ "name": "a", "last": "job.started" }], "truncated": false });
    assert_eq!(jobs.next().await, Some(first));
    assert_eq!(running.rows().await, json!([{ "n": 1 }]));

    server
        .sql("INSERT INTO job.started (id, name) VALUES (2, 'b')")
        .await;
    // The rows change once the projector has read it.
    running.is_quiet().await;
    server.catch_up().await;
    assert_eq!(running.rows().await, json!([{ "n": 2 }]));
    let both = json!([
        { "name": "a", "last": "job.started" },
        { "name": "b", "last": "job.started" },
    ]);
    assert_eq!(jobs.rows().await, both);

    // One starts and one ends, so there are still two.
    server
        .sql("INSERT INTO job.started (id, name) VALUES (3, 'c'); INSERT INTO job.ended (id) VALUES (1)")
        .await;
    server.catch_up().await;
    assert_eq!(jobs.rows().await[0]["last"], "job.ended");
    running.is_quiet().await;
    server.sql("INSERT INTO other.noted (n) VALUES ('x')").await;
    server.catch_up().await;
    jobs.is_quiet().await;
}

#[tokio::test]
async fn events_can_be_followed_without_a_projection() {
    let server = Server::new("swb_live_events").await;
    let mut names = server.follow("SELECT name FROM job.started").await;
    assert_eq!(names.rows().await, json!([{ "name": "a" }]));
    server.sql("INSERT INTO other.noted (n) VALUES ('x')").await;
    names.is_quiet().await;
    server
        .sql("INSERT INTO job.started (id, name) VALUES (2, 'b')")
        .await;
    assert_eq!(
        names.rows().await,
        json!([{ "name": "a" }, { "name": "b" }])
    );

    // Another process's events come by the projector, with or without a projection to move.
    server.sql("DROP PROJECTION jobs").await;
    let url = postgres().await.expect("runs");
    let mut config: tokio_postgres::Config = url.parse().expect("a URL");
    let other = Store::connect(config.dbname("swb_live_events").clone()).await;
    let insert = switchboard_dialect::parse("INSERT INTO job.started (id) VALUES (3)");
    let other = other.expect("connects");
    let inserted = other.execute("test", &insert.expect("parses")[0]).await;
    inserted.expect("inserts");
    server.catch_up().await;
    assert_eq!(names.rows().await[2], json!({ "name": null }));
}

#[tokio::test]
async fn nothing_comes_while_a_projection_rebuilds_and_then_its_new_rows_do() {
    let server = Server::new("swb_live_rebuild").await;
    let mut jobs = server.follow("SELECT * FROM jobs").await;
    let old = json!([{ "id": 1, "name": "a", "last": "job.started", "_sources": [5] }]);
    assert_eq!(jobs.rows().await, old);
    server
        .sql("ALTER PROJECTION jobs AS SELECT id, count(*) AS events FROM job.* GROUP BY id")
        .await;
    jobs.is_quiet().await;
    // A new one is told to try again.
    let response = server.get("SELECT * FROM jobs", Some(PAGE)).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let why = text(response).await;
    assert!(why.contains("`jobs` is rebuilding"), "{why}");
    server.catch_up().await;
    let new = json!([{ "id": 1, "events": 1, "_sources": [5] }]);
    assert_eq!(jobs.rows().await, new);

    // It can't be read any more, so the stream ends, and the next one says why.
    server.sql("DROP PROJECTION jobs").await;
    server.catch_up().await;
    assert_eq!(jobs.next().await, None);
    let why = server.refused("SELECT * FROM jobs").await;
    assert!(why.contains("jobs"), "{why}");
}

#[tokio::test]
async fn only_one_select_is_run() {
    let server = Server::new("swb_live_refused").await;
    for sql in [
        "INSERT INTO other.noted (n) VALUES ('x')",
        "SELECT * FROM jobs; INSERT INTO other.noted (n) VALUES ('x')",
        "INSERT INTO other.noted (n) VALUES ('x'); SELECT * FROM jobs",
        "SELECT * FROM jobs; SELECT * FROM jobs",
        "DROP PROJECTION jobs",
        "CREATE EVENT a.b VERSION 1 (n INT)",
        "RESUME KEY s 'a'",
        "",
    ] {
        assert_eq!(server.refused(sql).await, "a live read takes one SELECT");
    }
    for sql in ["SELECT * FROM system.keys", "SHOW TARGETS"] {
        let why = server.refused(sql).await;
        assert!(why.contains("can't follow the view"), "{why}");
    }
    assert!(
        server
            .refused("SELECT nope FROM jobs")
            .await
            .contains("nope")
    );
    let mut head = server
        .follow("SELECT max(_position) AS head FROM log")
        .await;
    assert_eq!(head.rows().await, json!([{ "head": HEAD }]));
}

#[tokio::test]
async fn a_page_gets_live_reads_from_an_allowed_origin_and_nothing_else() {
    let server = Server::new("swb_live_origins").await;
    for origin in [
        "http://localhost:5174",
        "https://localhost:5173",
        "http://localhost:5173.evil.example",
        "null",
    ] {
        let response = server.get(RUNNING, Some(origin)).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{origin}");
        assert_eq!(allowed(response.headers()), None);
    }
    // Not a page, such as the SDK in Node.
    let response = server.get(RUNNING, None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(allowed(response.headers()), None);

    // A browser asks first about a request with JSON in it, which is all these take.
    for path in ["/mcp", "/worker"] {
        for method in [Method::OPTIONS, Method::POST] {
            let response = server.send(method, path, Some(PAGE)).await;
            assert!(!response.status().is_success(), "{path}");
            assert_eq!(allowed(response.headers()), None);
        }
    }

    let request = Request::get(path(RUNNING))
        .header(header::HOST, "evil.example")
        .header(header::ORIGIN, PAGE)
        .body(Body::empty());
    let response = server.router.clone().oneshot(request.expect("valid")).await;
    let response = response.expect("infallible");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn stopping_the_service_ends_the_stream() {
    let server = Server::new("swb_live_stops").await;
    let mut running = server.follow(RUNNING).await;
    running.rows().await;
    server.stopping.cancel();
    assert_eq!(running.next().await, None);
}

#[test]
fn an_origin_is_written_as_browsers_do() {
    for origin in [
        "http://localhost:5173",
        "https://app.example.com",
        "http://[::1]:80",
    ] {
        assert_eq!(switchboard_server::origin(origin).as_deref(), Ok(origin));
    }
    for origin in [
        "",
        "*",
        "null",
        "localhost:5173",
        "http://",
        "http://localhost:5173/",
        "http://*.example.com",
        "https://App.example.com",
    ] {
        assert!(switchboard_server::origin(origin).is_err(), "{origin}");
    }
}
