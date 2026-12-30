//! A listener whose MCP server delivers by webhook, with a stand-in for the server.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use aws_lc_rs::hmac;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::Json;
use axum::routing::post;
use axum::{Router, body};
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use serde_json::{Map, Value, json};
use switchboard_conformance::fresh_store;
use switchboard_mcp_events::{Config, Listeners};
use switchboard_server::sql;
use switchboard_store::Outcome;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

/// The `events/subscribe` calls so far.
type Subscribed = Arc<Mutex<Vec<Value>>>;

async fn upstream(State(subscribed): State<Subscribed>, Json(request): Json<Value>) -> Json<Value> {
    let mut result = match request["method"].as_str() {
        Some("server/discover") => json!({
            "capabilities": { "extensions": { "io.modelcontextprotocol/events": {} } },
        }),
        Some("events/list") => json!({ "events": [{
            "name": "pr.opened",
            "delivery": ["webhook"],
            "inputSchema": { "type": "object" },
            "payloadSchema": { "properties": { "n": { "type": "integer" } } },
        }] }),
        Some("events/subscribe") => {
            let mut subscribed = subscribed.lock().expect("unpoisoned");
            subscribed.push(request["params"].clone());
            let cursor = request["params"]["cursor"].as_str().unwrap_or("start");
            json!({ "id": "sub_1", "refreshBefore": null, "cursor": cursor, "truncated": false })
        }
        method => panic!("{method:?}"),
    };
    result["resultType"] = "complete".into();
    Json(json!({ "jsonrpc": "2.0", "id": request["id"], "result": result }))
}

struct Service {
    log: Arc<Listeners>,
    router: Router,
}

