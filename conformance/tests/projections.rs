//! What a projector does while the log is ahead of it: rebuilds, failures and reads at more
//! than one position.

use std::sync::Arc;

use serde_json::{Value, json};
use switchboard_conformance::{fresh_store, postgres};
use switchboard_dialect::parse;
use switchboard_store::{Error, Outcome, Store};

const EVENTS: &str = "
    CREATE EVENT job.done VERSION 1 (name TEXT, minutes TEXT);
    INSERT INTO job.done (name, minutes) VALUES ('a', '1'), ('b', '2'), ('a', '3');";

async fn log(database: &str) -> Store {
    let store = fresh_store(database).await.expect("a log");
    run(&store, EVENTS).await.expect("runs");
    store
}

/// The rows of the last of `sql`'s statements.
async fn run(store: &Store, sql: &str) -> Result<Value, Error> {
    let mut last = Value::Null;
    for statement in parse(sql).expect("parses") {
        if let Outcome::Rows { rows, .. } = store.execute("test", &statement).await? {
            let rows = rows.into_iter().map(|row| row.into_values().collect());
            last = Value::Array(rows.collect());
        }
    }
    Ok(last)
}

async fn catch_up(store: &Store) {
    while store.project().await.expect("moves on") {}
}

/// Why `sql` is refused while a projection rebuilds.
async fn waits(store: &Store, sql: &str) -> String {
    match run(store, sql).await {
        Err(Error::Rebuilding(problem)) => problem.to_string(),
        other => panic!("{sql}: {other:?}"),
    }
}

#[tokio::test]
async fn a_projection_is_read_once_it_has_caught_up_with_its_definition() {
    let store = log("swb_projection_rebuild").await;
    let create = "CREATE PROJECTION jobs AS SELECT name, count(*) AS n FROM job.done GROUP BY name";
    run(&store, create).await.expect("creates");
    let read = "SELECT * FROM jobs";
    let problem = waits(&store, read).await;
    assert!(
        problem.contains("the projection `jobs` is rebuilding: it's at position 0 of 5"),
        "{problem}"
    );
    assert!(problem.contains("system.projections"), "{problem}");
    // More than a build reads at once.
    for _ in 0..5 {
        let rows = vec!["('c', '4')"; 50].join(", ");
        let insert = format!("INSERT INTO job.done (name, minutes) VALUES {rows}");
        run(&store, &insert).await.expect("inserts");
    }
    // It's behind the log now, but not behind its definition.
    assert!(store.project().await.expect("moves on"));
    let rows = run(&store, "SELECT name, n FROM jobs").await;
    assert_eq!(rows.expect("reads"), json!([["a", 2], ["b", 1], ["c", 97]]));
    catch_up(&store).await;

    run(
        &store,
        "ALTER PROJECTION jobs AS SELECT minutes, count(*) AS n FROM job.done GROUP BY minutes",
    )
    .await
    .expect("alters");
    assert!(store.project().await.expect("moves on"));
    let status = "SELECT version, status, position, lag FROM system.projections";
    let rebuilding = run(&store, status).await.expect("reads");
    assert_eq!(rebuilding, json!([[2, "rebuilding", 102, 154]]));
    let problem = waits(&store, read).await;
    assert!(problem.contains("it's at position 102 of 256"), "{problem}");
    // The log can say what the rows were, by the new query.
    let before = run(&store, "SELECT minutes, n FROM jobs AS OF POSITION 5").await;
    let before = before.expect("reads");
    assert_eq!(before, json!([["1", 1], ["2", 1], ["3", 1]]));
    // It waits for the rebuild too, which is after the position it asks for.
    let read = "SELECT minutes, n FROM jobs WITH (MIN_POSITION = 5)";
    let after = json!([["1", 1], ["2", 1], ["3", 1], ["4", 250]]);
    assert_eq!(run(&store, read).await.expect("reads"), after);
    let running = run(&store, status).await.expect("reads");
    assert_eq!(running, json!([[2, "running", 256, 0]]));
}

#[tokio::test]
async fn a_projection_rebuilds_with_the_one_it_reads() {
    let store = log("swb_projection_rebuild_with").await;
    let query = "SELECT name, count(*) AS n FROM job.done GROUP BY name";
    let create = format!(
        "CREATE PROJECTION jobs AS {query};
         CREATE PROJECTION often AS SELECT name FROM jobs WHERE n > 1;
         CREATE PROJECTION others AS SELECT name FROM job.done"
    );
    run(&store, &create).await.expect("creates");
    catch_up(&store).await;
    let alter = query.replace("GROUP", "WHERE minutes <> '3' GROUP");
    run(&store, &format!("ALTER PROJECTION jobs AS {alter}"))
        .await
        .expect("alters");
    for (sql, name) in [
        ("SELECT * FROM often", "often"),
        (
            "SELECT o.name FROM others o JOIN jobs j ON o.name = j.name",
            "jobs",
        ),
    ] {
        let problem = waits(&store, sql).await;
        assert!(
            problem.contains(&format!("`{name}` is rebuilding")),
            "{problem}"
        );
    }
    let others = run(&store, "SELECT count(*) AS n FROM others").await;
    assert_eq!(others.expect("reads"), json!([[3]]));
    catch_up(&store).await;
    let often = run(&store, "SELECT name FROM often").await;
    assert_eq!(often.expect("reads"), json!([]));
}

