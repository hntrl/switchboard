//! The read-only MCP Events surface as an MCP client sees it. The MCP conformance suite covers
//! the protocol; this covers what the log makes of it.

use axum::Router;
use axum::body::{Body, BodyDataStream, to_bytes};
use axum::http::{Request, header};
use futures_util::StreamExt;
use serde_json::{Value, json};
use switchboard_conformance::fresh_log;
use switchboard_mcp_events::Listeners;
use switchboard_server::sql;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const SETUP: &str = "
    CREATE EVENT a.noted VERSION 1 (n INT NOT NULL, tag TEXT, body JSONB, wait INTERVAL) DESCRIPTION 'A note.';
    INSERT INTO a.noted (n, tag) VALUES (1, 'x'), (2, 'it''s'), (3, 'x');
";

struct Client {
    log: std::sync::Arc<Listeners>,
    server: Router,
    stopping: CancellationToken,
}

impl Client {
    async fn new(database: &str) -> Self {
        let log = fresh_log(database).await.expect("a fresh log");
        let stopping = CancellationToken::new();
        let server =
            switchboard_server::router(log.clone(), Vec::new(), Vec::new(), stopping.clone());
        let client = Self {
            log,
            server,
            stopping,
        };
        client.sql(SETUP).await;
        client
    }

    async fn sql(&self, text: &str) {
        sql::run(&self.log, "test", None, text).await.expect(text);
    }

    async fn send(&self, method: &str, mut params: Value) -> Body {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "1" },
            "io.modelcontextprotocol/clientCapabilities": {},
        });
        let mut request = Request::post("/mcp")
            .header(header::HOST, "localhost")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header("mcp-protocol-version", "2026-07-28")
            .header("mcp-method", method);
        if let Some(name) = params["name"].as_str() {
            request = request.header("mcp-name", name);
        }
        let body = json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params });
        let request = request.body(Body::from(body.to_string())).expect("valid");
        let response = self.server.clone().oneshot(request).await;
        response.expect("infallible").into_body()
    }

    async fn call(&self, method: &str, params: Value) -> Value {
        let body = to_bytes(self.send(method, params).await, usize::MAX).await;
        serde_json::from_slice(&body.expect("a body")).expect("JSON")
    }

    async fn stream(&self, params: Value) -> Messages {
        Messages(
            self.send("events/stream", params).await.into_data_stream(),
            String::new(),
        )
    }
}

struct Messages(BodyDataStream, String);

impl Messages {
    async fn next(&mut self) -> Value {
        loop {
            if let Some((event, rest)) = self.1.split_once("\n\n") {
                let data = event.lines().find_map(|line| line.strip_prefix("data:"));
                let message = data.and_then(|data| serde_json::from_str(data).ok());
                self.1 = rest.to_owned();
                match message {
                    Some(message) => return message,
                    None => continue,
                }
            }
            let chunk = self.0.next().await.expect("more").expect("a chunk");
            self.1.push_str(std::str::from_utf8(&chunk).expect("text"));
        }
    }
}

fn numbers(events: &Value) -> Vec<i64> {
    let events = events.as_array().expect("events").iter();
    events
        .filter_map(|event| event["data"]["n"].as_i64())
        .collect()
}

#[tokio::test]
async fn every_event_type_is_listed() {
    let client = Client::new("swb_surface_list").await;
    let listed = client.call("events/list", json!({})).await;
    let events = listed["result"]["events"]
        .as_array()
        .expect("events")
        .iter();
    let events: Vec<&Value> = events.collect();
    let named = |name: &str| events.iter().find(|event| event["name"] == name).copied();
    assert_eq!(
        named("a.noted"),
        Some(&json!({
            "name": "a.noted",
            "description": "A note.",
            "delivery": ["poll", "push"],
            "inputSchema": {
                "type": "object",
                "properties": {
                    "n": { "type": "integer" },
                    "tag": { "type": "string" },
                    "_where": {
                        "type": "string",
                        "description": "A condition over the columns, as after WHERE in the SQL dialect.",
                    },
                },
                "additionalProperties": false,
            },
            "payloadSchema": {
                "type": "object",
                "properties": {
                    "n": { "type": "integer" },
                    "tag": { "type": "string" },
                    "body": {},
                    "wait": { "type": "string" },
                },
                "required": ["n"],
            },
        }))
    );
    assert!(named("system.event.created").is_some());
}

