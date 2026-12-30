//! What's recorded as `system.error` when something fails while the layer works by itself: each
//! source, once for each failure, and never because of another one.

use std::sync::Arc;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde_json::{Map, Value, json};
use switchboard_conformance::{fresh_log, open_store, postgres, serve};
use switchboard_mcp_events::{Config, Listeners};
use switchboard_server::sql;
use switchboard_store::{Batch, Lease, Outcome, Store};
use tokio_postgres::NoTls;

async fn run(log: &Listeners, text: &str) -> Vec<Map<String, Value>> {
    let outcomes = sql::run(log, "test", None, text).await;
    let outcomes = outcomes.unwrap_or_else(|failure| panic!("{text}: {failure}"));
    match outcomes.into_iter().last() {
        Some(Outcome::Rows { rows, .. }) => rows,
        _ => Vec::new(),
    }
}

/// `columns` of every failure so far.
async fn failures(log: &Listeners, columns: &str) -> Value {
    let select = format!("SELECT {columns} FROM system.error ORDER BY _position");
    let rows = run(log, &select).await.into_iter();
    rows.map(|row| Value::Array(row.into_values().collect()))
        .collect()
}

/// Waits for `columns` of the failures to be `expected`, and checks that no more come.
async fn eventually(log: &Listeners, columns: &str, expected: Value) {
    let give_up = Instant::now() + Duration::from_secs(20);
    while failures(log, columns).await != expected {
        let found = failures(log, columns).await;
        assert!(Instant::now() < give_up, "{found} isn't {expected}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(failures(log, columns).await, expected);
}

/// The log in `database`, as after a restart.
async fn restarted(database: &str, config: Config) -> Arc<Listeners> {
    let store = open_store(database).await.expect("the same log");
    Arc::new(Listeners::new(Arc::new(store), config))
}

async fn admin(database: &str) -> tokio_postgres::Client {
    let url = postgres().await.expect("started");
    let mut config: tokio_postgres::Config = url.parse().expect("a URL");
    let (client, connection) = config
        .dbname(database)
        .connect(NoTls)
        .await
        .expect("connects");
    tokio::spawn(connection);
    client
}

async fn catch_up(store: &Store) {
    while store.project().await.expect("moves on") {}
}

const JOBS: &str = "CREATE EVENT job.done VERSION 1 (name TEXT, minutes TEXT);
    INSERT INTO job.done (name, minutes) VALUES ('a', '1'), ('b', 'long');";

#[tokio::test]
async fn a_projection_that_stops_is_recorded_once_for_each_build() {
    let log = fresh_log("swb_failures_stop").await.expect("a log");
    let total = "SELECT sum(minutes::INT) AS total FROM job.done";
    run(&log, &format!("{JOBS} CREATE PROJECTION totals AS {total}")).await;
    catch_up(log.store()).await;
    catch_up(&open_store("swb_failures_stop").await.expect("the same log")).await;
    let columns = "kind, name, outcome, code, error, position, event";
    let error = "invalid input syntax for type integer: \"long\"";
    let stopped = json!([
        "projection",
        "totals",
        "stopped",
        "22P02",
        error,
        3,
        "job.done"
    ]);
    assert_eq!(failures(&log, columns).await, json!([stopped]));

    // Its next build fails too, and so does one that reads the failures.
    run(
        &log,
        &format!(
            "ALTER PROJECTION totals AS {total} WHERE name <> 'a';
             CREATE PROJECTION errors AS SELECT error::INT AS n FROM system.error"
        ),
    )
    .await;
    catch_up(log.store()).await;
    assert_eq!(failures(&log, columns).await, json!([stopped, stopped]));
    let status = "SELECT name, status FROM system.projections WHERE status = 'stopped'";
    assert_eq!(run(&log, status).await.len(), 2);
}

#[tokio::test]
async fn a_projection_that_stops_its_readers_is_one_failure() {
    let log = fresh_log("swb_failures_readers").await.expect("a log");
    run(
        &log,
        &format!(
            "{JOBS} CREATE PROJECTION jobs AS SELECT name, minutes::INT AS n FROM job.done;
             CREATE PROJECTION long AS SELECT name FROM jobs WHERE n > 5;
             CREATE PROJECTION names AS SELECT name FROM long"
        ),
    )
    .await;
    catch_up(log.store()).await;
    // One that's created now keeps a copy of `jobs`, which stops at the same event.
    let late = "CREATE PROJECTION late AS SELECT n FROM jobs";
    run(&log, late).await;
    catch_up(log.store()).await;
    let status = "SELECT name FROM system.projections WHERE status = 'stopped'";
    assert_eq!(run(&log, status).await.len(), 4);
    let only = json!([["jobs", "stopped", 3]]);
    assert_eq!(failures(&log, "name, outcome, position").await, only);
}

#[tokio::test]
async fn a_projection_that_postgres_fails_on_is_recorded_once_and_holds_up_no_other() {
    let database = "swb_failures_stuck";
    let log = fresh_log(database).await.expect("a log");
    run(
        &log,
        &format!(
            "{JOBS} CREATE PROJECTION a AS SELECT name FROM job.done;
             CREATE PROJECTION b AS SELECT count(*) AS n FROM job.done;
             CREATE PROJECTION reads_a AS SELECT name FROM a"
        ),
    )
    .await;
    let admin = admin(database).await;
    admin
        .batch_execute(
            "CREATE FUNCTION fail() RETURNS trigger LANGUAGE plpgsql AS
               $$ BEGIN
                 IF EXISTS (SELECT FROM projection_builds WHERE team = new.id AND projection = 'a')
                 THEN RAISE EXCEPTION 'the disk is on fire' USING ERRCODE = '58030';
                 END IF;
                 RETURN new;
               END $$;
             CREATE TRIGGER fail BEFORE UPDATE ON projection_teams FOR EACH ROW
               EXECUTE FUNCTION fail()",
        )
        .await
        .expect("breaks");
    let restarted = open_store(database).await.expect("the same log");
    for store in [log.store(), &restarted] {
        for _ in 0..3 {
            catch_up(store).await;
        }
    }
    let stuck = json!([[
        "projection",
        "a",
        "retrying",
        "58030",
        "Postgres: the disk is on fire"
    ]]);
    let columns = "kind, name, outcome, code, error";
    assert_eq!(failures(&log, columns).await, stuck);
    let counted = run(&log, "SELECT n FROM b").await;
    assert_eq!(counted[0]["n"], 2);

    admin
        .batch_execute("DROP TRIGGER fail ON projection_teams")
        .await
        .expect("mends");
    catch_up(log.store()).await;
    assert_eq!(run(&log, "SELECT name FROM a").await.len(), 2);
    assert_eq!(run(&log, "SELECT name FROM reads_a").await.len(), 2);
    assert_eq!(failures(&log, columns).await, stuck);
}

async fn take(log: &Listeners, subscription: &str, lasts: Duration) -> Lease {
    let taken = log.store().take("w", subscription, 1, lasts).await;
    taken.expect("takes").remove(0)
}

const LONG: Duration = Duration::from_secs(60);

#[tokio::test]
async fn each_failed_delivery_is_recorded() {
    let log = fresh_log("swb_failures_delivery").await.expect("a log");
    run(
        &log,
        &format!(
            "{JOBS} CREATE TARGET TYPE t VERSION 1; CREATE TARGET pool TYPE t;
             CREATE SUBSCRIPTION s AS SELECT * FROM job.done PARTITION BY name
               MAX ATTEMPTS 2 RETRY AFTER 0 SECONDS DELIVER TO pool;
             INSERT INTO job.done (name) VALUES ('c');"
        ),
    )
    .await;
    take(&log, "s", Duration::ZERO).await;
    log.store().expire().await.expect("expires");
    // Letting go of one isn't a failure.
    let lease = take(&log, "s", LONG).await;
    let released = log.store().release(&lease.id, None).await;
    released.expect("releases");
    let lease = take(&log, "s", LONG).await;
    let released = log.store().release(&lease.id, Some("no such\0 file")).await;
    released.expect("releases");
    let columns = "kind, name, outcome, code, error, position, event, key, positions, attempts, parked, _appended_by";
    assert_eq!(
        failures(&log, columns).await,
        json!([
            [
                "subscription",
                "s",
                "delivery_failed",
                "SB001",
                "the lease ran out",
                7,
                "job.done",
                "c",
                [7],
                1,
                false,
                "switchboard"
            ],
            [
                "subscription",
                "s",
                "delivery_failed",
                "38000",
                "no such file",
                7,
                "job.done",
                "c",
                [7],
                2,
                true,
                "switchboard"
            ],
        ])
    );
}

#[tokio::test]
async fn an_event_skipped_in_a_call_is_recorded_if_the_call_commits() {
    let log = fresh_log("swb_failures_call").await.expect("a log");
    run(
        &log,
        &format!(
            "{JOBS} CREATE TARGET TYPE t VERSION 1; CREATE TARGET pool TYPE t;
             CREATE PROJECTION totals AS SELECT sum(minutes::INT) AS total FROM job.done;
             CREATE SUBSCRIPTION casts AS SELECT * FROM job.done WHERE minutes::INT > 0
               DELIVER TO pool"
        ),
    )
    .await;
    catch_up(log.store()).await;
    let columns = "name, outcome";
    let stopped = json!(["totals", "stopped"]);
    assert_eq!(failures(&log, columns).await, json!([stopped]));

    // The call reads the subscription up to its own event. Undoing that leaves it to be read.
    let call = "INSERT INTO job.done (minutes) VALUES ('longer'); SELECT key FROM system.keys;";
    let undone = sql::run(&log, "test", None, &format!("{call} DROP EVENT no.such")).await;
    undone.expect_err("fails");
    assert_eq!(failures(&log, columns).await, json!([stopped]));

    run(&log, call).await;
    let skipped = json!(["casts", "event_skipped"]);
    assert_eq!(failures(&log, columns).await, json!([stopped, skipped]));
}

#[tokio::test]
async fn a_failed_delivery_of_a_failure_isnt_recorded() {
    let log = fresh_log("swb_failures_loop").await.expect("a log");
    run(
        &log,
        &format!(
            "{JOBS} CREATE TARGET TYPE t VERSION 1; CREATE TARGET pool TYPE t;
             CREATE SUBSCRIPTION casts AS SELECT * FROM job.done WHERE minutes::INT > 0
               DELIVER TO pool;
             CREATE SUBSCRIPTION both AS SELECT * FROM log WHERE _event <> 'job.failed'
               COALESCE AFTER 0 SECONDS MAX ATTEMPTS 1 DELIVER TO pool;
             INSERT INTO job.done (minutes) VALUES ('long');
             SELECT key FROM system.keys;"
        ),
    )
    .await;
    // It gets the event and its failure at once.
    let lease = take(&log, "both", LONG).await;
    assert!(lease.positions.len() > 1);
    let released = log.store().release(&lease.id, Some("no")).await;
    released.expect("releases");
    let parked = run(
        &log,
        "SELECT status FROM system.keys WHERE status = 'parked'",
    )
    .await;
    assert_eq!(parked.len(), 1);
    let only = json!([["casts", "event_skipped"]]);
    assert_eq!(failures(&log, "name, outcome").await, only);
}

const LISTENING: &str = "SELECT event FROM system.mcp_servers WHERE status = 'listening'";

async fn until(log: &Listeners, select: &str, count: usize) {
    let give_up = Instant::now() + Duration::from_secs(20);
    while run(log, select).await.len() != count {
        assert!(Instant::now() < give_up, "{select}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn a_server_that_cant_be_reached_is_recorded_once_for_each_outage() {
    let upstream = fresh_log("swb_failures_upstream").await.expect("a log");
    let events = "CREATE EVENT a.b VERSION 1 (n INT); CREATE EVENT a.c VERSION 1 (n INT)";
    run(&upstream, events).await;
    let (url, server) = serve(upstream.clone(), 0, Vec::new()).await;
    let port = url.split([':', '/']).nth(4).expect("a port");
    let port = port.parse().expect("a number");
    let database = "swb_failures_outage";
    let log = fresh_log(database).await.expect("a log");
    let attach = format!("ATTACH MCP SERVER up URL '{url}' LISTEN a.b, a.c");
    run(&log, &attach).await;
    let listening = tokio::spawn(log.clone().run());
    until(&log, LISTENING, 2).await;

    // Both listeners lose it.
    drop(server);
    until(&log, LISTENING, 0).await;
    let columns = "kind, name, outcome";
    let down = json!(["mcp_server", "up", "retrying"]);
    eventually(&log, columns, json!([down])).await;
    let code = &failures(&log, "code").await[0][0];
    assert!(["08001", "08006"].contains(&code.as_str().expect("a code")));

    // After a restart, it's the same outage.
    listening.abort();
    let log = restarted(database, Config::default()).await;
    let _listening = tokio::spawn(log.clone().run());
    eventually(&log, columns, json!([down])).await;

    // Once both have moved on, the next one is another.
    let server = serve(upstream.clone(), port, Vec::new()).await;
    until(&log, LISTENING, 2).await;
    let more = "INSERT INTO a.b (n) VALUES (1); INSERT INTO a.c (n) VALUES (1)";
    run(&upstream, more).await;
    until(&log, "SELECT n FROM up.a.*", 2).await;
    drop(server);
    until(&log, LISTENING, 0).await;
    eventually(&log, columns, json!([down, down])).await;
}

#[tokio::test]
async fn a_listener_that_stops_is_recorded_once() {
    let upstream = fresh_log("swb_failures_dropped").await.expect("a log");
    run(&upstream, "CREATE EVENT a.b VERSION 1 (n INT)").await;
    let (url, _server) = serve(upstream.clone(), 0, Vec::new()).await;
    let database = "swb_failures_stopped";
    let log = fresh_log(database).await.expect("a log");
    run(&log, &format!("ATTACH MCP SERVER up URL '{url}'")).await;
    run(&upstream, "DROP EVENT a.b").await;
    let columns = "kind, name, outcome, code, event";
    let stopped = json!([["mcp_server", "up", "stopped", "42704", "up.a.b"]]);
    let listening = tokio::spawn(log.clone().run());
    eventually(&log, columns, stopped.clone()).await;
    listening.abort();
    let log = restarted(database, Config::default()).await;
    let _listening = tokio::spawn(log.clone().run());
    eventually(&log, columns, stopped).await;
}

#[tokio::test]
async fn a_gap_is_recorded_once() {
    let upstream = fresh_log("swb_failures_gap_upstream").await.expect("a log");
    run(&upstream, "CREATE EVENT a.b VERSION 1 (n INT)").await;
    let (url, _server) = serve(upstream, 0, Vec::new()).await;
    let log = fresh_log("swb_failures_gap").await.expect("a log");
    run(&log, &format!("ATTACH MCP SERVER up URL '{url}'")).await;
    let mut listener = log.store().listeners().await.expect("read").remove(0);
    listener.cursor = Some("1".to_owned());
    let batch = |cursor: &str| Batch {
        cursor: Some(Some(cursor.to_owned())),
        gap: true,
        ..Batch::default()
    };
    // The server sends the first one again.
    for cursor in ["5", "5", "9"] {
        let received = log.store().receive(&listener, batch(cursor)).await;
        assert!(received.expect("stored"));
    }
    let missed = json!(["mcp_server", "up", "events_missed", "SB002", "up.a.b"]);
    let columns = "kind, name, outcome, code, event";
    assert_eq!(failures(&log, columns).await, json!([missed, missed]));
}

#[tokio::test]
async fn a_refresh_that_fails_is_recorded_once() {
    let upstream = fresh_log("swb_failures_renamed").await.expect("a log");
    let events = "CREATE EVENT a.b VERSION 1 (n INT); CREATE EVENT a.c VERSION 1 (n INT)";
    run(&upstream, events).await;
    let (url, _server) = serve(upstream.clone(), 0, Vec::new()).await;
    let database = "swb_failures_refresh";
    let log = fresh_log(database).await.expect("a log");
    let config = Config {
        refresh_every: Duration::from_millis(100),
        ..Config::default()
    };
    let attach = format!("ATTACH MCP SERVER up URL '{url}' LISTEN a.b, a.c AUTO REFRESH ON");
    run(&log, &attach).await;
    let log = restarted(database, config).await;
    let _listening = tokio::spawn(log.clone().run());
    until(&log, LISTENING, 2).await;
    run(&upstream, "DROP EVENT a.c").await;
    let refused = "SELECT name FROM system.error WHERE outcome = 'refresh_failed'";
    until(&log, refused, 1).await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let failed = "SELECT name, code, error FROM system.error WHERE outcome = 'refresh_failed'";
    let failed = run(&log, failed).await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["code"], "42704");
}

#[tokio::test]
async fn a_loop_that_loses_postgres_is_recorded_once_its_back() {
    let database = "swb_failures_loops";
    let log = fresh_log(database).await.expect("a log");
    let store = log.store().clone();
    let admin = admin("postgres").await;
    let allow = async |allowed: bool| {
        let sql = format!("ALTER DATABASE {database} ALLOW_CONNECTIONS {allowed}");
        admin.batch_execute(&sql).await.expect("alters");
    };
    allow(false).await;
    let kill = "SELECT pg_terminate_backend(pid, 5000) FROM pg_stat_activity WHERE datname = $1";
    admin.query(kill, &[&database]).await.expect("runs");
    // Only now, as a connection that's still opening would outlive that, and they'd share it.
    tokio::spawn(switchboard_server::expire_leases(store.clone()));
    tokio::spawn(switchboard_server::tick(store.clone()));
    tokio::spawn(switchboard_server::project(store.clone()));
    // Long enough for a few rounds.
    tokio::time::sleep(Duration::from_millis(3500)).await;
    allow(true).await;
    let give_up = Instant::now() + Duration::from_secs(20);
    while failures(&log, "name").await.as_array().map(Vec::len) != Some(3) {
        assert!(Instant::now() < give_up);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let rows = run(&log, "SELECT * FROM system.error ORDER BY name").await;
    let names: Vec<_> = rows.iter().map(|row| &row["name"]).collect();
    assert_eq!(names, ["cron", "leases", "projections"]);
    for row in &rows {
        assert_eq!(
            (&row["kind"], &row["outcome"]),
            (&json!("service"), &json!("retrying"))
        );
        let at = |column: &str| row[column].as_str().and_then(|at| at.parse().ok());
        let (failed, recorded): (Option<Timestamp>, Option<Timestamp>) =
            (at("_occurred_at"), at("_recorded_at"));
        let after = recorded
            .expect("a time")
            .duration_since(failed.expect("a time"));
        assert!(after.as_secs() >= 2, "{row:?}");
    }
    assert_eq!(
        failures(&log, "name").await.as_array().map(Vec::len),
        Some(3)
    );
}