#[tokio::test]
async fn an_event_the_query_fails_on_stops_the_projection() {
    let store = log("swb_projection_stops").await;
    let query = "SELECT name, sum(minutes::INT) AS total FROM job.done GROUP BY name";
    run(&store, &format!("CREATE PROJECTION totals AS {query}"))
        .await
        .expect("creates");
    let bad = "INSERT INTO job.done (name, minutes) VALUES ('a', '5'), ('b', 'long'), ('a', '7')";
    run(&store, bad).await.expect("inserts");
    catch_up(&store).await;
    let status = "SELECT position, lag, status, error FROM system.projections";
    let stopped = run(&store, status).await.expect("reads");
    let error = "at the event 7: invalid input syntax for type integer: \"long\"";
    assert_eq!(stopped, json!([[6, 2, "stopped", error]]));
    // It still has everything before that.
    let rows = run(&store, "SELECT name, total FROM totals").await;
    assert_eq!(rows.expect("reads"), json!([["a", 9], ["b", 2]]));
    let waited = run(&store, "SELECT * FROM totals WITH (MIN_POSITION = 8)").await;
    let Err(Error::Rejected(problem)) = waited else {
        panic!("{waited:?}");
    };
    assert!(problem.message.contains("`totals` stopped: at the event 7"));

    let fixed = query.replace("GROUP", "WHERE minutes <> 'long' GROUP");
    run(&store, &format!("ALTER PROJECTION totals AS {fixed}"))
        .await
        .expect("alters");
    catch_up(&store).await;
    let running = run(&store, status).await.expect("reads");
    assert_eq!(running, json!([[9, 0, "running", null]]));
    let rows = run(&store, "SELECT name, total FROM totals").await;
    assert_eq!(rows.expect("reads"), json!([["a", 16], ["b", 2]]));
}

#[tokio::test]
async fn one_query_reads_everything_at_one_position() {
    let store = log("swb_projection_positions").await;
    let count = "SELECT count(*) AS n FROM job.done";
    run(&store, &format!("CREATE PROJECTION ahead AS {count}"))
        .await
        .expect("creates");
    run(&store, &format!("CREATE PROJECTION behind AS {count}"))
        .await
        .expect("creates");
    catch_up(&store).await;
    let insert = "INSERT INTO job.done (name) VALUES ('d')";
    run(&store, insert).await.expect("inserts");
    // Moves only this one on.
    let ahead = run(&store, "SELECT n FROM ahead WITH (MIN_POSITION = 7)").await;
    assert_eq!(ahead.expect("reads"), json!([[4]]));
    let both = "SELECT a.n, b.n AS m FROM ahead a JOIN behind b ON a.n = b.n";
    assert_eq!(run(&store, both).await.expect("reads"), json!([[3, 3]]));
    let events = "SELECT count(*) AS n FROM job.done e JOIN behind b ON e.name <> '' = (b.n > 0)";
    let events = run(&store, events).await.expect("reads");
    assert_eq!(events, json!([[3]]));
}

#[tokio::test]
async fn a_new_event_type_leaves_a_projection_where_it_is() {
    let store = log("swb_projection_types").await;
    run(
        &store,
        "CREATE PROJECTION jobs AS SELECT _event, name FROM job.*",
    )
    .await
    .expect("creates");
    catch_up(&store).await;
    run(&store, "CREATE EVENT job.failed VERSION 1 (name TEXT)")
        .await
        .expect("creates");
    let status = run(&store, "SELECT position, status FROM system.projections").await;
    assert_eq!(status.expect("reads"), json!([[5, "running"]]));
    run(&store, "INSERT INTO job.failed (name) VALUES ('z')")
        .await
        .expect("inserts");
    catch_up(&store).await;
    let rows = run(&store, "SELECT name FROM jobs WHERE _event = 'job.failed'").await;
    assert_eq!(rows.expect("reads"), json!([["z"]]));
}

#[tokio::test]
async fn projectors_can_share_the_work() {
    let store = Arc::new(log("swb_projection_shared").await);
    run(
        &store,
        "CREATE PROJECTION jobs AS SELECT name, count(*) AS n FROM job.done GROUP BY name",
    )
    .await
    .expect("creates");
    let projectors: Vec<_> = (0..4)
        .map(|_| {
            let store = store.clone();
            tokio::spawn(async move {
                for _ in 0..20 {
                    store.project().await.expect("moves on");
                }
            })
        })
        .collect();
    for n in 0..30 {
        let insert = format!("INSERT INTO job.done (name) VALUES ('{}')", n % 3);
        run(&store, &insert).await.expect("inserts");
    }
    for projector in projectors {
        projector.await.expect("ends");
    }
    let rows = run(&store, "SELECT name, n FROM jobs WITH (MIN_POSITION = 35)").await;
    let expected = json!([["a", 2], ["b", 1], ["0", 10], ["1", 10], ["2", 10]]);
    assert_eq!(rows.expect("reads"), expected);
}

