//! The worker protocol as a worker sees it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use switchboard_conformance::{DATABASE_URL, fresh_log};
use switchboard_mcp_events::Listeners;
use switchboard_server::sql;
use switchboard_store::Outcome;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const LEASE_ENDED: i64 = -32001;
const INVALID: i64 = -32602;

struct Service {
    log: Arc<Listeners>,
    router: Router,
    stopping: CancellationToken,
}

/// A service with a subscription `s` on `job.queued`, keyed by `k`.
async fn service(database: &str, clauses: &str) -> Service {
    let url = std::env::var(DATABASE_URL).expect("SWITCHBOARD_DATABASE_URL: cargo xtask db");
    let log = fresh_log(&url, database).await.expect("a fresh log");
    let stopping = CancellationToken::new();
    let service = Service {
        router: switchboard_server::router(log.clone(), Vec::new(), stopping.clone()),
        log,
        stopping,
    };
    service
        .sql(&format!(
            "CREATE EVENT job.queued VERSION 1 (k TEXT, n INT);
             CREATE TARGET TYPE worker VERSION 1;
             CREATE TARGET pool TYPE worker;
             CREATE SUBSCRIPTION s AS SELECT k, n FROM job.queued
             PARTITION BY k {clauses} DELIVER TO pool"
        ))
        .await;
    service
}

impl Service {
    async fn sql(&self, text: &str) -> Vec<Value> {
        let ran = sql::run(&self.log, "tester", text).await;
        match ran.expect("runs").pop() {
            Some(Outcome::Rows { rows, .. }) => rows.into_iter().map(Value::Object).collect(),
            _ => Vec::new(),
        }
    }

    async fn queue(&self, k: &str, n: u32) {
        self.sql(&format!(
            "INSERT INTO job.queued (k, n) VALUES ('{k}', {n})"
        ))
        .await;
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value, i64> {
        let body = json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params });
        let request = Request::post("/worker")
            .header(header::HOST, "localhost:7922")
            .header(header::CONTENT_TYPE, "application/json")
            .header("switchboard-caller", "w1")
            .body(Body::from(body.to_string()))
            .expect("valid");
        let response = self.router.clone().oneshot(request).await;
        let response = response.expect("infallible");
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await;
        let body: Value = serde_json::from_slice(&body.expect("a body")).expect("JSON");
        assert_eq!((&body["jsonrpc"], &body["id"]), (&json!("2.0"), &json!(7)));
        match body["error"]["code"].as_i64() {
            Some(code) => Err(code),
            None => Ok(body["result"].clone()),
        }
    }

    /// Takes with a lease of a minute, and returns each lease.
    async fn take(&self, limit: u32, wait: f64) -> Vec<Value> {
        let params = json!({ "subscription": "s", "limit": limit, "lease": 60, "wait": wait });
        let taken = self.call("subscriptions/take", params).await;
        let taken = taken.expect("takes");
        taken["leases"].as_array().expect("leases").clone()
    }

    async fn on(&self, method: &str, lease: &Value) -> Result<Value, i64> {
        self.call(method, json!({ "lease": lease["lease"] })).await
    }

    async fn head(&self) -> Value {
        let last = "SELECT _position FROM log ORDER BY _position DESC LIMIT 1";
        self.sql(last).await[0]["_position"].clone()
    }
}

#[tokio::test]
async fn a_key_is_delivered_in_order_and_one_at_a_time() {
    let service = service("swb_worker_order", "").await;
    for (k, n) in [("a", 1), ("a", 2), ("b", 1)] {
        service.queue(k, n).await;
    }
    let head = service.head().await;
    let first = service.take(10, 0.0).await;
    let keys: Vec<_> = first.iter().map(|lease| &lease["key"]).collect();
    assert_eq!(keys, ["a", "b"]);
    assert_eq!(first[0]["events"], json!([{ "k": "a", "n": 1 }]));
    assert_eq!(first[0]["attempt"], 1);
    let queued = service.sql("SELECT _position FROM job.queued").await;
    assert_eq!(first[0]["positions"], json!([queued[0]["_position"]]));
    assert_eq!(
        service.take(10, 0.0).await,
        [] as [Value; 0],
        "both are leased"
    );

    let keys = "SELECT key, lag, leased_by, attempts, status FROM system.keys";
    let row = json!({ "key": "a", "lag": 2, "leased_by": "w1", "attempts": 0, "status": "leased" });
    assert_eq!(service.sql(keys).await[0], row);
    let target = "SELECT workers_online, backlog FROM system.targets";
    let row = json!({ "workers_online": 1, "backlog": 3 });
    assert_eq!(service.sql(target).await[0], row);

    service
        .on("subscriptions/ack", &first[0])
        .await
        .expect("acks");
    let next = service.take(10, 0.0).await;
    assert_eq!(next[0]["events"], json!([{ "k": "a", "n": 2 }]));
    let again = service.on("subscriptions/ack", &first[0]).await;
    assert_eq!(again, Err(LEASE_ENDED));
    // Taking, acking and releasing write nothing.
    service
        .on("subscriptions/release", &next[0])
        .await
        .expect("releases");
    assert_eq!(service.head().await, head);
    assert_eq!(
        service.take(1, 0.0).await[0]["attempt"],
        1,
        "a release isn't a failure"
    );
}

