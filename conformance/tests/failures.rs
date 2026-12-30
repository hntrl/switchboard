//! What's recorded as `system.error` when something fails while the layer works by itself: each
//! source, once for each failure, and never because of another one.

use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde_json::{Map, Value, json};
use switchboard_conformance::{fresh_log, open_store, postgres};
use switchboard_mcp_events::Listeners;
use switchboard_server::sql;
use switchboard_store::{Lease, Outcome, Store};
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
async fn a_projection_that_postgres_fails_on_is_recorded_once_and_holds_up_no_other() {
    let database = "swb_failures_stuck";
    let log = fresh_log(database).await.expect("a log");
    run(
        &log,
        &format!(
            "{JOBS} CREATE PROJECTION a AS SELECT name FROM job.done;
             CREATE PROJECTION b AS SELECT count(*) AS n FROM job.done"
        ),
    )
    .await;
    let admin = admin(database).await;
    admin
        .batch_execute(
            "CREATE FUNCTION fail() RETURNS trigger LANGUAGE plpgsql AS
               $$ BEGIN RAISE EXCEPTION 'the disk is on fire' USING ERRCODE = '58030'; END $$;
             CREATE TRIGGER fail BEFORE UPDATE ON projection_builds FOR EACH ROW
               WHEN (new.projection = 'a') EXECUTE FUNCTION fail()",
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
        .batch_execute("DROP TRIGGER fail ON projection_builds")
        .await
        .expect("mends");
    catch_up(log.store()).await;
    assert_eq!(run(&log, "SELECT name FROM a").await.len(), 2);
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

#[tokio::test]
async fn a_loop_that_loses_postgres_is_recorded_once_its_back() {
    let database = "swb_failures_loops";
    let log = fresh_log(database).await.expect("a log");
    let store = log.store().clone();
    tokio::spawn(switchboard_server::expire_leases(store.clone()));
    tokio::spawn(switchboard_server::tick(store.clone()));
    tokio::spawn(switchboard_server::project(store.clone()));
    let admin = admin("postgres").await;
    let allow = async |allowed: bool| {
        let sql = format!("ALTER DATABASE {database} ALLOW_CONNECTIONS {allowed}");
        admin.batch_execute(&sql).await.expect("alters");
    };
    allow(false).await;
    let kill = "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = $1";
    admin.query(kill, &[&database]).await.expect("runs");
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
