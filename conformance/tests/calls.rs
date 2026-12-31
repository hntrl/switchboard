//! What a call of several statements does as a whole.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use switchboard_conformance::{fresh_log, postgres};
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
    assert!(started.elapsed() < Duration::from_secs(10));

    run(&log, &insert).await.expect("inserts");
    let rows = run(&log, &read).await.expect("waits");
    assert_eq!(rows, [json!([["a"], ["b"], ["c"], ["d"]])]);
}

#[tokio::test]
async fn a_call_cant_read_a_projection_it_rebuilds() {
    let log = log("swb_calls_rebuild").await;
    let made = "CREATE PROJECTION names AS SELECT name FROM job.done;
                CREATE PROJECTION loud AS SELECT name FROM names WHERE name <> 'z';
                CREATE PROJECTION done AS SELECT count(*) AS n FROM job.done";
    run(&log, &format!("{DEFINED} {made}")).await.expect("runs");
    let read = "SELECT name FROM loud";
    let rows = run(&log, &format!("{read} WITH (MIN_POSITION = 9)")).await;
    assert_eq!(rows.expect("waits"), [json!([["a"], ["b"]])]);
    let waited = run(&log, "SELECT n FROM done WITH (MIN_POSITION = 9)").await;
    assert_eq!(waited.expect("waits"), [json!([[2]])]);

    // `loud` is rebuilt with the one it reads.
    let alter = "ALTER PROJECTION names AS SELECT name FROM job.done WHERE name <> 'a'";
    let drop = "DROP PROJECTION loud; CREATE PROJECTION loud AS SELECT name FROM names";
    let started = Instant::now();
    for change in [alter, drop] {
        for read in [read, "SELECT name FROM loud WITH (MIN_POSITION = 9)"] {
            let refused = run(&log, &format!("{change}; {read}")).await;
            let said = refused.expect_err("refused").to_string();
            assert!(said.contains("`loud` can't be read in the call"), "{said}");
            assert!(said.contains("in the next call"), "{said}");
            // All of it was undone, so the rows are still there.
            let rows = run(&log, read).await.expect("reads");
            assert_eq!(rows, [json!([["a"], ["b"]])]);
        }
    }
    assert!(started.elapsed() < Duration::from_secs(10));
    let status = "SELECT name, version, status, position FROM system.projections";
    let status = run(&log, status).await.expect("reads");
    let running = |name| json!([name, 1, "running", 9]);
    assert_eq!(
        status,
        [json!([running("done"), running("loud"), running("names")])]
    );

    // The log has the call's events, and the others can still be read.
    let insert = "INSERT INTO job.done (name) VALUES ('c')";
    let rest = "SELECT name FROM loud AS OF POSITION 11; SELECT n FROM done";
    let rows = run(&log, &format!("{alter}; {insert}; {rest}")).await;
    assert_eq!(rows.expect("runs"), [json!([["b"], ["c"]]), json!([[2]])]);
    let rows = run(&log, &format!("{read} WITH (MIN_POSITION = 11)")).await;
    assert_eq!(rows.expect("waits"), [json!([["b"], ["c"]])]);
}

#[tokio::test]
async fn a_call_takes_projections_in_the_order_a_projector_does() {
    let database = "swb_calls_order";
    let log = log(database).await;
    let made = "CREATE PROJECTION a AS SELECT name FROM job.done;
                CREATE PROJECTION b AS SELECT name FROM job.done";
    run(&log, &format!("{DEFINED} {made}")).await.expect("runs");
    let read = |name| format!("SELECT count(*) AS n FROM {name} WITH (MIN_POSITION = 8)");

    // This does what a projector does to have one join another: it holds the first, then both.
    let mut config: tokio_postgres::Config =
        postgres().await.expect("started").parse().expect("a URL");
    let connected = config.dbname(database).connect(tokio_postgres::NoTls).await;
    let (mut projector, connection) = connected.expect("connects");
    tokio::spawn(connection);
    run(&log, &format!("{}; {}", read("a"), read("b")))
        .await
        .expect("waits");
    let holding = projector.transaction().await.expect("begins");
    let hold = "SELECT team.id FROM projection_teams AS team \
                JOIN projection_builds AS build ON build.team = team.id \
                WHERE build.projection = $1 FOR UPDATE OF team";
    holding.query_one(hold, &[&"a"]).await.expect("holds it");

    let call = tokio::spawn({
        let insert = "INSERT INTO job.done (name) VALUES ('c')";
        let text = format!("{insert}; {}; {}", read("b"), read("a"));
        async move { run(&log, &text).await }
    });
    let waiting = "SELECT EXISTS (SELECT 1 FROM pg_locks \
                   WHERE NOT granted AND transactionid = pg_current_xact_id()::xid)";
    while !holding
        .query_one(waiting, &[])
        .await
        .expect("reads")
        .get::<_, bool>(0)
    {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    holding
        .query_one(hold, &[&"b"])
        .await
        .expect("the call doesn't hold it");
    holding.commit().await.expect("commits");
    let rows = call.await.expect("ends").expect("runs");
    assert_eq!(rows, [json!([[2]]), json!([[2]])]);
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
