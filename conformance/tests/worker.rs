//! The worker protocol as a worker sees it.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use jiff::Timestamp;
use serde_json::{Value, json};
use switchboard_conformance::{fresh_log, postgres};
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
    let log = fresh_log(database).await.expect("a fresh log");
    service_of(log, clauses).await
}

async fn service_of(log: Arc<Listeners>, clauses: &str) -> Service {
    let stopping = CancellationToken::new();
    let service = Service {
        router: switchboard_server::router(log.clone(), Vec::new(), Vec::new(), stopping.clone()),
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

/// The store's own tables, to change what a test can't wait for.
async fn admin(database: &str) -> tokio_postgres::Client {
    let mut config: tokio_postgres::Config =
        postgres().await.expect("started").parse().expect("a URL");
    let (admin, connection) = config
        .dbname(database)
        .connect(tokio_postgres::NoTls)
        .await
        .expect("connects");
    tokio::spawn(connection);
    admin
}

impl Service {
    async fn sql(&self, text: &str) -> Vec<Value> {
        let ran = sql::run(&self.log, "tester", None, text).await;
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

    /// Runs `text` through the tool as a run holding `token` does. Returns what it answers, or
    /// why it's refused.
    async fn as_run(&self, token: &Value, text: &str) -> Result<Value, String> {
        let params = json!({ "name": "run_statement", "arguments": { "sql": text } });
        let body = json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": params });
        let request = Request::post("/mcp")
            .header(header::HOST, "localhost:7922")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header("switchboard-caller", "someone else")
            .header("switchboard-token", token.as_str().expect("a token"))
            .body(Body::from(body.to_string()))
            .expect("valid");
        let response = self.router.clone().oneshot(request).await;
        let body = to_bytes(response.expect("infallible").into_body(), usize::MAX).await;
        let body: Value = serde_json::from_slice(&body.expect("a body")).expect("JSON");
        let result = &body["result"];
        if result["isError"] == true {
            return Err(result["content"][0]["text"].to_string());
        }
        Ok(result["structuredContent"]["results"].clone())
    }

    async fn take(&self, limit: u32, wait: f64) -> Vec<Value> {
        self.take_from("s", limit, wait).await
    }

    /// Takes with a lease of a minute, and returns each lease.
    async fn take_from(&self, subscription: &str, limit: u32, wait: f64) -> Vec<Value> {
        let params =
            json!({ "subscription": subscription, "limit": limit, "lease": 60, "wait": wait });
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
    again.expect("says again that it's acked");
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
async fn every_delivery_is_recorded_with_how_it_ended() {
    let service = service("swb_worker_deliveries", "RETRY AFTER 0 SECONDS").await;
    service.queue("a", 1).await;
    let head = service.head().await;
    let release = |lease: &Value, error: &str| json!({ "lease": lease["lease"], "error": error });
    let shown = "SELECT attempt, acked_at IS NOT NULL AS acked, ended_at IS NOT NULL AS ended, \
                 outcome, error FROM system.deliveries ORDER BY started_at DESC LIMIT 1";
    let row = |attempt: i32, acked: bool, outcome: Option<&str>, error: Option<&str>| {
        json!({ "attempt": attempt, "acked": acked, "ended": outcome.is_some(),
                "outcome": outcome, "error": error })
    };

    let lease = service.take(1, 0.0).await.remove(0);
    let whose = "SELECT subscription, key, positions, target, worker FROM system.deliveries";
    let expected = json!({ "subscription": "s", "key": "a", "positions": lease["positions"],
                           "target": "pool", "worker": "w1" });
    assert_eq!(service.sql(whose).await, [expected]);
    assert_eq!(service.sql(shown).await, [row(1, false, None, None)]);
    let released = service.on("subscriptions/release", &lease).await;
    released.expect("releases");
    let given_back = row(1, false, Some("released"), None);
    assert_eq!(service.sql(shown).await, [given_back]);

    let lease = service.take(1, 0.0).await.remove(0);
    let failed = service.call("subscriptions/release", release(&lease, "no\0"));
    failed.await.expect("releases");
    let failed = row(1, false, Some("failed"), Some("no"));
    assert_eq!(service.sql(shown).await, [failed]);

    // Shown as soon as it runs out, whether or not anyone has looked for expired leases.
    let run_out = async |lease: &Value| {
        let extend = json!({ "lease": lease["lease"], "duration": 0.01 });
        let extended = service.call("subscriptions/extend", extend).await;
        extended.expect("extends");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let lease = service.take(1, 0.0).await.remove(0);
    run_out(&lease).await;
    let expired = row(2, false, Some("expired"), None);
    assert_eq!(service.sql(shown).await, std::slice::from_ref(&expired));
    service.log.store().expire().await.expect("expires");
    assert_eq!(service.sql(shown).await, [expired]);

    // A run goes on after its ack, and ends by itself.
    for (n, outcome, error) in [
        (1, "done", None),
        (2, "failed", Some("the run died")),
        (3, "expired", None),
    ] {
        if n > 1 {
            service.queue("a", n).await;
        }
        let attempt = if n == 1 { 3 } else { 1 };
        let lease = service.take(1, 0.0).await.remove(0);
        let acked = service.on("subscriptions/ack", &lease).await;
        acked.expect("acks");
        assert_eq!(service.sql(shown).await, [row(attempt, true, None, None)]);
        match (outcome, error) {
            ("expired", _) => run_out(&lease).await,
            (_, Some(error)) => {
                let ended = service.call("subscriptions/release", release(&lease, error));
                ended.await.expect("releases");
            }
            _ => {
                let ended = service.on("subscriptions/release", &lease).await;
                ended.expect("releases");
            }
        }
        let ended = row(attempt, true, Some(outcome), error);
        assert_eq!(service.sql(shown).await, std::slice::from_ref(&ended));
        service.log.store().expire().await.expect("expires");
        assert_eq!(service.sql(shown).await, [ended]);
    }
    // Only the inserts of the last two rounds.
    let head = head.as_i64().expect("a position");
    assert_eq!(service.head().await, head + 2);

    // What was delivered outlives the subscription.
    service.queue("a", 4).await;
    service.take(1, 0.0).await.remove(0);
    service.sql("DROP SUBSCRIPTION s").await;
    let dropped = row(1, false, Some("dropped"), None);
    assert_eq!(service.sql(shown).await, [dropped]);
    let all = "SELECT key FROM system.deliveries";
    assert_eq!(service.sql(all).await.len(), 7);

    let admin = admin("swb_worker_deliveries").await;
    let age = "UPDATE deliveries SET ended_at = ended_at - interval '7 days' \
               WHERE outcome = 'done'";
    admin.execute(age, &[]).await.expect("updates");
    service.log.store().expire().await.expect("expires");
    assert_eq!(service.sql(all).await.len(), 6);
}

#[tokio::test]
async fn a_key_parks_when_its_attempts_run_out() {
    let service = service("swb_worker_park", "MAX ATTEMPTS 2 RETRY AFTER 0 SECONDS").await;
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
async fn each_failed_attempt_waits_longer_for_the_next() {
    let database = "swb_worker_retry";
    let service = service(database, "MAX ATTEMPTS 9").await;
    let admin = admin(database).await;
    let shown = "SELECT retry_at, status FROM system.keys WHERE key = 'a'";
    let fail = |lease: &Value| json!({ "lease": lease["lease"], "error": "no" });
    // As if the wait was over.
    let pass = "UPDATE subscription_keys SET retry_at = clock_timestamp()";

    let default = &[1, 2, 4, 8, 16, 32, 60, 60][..];
    for (clause, waits) in [
        ("RETRY AFTER 0 SECONDS", &[0, 0, 0][..]),
        ("RETRY AFTER 3 SECONDS UP TO 10 SECONDS", &[3, 6, 10, 10]),
        // Leaving it out goes back to the default.
        ("", default),
    ] {
        let alter = format!(
            "ALTER SUBSCRIPTION s AS SELECT k, n FROM job.queued
             PARTITION BY k MAX ATTEMPTS 9 {clause} DELIVER TO pool"
        );
        service.sql(&alter).await;
        service.queue("a", 1).await;
        for wait in waits {
            let lease = service.take(1, 0.0).await.remove(0);
            let failed = Timestamp::now();
            let released = service.call("subscriptions/release", fail(&lease)).await;
            released.expect("releases");
            let key = service.sql(shown).await.remove(0);
            assert_eq!(key["status"], "idle");
            if *wait == 0 {
                assert_eq!(key["retry_at"], Value::Null);
                continue;
            }
            let retry_at = key["retry_at"].as_str().expect("a time");
            let retry_at: Timestamp = retry_at.parse().expect("a time");
            let waits = retry_at.duration_since(failed).as_secs_f64();
            let wait = f64::from(*wait);
            assert!((wait..wait + 0.9).contains(&waits), "{waits}, not {wait}");
            assert_eq!(service.take(1, 0.0).await, [] as [Value; 0]);
            // Only that key waits.
            service.queue("b", 1).await;
            let other = service.take(1, 0.0).await.remove(0);
            assert_eq!(other["key"], "b");
            let acked = service.on("subscriptions/ack", &other).await;
            acked.expect("acks");
            admin.execute(pass, &[]).await.expect("updates");
        }
        if waits != default {
            let lease = service.take(1, 0.0).await.remove(0);
            let acked = service.on("subscriptions/ack", &lease).await;
            acked.expect("acks");
        }
    }

    // Giving it back isn't a failure, so it doesn't wait.
    let lease = service.take(1, 0.0).await.remove(0);
    let released = service.on("subscriptions/release", &lease).await;
    released.expect("releases");
    let lease = service.take(1, 0.0).await.remove(0);
    assert_eq!(lease["attempt"], 9);
    let released = service.call("subscriptions/release", fail(&lease)).await;
    released.expect("releases");
    let parked = json!({ "retry_at": null, "status": "parked" });
    assert_eq!(service.sql(shown).await, [parked]);
    service.sql("RESUME KEY s 'a'").await;
    let lease = service.take(1, 0.0).await.remove(0);
    assert_eq!(lease["attempt"], 1);

    // A lease that runs out is a failure too, and skipping the event ends the wait.
    let extend = json!({ "lease": lease["lease"], "duration": 0.01 });
    let extended = service.call("subscriptions/extend", extend).await;
    extended.expect("extends");
    tokio::time::sleep(Duration::from_millis(20)).await;
    service.queue("a", 2).await;
    assert_eq!(service.take(1, 0.0).await, [] as [Value; 0]);
    let at = &lease["positions"][0];
    service.sql(&format!("SKIP EVENT s 'a' AT {at}")).await;
    let next = service.take(1, 0.0).await.remove(0);
    assert_eq!(next["events"][0]["n"], 2);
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
async fn an_event_its_query_cant_select_is_skipped() {
    let service = service("swb_worker_poison", "").await;
    let alter = |clauses: &str| {
        format!(
            "ALTER SUBSCRIPTION s AS SELECT k, 10 / n AS share FROM job.queued
             PARTITION BY k {clauses} DELIVER TO pool"
        )
    };
    service.sql(&alter("")).await;
    for (k, n) in [("a", 0), ("a", 5), ("b", 2), ("b", 0)] {
        service.queue(k, n).await;
    }
    // Whoever gets there first skips it, and it's recorded once.
    let takes = (0..8).map(|_| service.take(5, 0.0));
    let taken = futures_util::future::join_all(takes).await.concat();
    let mut events: Vec<_> = taken.iter().map(|lease| &lease["events"]).collect();
    events.sort_by_key(|events| events.to_string());
    let share = |k: &str, share: u32| json!([{ "k": k, "share": share }]);
    assert_eq!(events, [&share("a", 2), &share("b", 5)]);
    assert!(taken.iter().all(|lease| lease["attempt"] == 1), "{taken:?}");
    let at = "SELECT _position FROM job.queued WHERE k = 'a' AND n = 0";
    let at = service.sql(at).await[0]["_position"].clone();
    let failed = "SELECT subscription, position, event, key, error FROM system.query.failed";
    let row = json!({
        "subscription": "s", "position": at, "event": "job.queued", "key": "a",
        "error": "division by zero",
    });
    assert_eq!(service.sql(failed).await, [row]);
    for lease in &taken {
        service.on("subscriptions/ack", lease).await.expect("acks");
    }

    // The rest of a batch still goes out.
    service.sql(&alter("COALESCE AFTER 1 SECOND")).await;
    for n in [1, 0, 2, 0] {
        service.queue("c", n).await;
    }
    let taken = service.take(5, 5.0).await;
    let batch = json!([{ "k": "c", "share": 10 }, { "k": "c", "share": 5 }]);
    let taken: BTreeMap<_, _> = taken
        .iter()
        .map(|lease| (lease["key"].as_str().expect("text"), &lease["events"]))
        .collect();
    assert_eq!(taken["c"], &batch);
    let count = "SELECT key, count(*) AS n FROM system.query.failed GROUP BY key";
    let counts =
        ["a", "b", "c"].map(|key| json!({ "key": key, "n": if key == "c" { 2 } else { 1 } }));
    assert_eq!(service.sql(count).await, counts);
}

#[tokio::test]
async fn an_event_that_cant_be_upcast_is_skipped() {
    let service = service("swb_worker_upcast", "").await;
    for n in [0, 5] {
        service.queue("a", n).await;
    }
    let version = "ALTER EVENT job.queued ADD VERSION 2 (k TEXT, n INT, share INT NOT NULL)
         UPCAST FROM 1 AS SELECT *, 10 / n AS share";
    service.sql(version).await;
    let alter = |filter: &str| {
        format!(
            "ALTER SUBSCRIPTION s AS SELECT k, share FROM job.queued {filter}
             PARTITION BY k DELIVER TO pool"
        )
    };
    let at = "SELECT _position AS at FROM job.queued ORDER BY at LIMIT 1";
    let at = service.sql(at).await[0]["at"].clone();
    let error = format!(
        "`job.queued` version 1 can't be upcast to version 2 at the event {at}: division by zero"
    );
    let failed = "SELECT subscription, position, key, error FROM system.query.failed";
    let row = |subscription: &str, key: Value| json!({ "subscription": subscription, "position": at, "key": key, "error": error });

    // It has a key, and can't be delivered.
    service.sql(&alter("")).await;
    let lease = service.take(1, 5.0).await.remove(0);
    assert_eq!(lease["events"], json!([{ "k": "a", "share": 2 }]));
    assert_eq!(service.sql(failed).await, [row("s", json!("a"))]);
    service.on("subscriptions/ack", &lease).await.expect("acks");

    // The WHERE already needs what the upcast works out.
    let other = alter("WHERE share > 0")
        .replace("ALTER SUBSCRIPTION s", "CREATE SUBSCRIPTION early")
        + " FROM POSITION 0";
    service.sql(&other).await;
    let keys = "SELECT key, lag FROM system.keys WHERE subscription = 'early'";
    assert_eq!(service.sql(keys).await, [json!({ "key": "a", "lag": 1 })]);
    let rows = [row("s", json!("a")), row("early", Value::Null)];
    assert_eq!(service.sql(failed).await, rows);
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

#[tokio::test]
async fn what_a_run_writes_says_what_it_responds_to() {
    let service = service("swb_worker_token", "COALESCE AFTER 1 SECOND").await;
    service.sql("CREATE EVENT job.done VERSION 1 (n INT)").await;
    service.queue("a", 1).await;
    service.queue("a", 2).await;
    let delivered = service.sql("SELECT _id FROM job.queued").await;
    let (first, second) = (&delivered[0]["_id"], &delivered[1]["_id"]);
    let lease = service.take(1, 5.0).await.remove(0);
    let token = &lease["token"];
    // One that came while it runs isn't what it responds to.
    service.queue("a", 3).await;
    let done = "INSERT INTO job.done (_id, n) VALUES ('d1', 1);
                INSERT INTO job.done IN RESPONSE TO ('other') (_id, n) VALUES ('d2', 1)";
    service.as_run(token, done).await.expect("inserts");
    let written = "SELECT _id, _appended_by, _in_response_to FROM job.done";
    let row =
        |id: &str, to: Value| json!({ "_id": id, "_appended_by": "pool", "_in_response_to": to });
    let expected = [
        row("d1", json!([first, second])),
        row("d2", json!(["other", first, second])),
    ];
    assert_eq!(service.sql(written).await, expected);

    // It isn't the lease, so a run can't end its own delivery.
    for method in ["subscriptions/ack", "subscriptions/release"] {
        let ended = service.call(method, json!({ "lease": token })).await;
        assert_eq!(ended, Err(LEASE_ENDED));
    }
    let release = service.on("subscriptions/release", &lease).await;
    release.expect("releases");
    let again = service.take(1, 5.0).await.remove(0);
    let late = service.as_run(token, done).await.expect_err("it ended");
    assert!(late.contains("this lease has ended"), "{late}");
    // The next delivery is the same caller, so a repeated id adds nothing.
    let repeated = service.as_run(&again["token"], done).await;
    let repeated = repeated.expect("inserts");
    assert_eq!(repeated[0]["inserted"][0]["duplicate"], true);
}

#[tokio::test]
async fn a_run_keeps_its_token_after_the_ack() {
    let service = service("swb_worker_run", "").await;
    service.sql("CREATE EVENT job.done VERSION 1 (n INT)").await;
    service.queue("a", 1).await;
    service.queue("a", 2).await;
    let id = service.sql("SELECT _id FROM job.queued").await[0]["_id"].clone();
    let lease = service.take(1, 0.0).await.remove(0);
    let token = &lease["token"];
    service.on("subscriptions/ack", &lease).await.expect("acks");

    // The key has moved on, and the run still says what it was given.
    let next = service.take(1, 0.0).await.remove(0);
    assert_eq!(next["events"][0]["n"], 2);
    let done = "INSERT INTO job.done (n) VALUES (1);
                CREATE SUBSCRIPTION watch AS SELECT n FROM job.done DELIVER TO CURRENT";
    service.as_run(token, done).await.expect("runs");
    let written = "SELECT _appended_by, _in_response_to FROM job.done";
    let row = json!({ "_appended_by": "pool", "_in_response_to": [id] });
    assert_eq!(service.sql(written).await, [row]);
    service.sql("INSERT INTO job.done (n) VALUES (2)").await;
    let watched = service.take_from("watch", 1, 0.0).await.remove(0);
    assert_eq!(watched["thread_id"], lease["thread_id"]);

    // Ending the run, even badly, leaves the key to whoever has it now.
    let failed = json!({ "lease": lease["lease"], "error": "it crashed" });
    let released = service.call("subscriptions/release", failed).await;
    released.expect("ends the run");
    let late = service.as_run(token, done).await.expect_err("it ended");
    assert!(late.contains("this lease has ended"), "{late}");
    for method in ["subscriptions/ack", "subscriptions/release"] {
        assert_eq!(service.on(method, &lease).await, Err(LEASE_ENDED));
    }
    service.on("subscriptions/ack", &next).await.expect("acks");

    // One that nobody extends runs out.
    let extend = |duration: f64| json!({ "lease": next["lease"], "duration": duration });
    let extended = service.call("subscriptions/extend", extend(0.1)).await;
    extended.expect("extends");
    tokio::time::sleep(Duration::from_millis(200)).await;
    service.take(1, 0.0).await;
    let extended = service.call("subscriptions/extend", extend(1.0)).await;
    assert_eq!(extended, Err(LEASE_ENDED));
}

#[tokio::test]
async fn deliver_to_current_comes_back_to_the_runs_key() {
    let service = service("swb_worker_current", "").await;
    service
        .sql(
            "CREATE EVENT check.failed VERSION 1 (n INT);
             CREATE TARGET TYPE agent VERSION 1 SUBSCRIPTION OPTIONS (prompt TEXT NOT NULL, m INT);
             CREATE TARGET fixer TYPE agent;
             CREATE SUBSCRIPTION fix AS SELECT k FROM job.queued PARTITION BY k
             DELIVER TO fixer WITH (prompt = k, m = 1)",
        )
        .await;
    service.queue("a", 1).await;
    service.queue("b", 1).await;
    let mut leases = service.take_from("fix", 2, 0.0).await;
    let (b, a) = (leases.pop().expect("b"), leases.pop().expect("a"));
    let watch = |name: &str, clauses: &str| {
        format!(
            "CREATE SUBSCRIPTION {name} AS SELECT n FROM check.failed DELIVER TO CURRENT {clauses}"
        )
    };
    let text = watch("watch", "WITH (m = 2)");
    service.as_run(&a["token"], &text).await.expect("creates");
    let shown = "SELECT deliver_to, options, option_columns, partition_by, origin, origin_key
                 FROM system.subscriptions WHERE name = 'watch'";
    let row = json!({
        "deliver_to": "fixer", "options": { "prompt": "a", "m": 2 }, "option_columns": {},
        "partition_by": [],
        "origin": "fix", "origin_key": "a",
    });
    assert_eq!(service.sql(shown).await, [row]);

    // The run is still going. Whether another can start beside it is up to the worker.
    service.sql("INSERT INTO check.failed (n) VALUES (1)").await;
    let watched = service.take_from("watch", 5, 0.0).await.remove(0);
    assert_eq!(watched["key"], "a");
    assert_eq!(watched["origin"], "fix");
    assert_eq!(watched["options"], json!({ "prompt": "a", "m": 2 }));
    assert_eq!(watched["events"], json!([{ "n": 1 }]));

    // A run that `watch` started is `fix`'s too.
    let text = watch("again", "");
    let created = service.as_run(&watched["token"], &text).await;
    created.expect("creates");
    let shown = "SELECT origin, origin_key FROM system.subscriptions WHERE name = 'again'";
    let row = json!({ "origin": "fix", "origin_key": "a" });
    assert_eq!(service.sql(shown).await, [row]);

    // Only a run of the same key can say `CURRENT` again.
    let alter = "ALTER SUBSCRIPTION watch AS SELECT n FROM check.failed WHERE n > 1
                 DELIVER TO CURRENT";
    let refused = service.as_run(&b["token"], alter).await;
    let refused = refused.expect_err("another key");
    assert!(refused.contains("can't change which key"), "{refused}");
    let altered = service.as_run(&watched["token"], alter).await;
    altered.expect("alters");
}

#[tokio::test]
async fn an_option_can_come_from_the_event() {
    let service = service("swb_worker_options", "").await;
    service
        .sql(
            "CREATE TARGET TYPE agent VERSION 1
             SUBSCRIPTION OPTIONS (about TEXT NOT NULL, share DOUBLE PRECISION DEFAULT 5, note TEXT);
             CREATE TARGET agents TYPE agent;
             INSERT INTO job.queued (k, n) VALUES ('a', 1), (NULL, 3), ('a', NULL);
             CREATE SUBSCRIPTION fed AS SELECT n FROM job.queued MAX ATTEMPTS 1
             FROM POSITION 1 DELIVER TO agents WITH (about = k, share = n, note = 'hi')",
        )
        .await;
    for options in [
        json!({ "about": "a", "share": 1, "note": "hi" }),
        // NULL is as if it weren't set.
        json!({ "about": "a", "share": 5.0, "note": "hi" }),
    ] {
        let lease = service.take_from("fed", 1, 0.0).await.remove(0);
        assert_eq!(lease["origin"], "fed");
        assert_eq!(lease["attempt"], 1);
        assert_eq!(lease["options"]["about"], options["about"]);
        assert_eq!(
            lease["options"]["share"].as_f64(),
            options["share"].as_f64()
        );
        assert_eq!(lease["options"]["note"], options["note"]);
        service.on("subscriptions/ack", &lease).await.expect("acks");
    }
    // A NULL that a required option can't take skips that event, and only that one.
    let failed = |name: &str| {
        format!(
            "SELECT position, key, error FROM system.query.failed WHERE subscription = '{name}'"
        )
    };
    let nulls = "SELECT _position FROM job.queued WHERE k IS NULL";
    let skipped = |at: &Value| {
        let error = "the option `about` has to be set, and its column is NULL";
        json!({ "position": at["_position"], "key": "", "error": error })
    };
    let at = service.sql(nulls).await;
    assert_eq!(service.sql(&failed("fed")).await, [skipped(&at[0])]);

    // NULL and an empty string are the same key, so one batch can have both.
    service
        .sql(
            "INSERT INTO job.queued (k, n) VALUES ('', 4), (NULL, 5), ('', 6);
             CREATE SUBSCRIPTION batches AS SELECT n FROM job.queued WHERE n > 2 PARTITION BY k
             COALESCE AFTER 1 SECOND FROM POSITION 1 DELIVER TO agents WITH (about = k)",
        )
        .await;
    let lease = service.take_from("batches", 1, 5.0).await.remove(0);
    assert_eq!(lease["events"], json!([{ "n": 4 }, { "n": 6 }]));
    let at = service.sql(nulls).await;
    let all: Vec<Value> = at.iter().map(skipped).collect();
    assert_eq!(service.sql(&failed("batches")).await, all);
}
