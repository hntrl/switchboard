//! One Switchboard attached to another, over HTTP: the listeners against the read-only
//! surface.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use switchboard_conformance::{fresh_log, serve};
use switchboard_mcp_events::Listeners;
use switchboard_server::sql;
use switchboard_store::{Arrival, Batch, Outcome, Skipped};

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

#[tokio::test]
async fn a_batch_is_stored_without_the_events_that_cant_be() {
    let upstream = log("swb_skip_upstream").await;
    run(&upstream, "CREATE EVENT a.b VERSION 1 (n INT)").await;
    let (url, _server) = serve(upstream, 0, Vec::new()).await;
    let log = log("swb_skip_log").await;
    run(
        &log,
        &format!("ATTACH MCP SERVER up URL '{url}' LISTEN a.b"),
    )
    .await;
    let listener = log.store().listeners().await.expect("listeners").remove(0);

    let arrival = |id: &str, n: Value| {
        let data = json!({ "n": n }).as_object().expect("an object").clone();
        Ok(Arrival {
            id: id.to_owned(),
            occurred_at: None,
            data,
        })
    };
    // An index can't hold an id this long, which only Postgres knows.
    let hash = |n: u32| {
        let mut hasher = DefaultHasher::new();
        n.hash(&mut hasher);
        format!("{:016x}", hasher.finish())
    };
    let long: String = (0..1000).map(hash).collect();
    let unreadable = Skipped {
        id: None,
        reason: "it's malformed".to_owned(),
    };
    let batch = Batch {
        events: vec![
            arrival("1", json!(1)),
            Err(unreadable),
            arrival("2", json!("two")),
            arrival(&long, json!(3)),
            arrival("4", json!(4)),
        ],
        cursor: Some(Some("c4".to_owned())),
        gap: false,
    };
    let stored = log.store().receive(&listener, batch).await;
    assert!(stored.expect("stored"));
    eventually(
        &log,
        "SELECT n FROM up.a.b ORDER BY _position",
        &[json!(1), json!(4)],
    )
    .await;
    let row = run(&log, "SELECT * FROM system.mcp_servers")
        .await
        .remove(0);
    assert_eq!(
        (&row["cursor"], &row["skipped_id"]),
        (&json!("c4"), &json!(long))
    );
    let reason = row["skip_reason"].as_str().expect("a reason");
    assert!(reason.starts_with("index row"), "{reason}");
    assert!(!row["last_skip"].is_null());
}