impl Service {
    async fn deliver(&self, key: &hmac::Key, body: Value) -> (StatusCode, Value) {
        let body = body.to_string();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let now = now.expect("after 1970").as_secs();
        let tag = hmac::sign(key, format!("msg_1.{now}.{body}").as_bytes());
        let request = Request::post("/webhooks/mcp")
            .header("webhook-id", "msg_1")
            .header("webhook-timestamp", now)
            .header(
                "webhook-signature",
                format!("v1,{}", BASE64_STANDARD.encode(tag)),
            )
            .header("x-mcp-subscription-id", "sub_1")
            .body(body::Body::from(body))
            .expect("valid");
        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .expect("infallible");
        let status = response.status();
        let body = body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("a body");
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    async fn rows(&self, select: &str) -> Vec<Map<String, Value>> {
        let outcomes = sql::run(&self.log, "test", None, select)
            .await
            .expect(select);
        match outcomes.into_iter().last() {
            Some(Outcome::Rows { rows, .. }) => rows,
            _ => Vec::new(),
        }
    }

    async fn status(&self, expected: &str) -> Map<String, Value> {
        for _ in 0..200 {
            let row = self
                .rows("SELECT * FROM system.mcp_servers")
                .await
                .remove(0);
            if row["status"] == expected {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("never {expected}");
    }
}

#[tokio::test]
async fn deliveries_are_checked_and_stored() {
    let subscribed = Subscribed::default();
    let app = Router::new()
        .route("/mcp", post(upstream))
        .with_state(subscribed.clone());
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let address = socket.local_addr().expect("an address");
    tokio::spawn(axum::serve(socket, app).into_future());

    let store = fresh_store("swb_webhook").await.expect("a fresh log");
    let config = Config {
        public_url: Some("https://switchboard.example/".to_owned()),
        ..Config::default()
    };
    let log = Arc::new(Listeners::new(Arc::new(store), config));
    let router = switchboard_server::router(
        log.clone(),
        Vec::new(),
        Vec::new(),
        CancellationToken::new(),
    );
    let service = Service { log, router };
    service
        .rows(&format!(
            "ATTACH MCP SERVER up URL 'http://{address}/mcp' TOKEN 'k3y'"
        ))
        .await;
    tokio::spawn(service.log.clone().run());
    service.status("listening").await;

    let delivery = subscribed.lock().expect("unpoisoned")[0]["delivery"].clone();
    assert_eq!(delivery["url"], "https://switchboard.example/webhooks/mcp");
    let secret = delivery["secret"]
        .as_str()
        .and_then(|s| s.strip_prefix("whsec_"));
    let secret = BASE64_STANDARD
        .decode(secret.expect("a secret"))
        .expect("base64");
    let key = hmac::Key::new(hmac::HMAC_SHA256, &secret);

    let verification = json!({ "type": "verification", "challenge": "c" });
    let answer = service.deliver(&key, verification.clone()).await;
    assert_eq!(answer, (StatusCode::OK, json!({ "challenge": "c" })));
    let forged = hmac::Key::new(hmac::HMAC_SHA256, b"guess");
    let answer = service.deliver(&forged, verification).await;
    assert_eq!(answer, (StatusCode::SERVICE_UNAVAILABLE, Value::Null));

    let event = |id: &str, n: Value, cursor: &str| {
        json!({
            "eventId": id, "name": "pr.opened", "timestamp": "2026-01-02T03:04:05Z",
            "data": { "n": n, "note": "a\0b" }, "cursor": cursor,
        })
    };
    // The server repeats a delivery that it thinks was lost.
    for _ in 0..2 {
        let answer = service.deliver(&key, event("e1", json!(1), "c1")).await;
        assert_eq!(answer.0, StatusCode::OK);
    }
    let rows = service
        .rows("SELECT _id, data FROM log WHERE _event = 'up.pr.opened'")
        .await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["data"], json!({ "n": 1, "note": "a\u{fffd}b" }));
    let gap = json!({ "type": "gap", "cursor": "c5" });
    assert_eq!(service.deliver(&key, gap).await.0, StatusCode::OK);
    let row = service.status("listening").await;
    assert_eq!(row["cursor"], "c5");
    assert!(!row["last_gap"].is_null());
    let missed = "SELECT event FROM system.error WHERE outcome = 'events_missed'";
    assert_eq!(service.rows(missed).await.len(), 1);

    // An event that breaks the server's own schema is passed over, and so is one with no id.
    let mut bad = event("e2", json!("two"), "c6");
    bad["data"]["echo"] = "Bearer k3y".into();
    for _ in 0..2 {
        let answer = service.deliver(&key, bad.clone()).await;
        assert_eq!(answer.0, StatusCode::OK);
    }
    let row = service.status("listening").await;
    assert_eq!(
        (&row["cursor"], &row["skipped_id"]),
        (&json!("c6"), &json!("e2"))
    );
    let reason = row["skip_reason"].as_str().expect("a reason");
    assert!(reason.starts_with("`n` is BIGINT"), "{reason}");
    let mut nameless = event("", json!(3), "c7");
    nameless["eventId"].take();
    assert_eq!(service.deliver(&key, nameless).await.0, StatusCode::OK);
    let row = service.status("listening").await;
    assert_eq!(
        (&row["cursor"], &row["skipped_id"]),
        (&json!("c7"), &Value::Null)
    );
    let skips = "SELECT event_id, payload FROM system.error WHERE outcome = 'event_skipped' ORDER BY _position";
    let skips = service.rows(skips).await;
    assert_eq!(skips.len(), 2);
    assert_eq!(skips[0]["event_id"], "e2");
    bad["data"]["note"] = "a\u{fffd}b".into();
    bad["data"]["echo"] = "Bearer <hidden>".into();
    assert_eq!(skips[0]["payload"], bad);
    assert_eq!(
        (&skips[1]["event_id"], &skips[1]["payload"]["data"]["n"]),
        (&Value::Null, &json!(3))
    );
    assert_eq!(
        service.deliver(&key, event("e3", json!(3), "c8")).await.0,
        StatusCode::OK
    );
    let stored = service.rows("SELECT n FROM up.pr.opened ORDER BY n").await;
    assert_eq!(json!(stored), json!([{ "n": 1 }, { "n": 3 }]));
}
