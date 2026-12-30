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

/// `store`'s log, as another process has it open.
async fn another(database: &str) -> Store {
    let url = postgres().await.expect("started");
    let mut config: tokio_postgres::Config = url.parse().expect("a URL");
    config.dbname(database);
    Store::connect(config).await.expect("connects")
}

/// What `sql` finds in the store's own tables.
async fn stored(database: &str, sql: &str) -> i64 {
    let url = postgres().await.expect("started");
    let mut config: tokio_postgres::Config = url.parse().expect("a URL");
    let connected = config.dbname(database).connect(tokio_postgres::NoTls).await;
    let (admin, connection) = connected.expect("connects");
    tokio::spawn(connection);
    admin.query_one(sql, &[]).await.expect("reads").get(0)
}

const COPIES: &str = "SELECT count(*) FROM projection_builds WHERE is_copy";
const TEAMS: &str = "SELECT count(*) FROM projection_teams";
const BUILDS_WITH_ROWS: &str = "SELECT count(DISTINCT build) FROM projection_rows";

/// Checks that the rows kept for each of `names` are what the log gives.
async fn agrees(store: &Store, names: &[&str]) {
    let head = run(store, "SELECT max(_position) AS head FROM log").await;
    let head = head.expect("reads")[0][0].clone();
    for name in names {
        let read = format!("SELECT * FROM {name}");
        let kept = run(store, &format!("{read} WITH (MIN_POSITION = {head})")).await;
        let log = run(store, &format!("{read} AS OF POSITION {head}")).await;
        assert_eq!(kept.expect("reads"), log.expect("reads"), "{name}");
    }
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
    let other = another("swb_projection_loop").await;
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

/// Each reads the ones before it: a chain, and a diamond.
const CHAIN: &str = "
    CREATE PROJECTION jobs AS SELECT name, count(*) AS n FROM job.done GROUP BY name;
    CREATE PROJECTION often AS SELECT name, n FROM jobs WHERE n > 1;
    CREATE PROJECTION both AS
      SELECT j.name, j.n, o.n AS often FROM jobs j LEFT JOIN often o ON j.name = o.name;";

#[tokio::test]
async fn a_projection_shares_its_rows_with_those_that_read_it() {
    let database = "swb_projection_rows_shared";
    let store = log(database).await;
    run(&store, CHAIN).await.expect("creates");
    // Each started with copies of what it reads, which hadn't got anywhere yet.
    catch_up(&store).await;
    assert_eq!(stored(database, COPIES).await, 0);
    assert_eq!(stored(database, TEAMS).await, 1);
    assert_eq!(stored(database, BUILDS_WITH_ROWS).await, 3);
    agrees(&store, &["jobs", "often", "both"]).await;

    // One that comes late starts with copies too, and the others don't wait for it.
    let rows = vec!["('c', '4')"; 250].join(", ");
    let insert = format!("INSERT INTO job.done (name, minutes) VALUES {rows}");
    run(&store, &insert).await.expect("inserts");
    catch_up(&store).await;
    let late = "CREATE PROJECTION late AS
        SELECT b.name, b.often, d.minutes FROM both b JOIN job.done d ON b.name = d.name
        WHERE d.minutes <> '4'";
    run(&store, late).await.expect("creates");
    assert_eq!(stored(database, COPIES).await, 3);
    let insert = "INSERT INTO job.done (name, minutes) VALUES ('b', '5')";
    run(&store, insert).await.expect("inserts");
    assert!(store.project().await.expect("moves on"));
    assert_eq!(stored(database, COPIES).await, 3);
    waits(&store, "SELECT * FROM late").await;
    let jobs = run(&store, "SELECT n FROM jobs WHERE name = 'b'").await;
    assert_eq!(jobs.expect("reads"), json!([[2]]));
    catch_up(&store).await;
    assert_eq!(stored(database, COPIES).await, 0);
    assert_eq!(stored(database, TEAMS).await, 1);
    assert_eq!(stored(database, BUILDS_WITH_ROWS).await, 4);
    agrees(&store, &["jobs", "often", "both", "late"]).await;
    let insert = "INSERT INTO job.done (name, minutes) VALUES ('a', '6'), ('d', '7'), ('d', '8')";
    run(&store, insert).await.expect("inserts");
    agrees(&store, &["late", "both", "often", "jobs"]).await;
}

#[tokio::test]
async fn a_row_that_changes_moves_between_groups() {
    let store = log("swb_projection_groups").await;
    let create = "
        CREATE PROJECTION most AS SELECT max(n) AS n, count(*) AS names FROM jobs WHERE n > 5;
        CREATE PROJECTION sizes AS
          SELECT n, collect_list(name) AS names, latest_by_position(name) AS last,
                 count(_sources) AS rows
          FROM jobs GROUP BY n;
        CREATE PROJECTION biggest AS
          SELECT m.names AS over, s.n, s.names FROM most m LEFT JOIN sizes s ON s.n = m.n;
        CREATE PROJECTION seen AS
          SELECT b.n, d.minutes FROM jobs b JOIN job.done d ON d.name = b.name;
        CREATE PROJECTION minutes AS
          SELECT minutes, count(*) AS jobs, min(n) AS least FROM seen GROUP BY minutes;";
    let jobs = CHAIN.split_inclusive(';').next().expect("jobs");
    run(&store, &format!("{jobs}{create}")).await.expect("runs");
    catch_up(&store).await;
    // The group without keys is there with nothing in it.
    let most = run(&store, "SELECT * FROM most").await;
    assert_eq!(most.expect("reads"), json!([[null, 0, []]]));
    let sizes = run(&store, "SELECT * FROM sizes").await;
    let before = json!([[2, ["a"], "a", 1, [2, 4]], [1, ["b"], "b", 1, [3]]]);
    assert_eq!(sizes.expect("reads"), before);

    // `b` joins `a`, whose old group comes back for `c`, and then none is left on its own.
    let insert = "INSERT INTO job.done (name, minutes) VALUES ('b', '1')";
    run(&store, insert).await.expect("inserts");
    catch_up(&store).await;
    let sizes = run(&store, "SELECT * FROM sizes").await;
    let together = json!([[2, ["a", "b"], "b", 2, [2, 3, 4, 11]]]);
    assert_eq!(sizes.expect("reads"), together);
    let names = ["most", "sizes", "biggest", "seen", "minutes"];
    agrees(&store, &names).await;
    // `a` leaves the group that has its place.
    for name in ["a", "c", "b", "c", "a", "c", "a", "a", "b", "c"] {
        let insert = format!("INSERT INTO job.done (name, minutes) VALUES ('{name}', '1')");
        run(&store, &insert).await.expect("inserts");
        catch_up(&store).await;
        agrees(&store, &names).await;
    }
    let biggest = run(&store, "SELECT over, n, names FROM biggest").await;
    assert_eq!(biggest.expect("reads"), json!([[1, 6, ["a"]]]));
}

#[tokio::test]
async fn projections_with_nothing_in_common_move_on_their_own() {
    let database = "swb_projection_apart";
    let store = log(database).await;
    let two = "CREATE PROJECTION names AS SELECT name, count(*) AS n FROM job.done GROUP BY name;
        CREATE PROJECTION minutes AS SELECT minutes, count(*) AS n FROM job.done GROUP BY minutes";
    run(&store, two).await.expect("creates");
    catch_up(&store).await;
    assert_eq!(stored(database, TEAMS).await, 2);
    let insert = "INSERT INTO job.done (name, minutes) VALUES ('c', '3')";
    run(&store, insert).await.expect("inserts");
    // Now they're at two positions, and this reads both.
    let read = "SELECT * FROM names WITH (MIN_POSITION = 7)";
    run(&store, read).await.expect("reads");
    let both = "CREATE PROJECTION pairs AS
        SELECT n.name, m.minutes FROM names n JOIN minutes m ON n.n = m.n";
    run(&store, both).await.expect("creates");
    agrees(&store, &["pairs"]).await;
    catch_up(&store).await;
    assert_eq!(stored(database, COPIES).await, 0);
    assert_eq!(stored(database, TEAMS).await, 1);
    agrees(&store, &["pairs", "names", "minutes"]).await;

    run(&store, "DROP PROJECTION pairs").await.expect("drops");
    assert_eq!(stored(database, TEAMS).await, 2);
    run(&store, insert).await.expect("inserts");
    agrees(&store, &["names", "minutes"]).await;
    let drop = "DROP PROJECTION names; DROP PROJECTION minutes";
    run(&store, drop).await.expect("drops");
    assert_eq!(stored(database, TEAMS).await, 0);
    assert_eq!(stored(database, BUILDS_WITH_ROWS).await, 0);
}

#[tokio::test]
async fn one_that_fails_stops_those_that_read_it_and_no_others() {
    let store = log("swb_projection_stops_readers").await;
    let query = "SELECT name, n, 6 / (4 - n) AS part FROM jobs";
    let create = format!(
        "CREATE PROJECTION jobs AS SELECT name, count(*) AS n FROM job.done GROUP BY name;
         CREATE PROJECTION parts AS {query};
         CREATE PROJECTION small AS SELECT name FROM parts WHERE part < 6;
         CREATE PROJECTION others AS SELECT name FROM jobs WHERE n < 3"
    );
    run(&store, &create).await.expect("creates");
    catch_up(&store).await;
    // The second is the fourth of its name.
    let insert = "INSERT INTO job.done (name) VALUES ('a'), ('a'), ('b'), ('a')";
    run(&store, insert).await.expect("inserts");
    catch_up(&store).await;
    let status = "SELECT name, position, status, error FROM system.projections ORDER BY name";
    let error = "at the event 10: division by zero";
    let because = "it reads `parts`, which stopped at the event 10";
    let stopped = json!([
        ["jobs", 12, "running", null],
        ["others", 12, "running", null],
        ["parts", 9, "stopped", error],
        ["small", 9, "stopped", because]
    ]);
    assert_eq!(run(&store, status).await.expect("reads"), stopped);
    // It has its rows up to there, with the events they came from then.
    let parts = run(&store, "SELECT * FROM parts").await.expect("reads");
    assert_eq!(parts, json!([["a", 3, 6, [2, 4, 9]], ["b", 1, 2, [3]]]));
    let small = run(&store, "SELECT * FROM small").await.expect("reads");
    assert_eq!(small, json!([["b", [3]]]));
    agrees(&store, &["jobs", "others"]).await;
    let waited = run(&store, "SELECT * FROM small WITH (MIN_POSITION = 12)").await;
    let Err(Error::Rejected(problem)) = waited else {
        panic!("{waited:?}");
    };
    assert!(problem.message.contains(because), "{problem}");

    // One that's new to it stops there as well, and says why.
    let new = "CREATE PROJECTION new AS SELECT name FROM parts";
    run(&store, new).await.expect("creates");
    catch_up(&store).await;
    let new = run(&store, "SELECT * FROM new").await;
    let Err(Error::Rejected(problem)) = new else {
        panic!("{new:?}");
    };
    assert!(problem.message.contains(because), "{problem}");

    let fixed = query.replace("(4 - n)", "(n + 1)");
    run(&store, &format!("ALTER PROJECTION parts AS {fixed}"))
        .await
        .expect("alters");
    agrees(&store, &["parts", "small", "new", "others", "jobs"]).await;
}

#[tokio::test]
async fn projectors_can_share_projections_that_read_each_other() {
    let database = "swb_projection_team";
    let store = log(database).await;
    let rows = vec!["('a', '4')"; 150].join(", ");
    let insert = format!("INSERT INTO job.done (name, minutes) VALUES {rows}");
    run(&store, &insert).await.expect("inserts");
    let (done, _) = tokio::sync::watch::channel(false);
    let mut projectors = Vec::new();
    for _ in 0..4 {
        let (other, done) = (another(database).await, done.subscribe());
        projectors.push(tokio::spawn(async move {
            while !*done.borrow() {
                other.project().await.expect("moves on");
            }
        }));
    }
    // What's read, and what reads it, changes under them.
    let mut names = Vec::new();
    for (n, change) in CHAIN
        .split_inclusive(';')
        .chain([
            "CREATE PROJECTION minutes AS SELECT minutes, count(*) AS n FROM job.done GROUP BY minutes",
            "CREATE PROJECTION pairs AS SELECT b.name, m.minutes FROM both b JOIN minutes m ON b.n = m.n",
            "ALTER PROJECTION often AS SELECT name, n FROM jobs WHERE n > 2",
            "CREATE PROJECTION other AS SELECT o.name, m.n FROM often o JOIN minutes m ON o.n = m.n",
            "CREATE PROJECTION sizes AS SELECT n, count(*) AS names FROM both GROUP BY n",
            "DROP PROJECTION pairs",
        ])
        .enumerate()
    {
        run(&store, change).await.expect("runs");
        for m in 0..12 {
            let insert = "INSERT INTO job.done (name, minutes) VALUES";
            let insert = format!("{insert} ('{}', '{}')", (n + m) % 5, m % 4);
            run(&store, &insert).await.expect("inserts");
        }
        if let Some(name) = change.trim().strip_prefix("CREATE PROJECTION ") {
            names.push(name.split(' ').next().expect("a name"));
        }
    }
    names.retain(|name| *name != "pairs");
    agrees(&store, &names).await;
    done.send_replace(true);
    for projector in projectors {
        projector.await.expect("ends");
    }
    catch_up(&store).await;
    assert_eq!(stored(database, COPIES).await, 0);
    assert_eq!(stored(database, TEAMS).await, 1);
}