#[tokio::test]
async fn the_projector_follows_the_log_and_other_processes() {
    let store = Arc::new(log("swb_projection_loop").await);
    let create = "CREATE PROJECTION jobs AS SELECT count(*) AS n FROM job.done";
    run(&store, create).await.expect("creates");
    let projector = tokio::spawn(switchboard_server::project(store.clone()));
    let reaches = async |n: i64| {
        let reached = async {
            // It's refused until the first build is there.
            while run(&store, "SELECT n FROM jobs").await.ok() != Some(json!([[n]])) {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(10), reached)
            .await
            .expect("catches up");
    };
    reaches(3).await;
    run(&store, "INSERT INTO job.done (name) VALUES ('d')")
        .await
        .expect("inserts");
    reaches(4).await;
    // One that this store doesn't hear about.
    let url = postgres().await.expect("started");
    let mut config: tokio_postgres::Config = url.parse().expect("a URL");
    config.dbname("swb_projection_loop");
    let other = Store::connect(config).await.expect("connects");
    run(&other, "INSERT INTO job.done (name) VALUES ('e')")
        .await
        .expect("inserts");
    reaches(5).await;
    projector.abort();
}

#[tokio::test]
async fn an_event_that_cant_be_upcast_stops_the_projection() {
    let store = log("swb_projection_upcast").await;
    let bad = "INSERT INTO job.done (name, minutes) VALUES ('a', 'long'), ('b', '4')";
    run(&store, bad).await.expect("inserts");
    let version = "ALTER EVENT job.done ADD VERSION 2 (name TEXT, minutes INT NOT NULL)
         UPCAST FROM 1 AS SELECT name, minutes::INT AS minutes";
    run(&store, version).await.expect("alters");
    let named = "SELECT name, count(*) AS n FROM job.done GROUP BY name";
    let query = "SELECT name, sum(minutes) AS total FROM job.done GROUP BY name";
    let defined =
        format!("CREATE PROJECTION names AS {named}; CREATE PROJECTION totals AS {query}");
    run(&store, &defined).await.expect("creates");
    catch_up(&store).await;
    let status = "SELECT name, position, status, error FROM system.projections ORDER BY name";
    let error = "at the event 5: `job.done` version 1 can't be upcast to version 2 at the event 5: \
                 invalid input syntax for type integer: \"long\"";
    // The other doesn't use the column.
    let stopped = json!([
        ["names", 9, "running", null],
        ["totals", 4, "stopped", error]
    ]);
    assert_eq!(run(&store, status).await.expect("reads"), stopped);
    // It never caught up with its definition, so there's nothing to read.
    let read = run(&store, "SELECT * FROM totals").await;
    let Err(Error::Rejected(problem)) = read else {
        panic!("{read:?}");
    };
    assert!(problem.message.contains("`totals` stopped: at the event 5"));
    let fixed = query.replace("job.done", "job.done@1 WHERE minutes <> 'long'");
    let fixed = fixed.replace("(minutes)", "(minutes::INT)");
    run(&store, &format!("ALTER PROJECTION totals AS {fixed}"))
        .await
        .expect("alters");
    catch_up(&store).await;
    let rows = run(&store, "SELECT name, total FROM totals").await;
    assert_eq!(rows.expect("reads"), json!([["a", 4], ["b", 6]]));
}

#[tokio::test]
async fn a_join_reads_a_column_that_has_another_type_on_the_other_side() {
    let database = "swb_projection_join";
    let store = log(database).await;
    let tables = "CREATE EVENT job.tagged VERSION 1 (name TEXT, minutes TEXT[]);
        CREATE PROJECTION tagged AS SELECT l.minutes AS minutes, r.minutes AS tags
          FROM job.done l LEFT JOIN job.tagged r ON l.name = r.name WHERE r.minutes IS NOT NULL;
        INSERT INTO job.tagged (name, minutes) VALUES ('b', ARRAY['long'])";
    run(&store, tables).await.expect("runs");
    catch_up(&store).await;
    // With its statistics, Postgres checks the condition on `minutes` first, on every row.
    let url = postgres().await.expect("starts");
    let mut config: tokio_postgres::Config = url.parse().expect("a URL");
    let connected = config.dbname(database).connect(tokio_postgres::NoTls).await;
    let (admin, connection) = connected.expect("connects");
    tokio::spawn(connection);
    let analyze = admin.batch_execute("ANALYZE projection_rows").await;
    analyze.expect("analyzes");
    let more = "INSERT INTO job.done (name, minutes) VALUES ('b', '4')";
    run(&store, more).await.expect("inserts");
    catch_up(&store).await;
    let status = "SELECT status, error FROM system.projections";
    let running = run(&store, status).await.expect("reads");
    assert_eq!(running, json!([["running", null]]));
    let rows = run(&store, "SELECT minutes, tags FROM tagged").await;
    let tagged = json!([["2", ["long"]], ["4", ["long"]]]);
    assert_eq!(rows.expect("reads"), tagged);
}