#[tokio::test]
async fn a_key_parks_when_its_attempts_run_out() {
    let service = service("swb_worker_park", "MAX ATTEMPTS 2").await;
    service.queue("a", 1).await;
    service.queue("a", 2).await;
    let fail = |lease: &Value, error: &str| json!({ "lease": lease["lease"], "error": error });
    for (attempt, error) in [(1, "first"), (2, "second")] {
        let taken = service.take(1, 0.0).await;
        assert_eq!(taken[0]["attempt"], attempt);
        let released = service
            .call("subscriptions/release", fail(&taken[0], error))
            .await;
        released.expect("releases");
    }
    assert_eq!(service.take(1, 0.0).await, [] as [Value; 0]);
    service.queue("b", 1).await;
    assert_eq!(
        service.take(1, 0.0).await[0]["key"],
        "b",
        "others keep flowing"
    );

    let parked = "SELECT * FROM system.key.parked";
    let parked = &service.sql(parked).await[0];
    let poison = "SELECT _position FROM job.queued WHERE k = 'a' AND n = 1";
    let poison = service.sql(poison).await[0]["_position"].clone();
    assert_eq!(parked["positions"], json!([poison]));
    assert_eq!(parked["error"], "second");
    assert_eq!(parked["attempts"], 2);
    assert_eq!(parked["_appended_by"], "switchboard");

    service.sql("RESUME KEY s 'a'").await;
    let retried = service.take(1, 0.0).await;
    assert_eq!(retried[0]["events"], json!([{ "k": "a", "n": 1 }]));
    assert_eq!(retried[0]["attempt"], 1);
    service
        .on("subscriptions/release", &retried[0])
        .await
        .expect("releases");
    service.sql(&format!("SKIP EVENT s 'a' AT {poison}")).await;
    assert_eq!(
        service.take(1, 0.0).await[0]["events"],
        json!([{ "k": "a", "n": 2 }])
    );
}

#[tokio::test]
async fn a_lease_runs_out_unless_its_extended() {
    let service = service("swb_worker_expire", "").await;
    service.queue("a", 1).await;
    let take = json!({ "subscription": "s", "lease": 0.2 });
    let taken = service
        .call("subscriptions/take", take.clone())
        .await
        .expect("takes");
    let lease = &taken["leases"][0];
    let extend = json!({ "lease": lease["lease"], "duration": 0.6 });
    service
        .call("subscriptions/extend", extend.clone())
        .await
        .expect("extends");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(service.take(1, 0.0).await, [] as [Value; 0]);
    // It ends on its own, with nothing to say so but the clock.
    let next = service.take(1, 5.0).await;
    assert_eq!(next[0]["attempt"], 2);
    for method in ["subscriptions/ack", "subscriptions/release"] {
        assert_eq!(service.on(method, lease).await, Err(LEASE_ENDED));
    }
    assert_eq!(
        service.call("subscriptions/extend", extend).await,
        Err(LEASE_ENDED)
    );
}

#[tokio::test]
async fn a_burst_is_one_delivery() {
    let service = service("swb_worker_coalesce", "COALESCE AFTER 1 SECOND").await;
    service.queue("a", 1).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    service.queue("a", 2).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        service.take(1, 0.0).await,
        [] as [Value; 0],
        "it isn't quiet yet"
    );
    let taken = service.take(1, 5.0).await;
    assert_eq!(
        taken[0]["events"],
        json!([{ "k": "a", "n": 1 }, { "k": "a", "n": 2 }])
    );
    service.queue("a", 3).await;
    service
        .on("subscriptions/ack", &taken[0])
        .await
        .expect("acks");
    assert_eq!(
        service.take(1, 5.0).await[0]["events"],
        json!([{ "k": "a", "n": 3 }])
    );
}