#[tokio::test]
async fn a_poll_reads_after_its_cursor() {
    let client = Client::new("swb_surface_poll").await;
    let poll = async |params: Value| client.call("events/poll", params).await["result"].clone();

    // No cursor means from now.
    let now = poll(json!({ "name": "a.noted" })).await;
    assert_eq!((&now["events"], &now["cursor"]), (&json!([]), &json!("4")));

    let first = poll(json!({ "name": "a.noted", "cursor": "0", "maxEvents": 2 })).await;
    assert_eq!(numbers(&first["events"]), [1, 2]);
    assert_eq!(
        (&first["hasMore"], &first["cursor"]),
        (&json!(true), &json!("3"))
    );
    let rest = poll(json!({ "name": "a.noted", "cursor": "3" })).await;
    assert_eq!(numbers(&rest["events"]), [3]);
    assert_eq!(rest["hasMore"], false);

    let quoted = json!({ "name": "a.noted", "cursor": "0", "arguments": { "tag": "it's" } });
    assert_eq!(numbers(&poll(quoted).await["events"]), [2]);

    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let stale = poll(json!({ "name": "a.noted", "cursor": "0", "maxAgeMs": 10 })).await;
    assert_eq!(
        (&stale["events"], &stale["truncated"]),
        (&json!([]), &json!(true))
    );

    for (params, code) in [
        (json!({}), -32602),
        (json!({ "name": "a.missing" }), -32023),
        (json!({ "name": "a.noted", "cursor": "99" }), -32602),
        (
            json!({ "name": "a.noted", "arguments": { "body": 1 } }),
            -32602,
        ),
        (
            json!({ "name": "a.noted", "arguments": { "n": "x' OR 1=1" } }),
            -32602,
        ),
    ] {
        let refused = client.call("events/poll", params.clone()).await;
        assert_eq!(refused["error"]["code"], code, "{params}: {refused}");
    }
}

#[tokio::test]
async fn a_condition_filters_events() {
    let client = Client::new("swb_surface_where").await;
    let poll = async |arguments: Value| {
        let params = json!({ "name": "a.noted", "cursor": "0", "arguments": arguments });
        client.call("events/poll", params).await
    };
    for (arguments, expected) in [
        (json!({ "_where": "n > 1" }), vec![2, 3]),
        // The other arguments hold for each side of an OR.
        (json!({ "_where": "n = 2 OR n = 3", "tag": "x" }), vec![3]),
        (
            json!({ "_where": "tag LIKE 'it%' AND _position > 0" }),
            vec![2],
        ),
    ] {
        let read = poll(arguments.clone()).await;
        assert_eq!(
            numbers(&read["result"]["events"]),
            expected,
            "{arguments}: {read}"
        );
    }

    for (condition, message) in [
        (json!("nope = 1"), "nope"),
        (json!("n"), "condition"),
        (json!("n >"), "expected an expression"),
        (json!(""), "expected an expression"),
        (json!("n = 1 LIMIT 1"), "LIMIT"),
        (json!("n = 1) OR (n = 2"), ")"),
        (json!("n = 1; DROP EVENT a.noted"), ";"),
        (json!("tag::int = 1"), "integer"),
        (json!(1), "string"),
    ] {
        let refused = poll(json!({ "_where": condition })).await;
        assert_eq!(refused["error"]["code"], -32602, "{condition}: {refused}");
        let said = refused["error"]["message"].as_str().expect("a message");
        assert!(said.contains(message), "{condition}: {said}");
    }

    let params = json!({ "name": "a.noted", "arguments": { "_where": "n > 4" } });
    let mut stream = client.stream(params).await;
    stream.next().await;
    client.sql("INSERT INTO a.noted (n) VALUES (4), (5)").await;
    assert_eq!(stream.next().await["params"]["data"]["n"], 5);
}

#[tokio::test]
async fn a_stream_follows_the_log() {
    let client = Client::new("swb_surface_stream").await;
    let mut stream = client
        .stream(json!({ "name": "a.noted", "cursor": "2", "arguments": { "tag": "x" } }))
        .await;
    let active = stream.next().await;
    assert_eq!(active["method"], "notifications/events/active");
    assert_eq!(active["params"]["cursor"], "2");
    let meta = json!({ "io.modelcontextprotocol/subscriptionId": 7 });
    assert_eq!(active["params"]["_meta"], meta);
    assert_eq!(stream.next().await["params"]["data"]["n"], 3);
    client
        .sql("INSERT INTO a.noted (n, tag) VALUES (4, 'y'), (5, 'x')")
        .await;
    let event = stream.next().await["params"].clone();
    assert_eq!(
        (&event["data"]["n"], &event["cursor"]),
        (&json!(5), &json!("6"))
    );

    // More columns are no reason to stop. Fewer are.
    let more = "ALTER EVENT a.noted ADD VERSION 2 (n INT NOT NULL, tag TEXT, body JSONB, wait INTERVAL, more INT)";
    client
        .sql(&format!(
            "{more}; INSERT INTO a.noted (n, tag, more) VALUES (6, 'x', 1)"
        ))
        .await;
    assert_eq!(stream.next().await["params"]["data"]["more"], 1);
    let fewer = "ALTER EVENT a.noted ADD VERSION 3 (n INT NOT NULL) UPCAST FROM 2 AS SELECT n";
    client.sql(fewer).await;
    let ended = stream.next().await;
    assert_eq!(ended["method"], "notifications/events/terminated");
    assert_eq!(ended["params"]["error"]["data"]["reason"], "schema_changed");
    assert_eq!(stream.next().await["result"]["resultType"], "complete");

    let mut stream = client.stream(json!({ "name": "a.noted" })).await;
    stream.next().await;
    client.stopping.cancel();
    let result = stream.next().await["result"].clone();
    assert_eq!(result, json!({ "resultType": "complete", "_meta": meta }));
}
