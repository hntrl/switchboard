//! What a call of several statements does as a whole.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use switchboard_conformance::fresh_log;
use switchboard_mcp_events::Listeners;
use switchboard_server::sql::{self, Failure};
use switchboard_store::Outcome;

/// The rows of each of `text`'s SELECTs.
async fn run(log: &Listeners, text: &str) -> Result<Vec<Value>, Failure> {
    let outcomes = sql::run(log, "test", None, text).await?;
    let rows = outcomes.into_iter().filter_map(|outcome| match outcome {
        Outcome::Rows { rows, .. } => {
            let rows = rows.into_iter().map(|row| row.into_values().collect());
            Some(Value::Array(rows.collect()))
        }
        _ => None,
    });
    Ok(rows.collect())
}

async fn log(database: &str) -> Arc<Listeners> {
    fresh_log(database).await.expect("a fresh log")
}

const DEFINED: &str = "
    CREATE EVENT job.done VERSION 1 (name TEXT NOT NULL);
    CREATE TARGET TYPE noted VERSION 1;
    CREATE TARGET notes TYPE noted;
    CREATE SUBSCRIPTION jobs AS SELECT * FROM job.done PARTITION BY name DELIVER TO notes;
    INSERT INTO job.done (_id, name) VALUES ('1', 'a'), ('2', 'b');";

#[tokio::test]
async fn a_call_that_fails_leaves_nothing() {
    let log = log("swb_calls_undone").await;
    let appended = log.store().appended();
    let freed = log.store().freed();
    let failing = format!(
        "{DEFINED}
         CREATE AGGREGATE last(e job.done) (STATE = TEXT, INIT = '', STEP = $$ e.name $$);
         CREATE PROJECTION names AS SELECT last(*) AS name FROM job.done;
         SELECT key FROM system.keys;
         INSERT INTO job.done (name) VALUES (NULL)"
    );
    let failure = run(&log, &failing).await.expect_err("NULL is refused");
    let said = failure.to_string();
    let ending = "statement 9 failed, so nothing in this call took effect";
    assert!(said.ends_with(ending), "{said}");
    assert!(!appended.has_changed().expect("open"));
    assert!(!freed.has_changed().expect("open"));

    let left = "SELECT _event FROM log; SELECT * FROM system.keys; SELECT * FROM system.events;
                SELECT * FROM system.projections; SELECT * FROM system.subscriptions";
    let left = run(&log, left).await.expect("reads");
    // The layer's own event types are always there.
    let own = left.iter().flat_map(|rows| rows.as_array().expect("rows"));
    let own = own.filter(|row| {
        !row[0]
            .as_str()
            .is_some_and(|name| name.starts_with("system."))
    });
    let own: Vec<&Value> = own.collect();
    assert!(own.is_empty(), "{own:?}");

    // The names are free, for definitions that differ, and so are the positions.
    let again = "CREATE EVENT job.done VERSION 1 (minutes INT);
                 INSERT INTO job.done (_id, minutes) VALUES ('1', 5);
                 SELECT _position, minutes FROM job.done";
    let again = run(&log, again).await.expect("runs");
    assert_eq!(again, [json!([[2, 5]])]);
}

#[tokio::test]
async fn a_statement_sees_what_the_ones_before_it_did() {
    let log = log("swb_calls_seen").await;
    let text = format!(
        "{DEFINED}
         SELECT name, _position FROM job.done;
         SELECT key, lag FROM system.keys WHERE subscription = 'jobs' ORDER BY key;
         INSERT INTO job.done (_id, name) VALUES ('1', 'a'), ('3', 'a');
         SELECT key, lag FROM system.keys WHERE subscription = 'jobs' ORDER BY key;
         SELECT count(*) AS n FROM job.done AS OF POSITION 6"
    );
    let rows = run(&log, &text).await.expect("runs");
    let expected = [
        json!([["a", 5], ["b", 6]]),
        json!([["a", 1], ["b", 1]]),
        json!([["a", 2], ["b", 1]]),
        json!([[2]]),
    ];
    assert_eq!(rows, expected);
}

#[tokio::test]
async fn a_call_that_writes_reads_projections_as_they_were() {
    let log = log("swb_calls_projections").await;
    let names = "CREATE PROJECTION names AS SELECT name FROM job.done";
    run(&log, &format!("{DEFINED} {names}"))
        .await
        .expect("runs");
    run(&log, "SELECT * FROM names WITH (MIN_POSITION = 7)")
        .await
        .expect("waits");

    let insert = "INSERT INTO job.done (_id, name) VALUES ('3', 'c')";
    let read = "SELECT name FROM names WITH (MIN_POSITION = 7)";
    let rows = run(&log, &format!("{insert}; {read}")).await;
    assert_eq!(rows.expect("runs"), [json!([["a"], ["b"]])]);

    // Position 9 is the call's own, so waiting for it can't end.
    let started = Instant::now();
    let insert = insert.replace("'3', 'c'", "'4', 'd'");
    let read = read.replace('7', "9");
    let refused = run(&log, &format!("{insert}; {read}")).await;
    let said = refused.expect_err("refused").to_string();
    assert!(said.contains("can't wait for 9"), "{said}");
    assert!(said.contains("in the next call"), "{said}");
    let created = "CREATE PROJECTION more AS SELECT name FROM job.done;
                   SELECT * FROM more WITH (MIN_POSITION = 8)";
    let said = run(&log, created).await.expect_err("refused").to_string();
    assert!(said.contains("can't wait for 8"), "{said}");
    assert!(started.elapsed() < Duration::from_secs(10));

    run(&log, &insert).await.expect("inserts");
    let rows = run(&log, &read).await.expect("waits");
    assert_eq!(rows, [json!([["a"], ["b"], ["c"], ["d"]])]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_that_only_reads_has_one_snapshot() {
    let log = log("swb_calls_snapshot").await;
    run(&log, DEFINED).await.expect("runs");
    let writer = tokio::spawn({
        let log = log.clone();
        async move {
            for _ in 0..200 {
                let insert = "INSERT INTO job.done (name) VALUES ('c')";
                run(&log, insert).await.expect("inserts");
            }
        }
    });
    let count = "SELECT count(*) AS n FROM job.done";
    while !writer.is_finished() {
        let counts = run(&log, &format!("{count}; {count}; {count}")).await;
        let counts = counts.expect("reads");
        assert!(counts.iter().all(|n| *n == counts[0]), "{counts:?}");
    }
    writer.await.expect("finished");
}