#[tokio::test]
async fn take_waits_for_work() {
    let service = service("swb_worker_wait", "").await;
    let started = Instant::now();
    assert_eq!(service.take(1, 0.3).await, [] as [Value; 0]);
    assert!(started.elapsed() >= Duration::from_millis(300));

    let started = Instant::now();
    let (taken, ()) = tokio::join!(service.take(1, 20.0), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        service.queue("a", 1).await;
        service.queue("a", 2).await;
    });
    assert_eq!(taken[0]["events"][0]["n"], 1);
    // An ack frees the key for a call that's already waiting.
    let (next, acked) = tokio::join!(service.take(1, 20.0), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        service.on("subscriptions/ack", &taken[0]).await
    });
    acked.expect("acks");
    assert_eq!(next[0]["events"][0]["n"], 2);
    // Stopping answers whoever is waiting.
    let (none, ()) = tokio::join!(service.take(1, 20.0), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        service.stopping.cancel();
    });
    assert_eq!(none, [] as [Value; 0]);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn an_event_its_query_cant_select_stops_only_its_key() {
    let service = service("swb_worker_poison", "").await;
    let alter = "ALTER SUBSCRIPTION s AS SELECT k, 10 / n AS share FROM job.queued
                 PARTITION BY k MAX ATTEMPTS 2 DELIVER TO pool";
    service.sql(alter).await;
    service.queue("a", 0).await;
    service.queue("b", 5).await;
    let mut taken = Vec::new();
    for _ in 0..4 {
        taken.extend(service.take(5, 0.0).await);
    }
    let taken: Vec<_> = taken.iter().map(|lease| &lease["events"]).collect();
    assert_eq!(taken, [&json!([{ "k": "b", "share": 2 }])]);
    let parked = service
        .sql("SELECT key, error FROM system.key.parked")
        .await;
    assert_eq!(parked, [json!({ "key": "a", "error": "division by zero" })]);
}

#[tokio::test]
async fn bad_calls_are_refused() {
    let service = service("swb_worker_refuse", "").await;
    for (method, params) in [
        (
            "subscriptions/take",
            json!({ "subscription": "t", "lease": 1 }),
        ),
        ("subscriptions/take", json!({ "subscription": "s" })),
        (
            "subscriptions/take",
            json!({ "subscription": "s", "lease": 0 }),
        ),
        (
            "subscriptions/take",
            json!({ "subscription": "s", "lease": 1, "limit": 0 }),
        ),
        (
            "subscriptions/take",
            json!({ "subscription": "s", "lease": 1, "wait": 31 }),
        ),
        (
            "subscriptions/take",
            json!({ "subscription": "s", "lease": 1, "wiat": 1 }),
        ),
        (
            "subscriptions/extend",
            json!({ "lease": "x", "duration": -1 }),
        ),
    ] {
        assert_eq!(
            service.call(method, params.clone()).await,
            Err(INVALID),
            "{params}"
        );
    }
    let unknown = service.call("subscriptions/peek", json!({})).await;
    assert_eq!(unknown, Err(-32601));

    // A web page can reach a local service, but not with its own `Host` or as JSON.
    let request = Request::post("/worker").header(header::CONTENT_TYPE, "application/json");
    for (host, kind) in [
        ("evil.example", "application/json"),
        ("localhost", "text/plain"),
    ] {
        let request = Request::post("/worker")
            .header(header::HOST, host)
            .header(header::CONTENT_TYPE, kind);
        let request = request.body(Body::from(r#"{"method": "subscriptions/ack"}"#));
        let response = service
            .router
            .clone()
            .oneshot(request.expect("valid"))
            .await;
        assert!(
            response.expect("infallible").status().is_client_error(),
            "{host}"
        );
    }
    let request = request.body(Body::empty()).expect("valid");
    let response = service
        .router
        .clone()
        .oneshot(request)
        .await
        .expect("infallible");
    assert_eq!(response.status(), StatusCode::FORBIDDEN, "no `Host` at all");
}

#[tokio::test]
async fn an_event_queued_during_an_ack_is_still_delivered() {
    let service = service("swb_worker_race", "").await;
    service.queue("a", 0).await;
    for n in 1..=200 {
        let taken = service.take(1, 5.0).await;
        assert_eq!(taken.len(), 1, "event {} is stranded", n - 1);
        service.queue("a", n).await;
        // Reading the keys queues it. The ack comes at a different point of that each time.
        let ack = async {
            tokio::time::sleep(Duration::from_micros(u64::from(n % 40) * 200)).await;
            service.on("subscriptions/ack", &taken[0]).await
        };
        let (acked, _) = tokio::join!(ack, service.sql("SELECT * FROM system.keys"));
        acked.expect("acks");
    }
}
