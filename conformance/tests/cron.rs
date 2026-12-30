//! `FROM CRON(…)`, with the time that the layer sees set by the test.

use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use switchboard_conformance::{fresh_store, postgres};
use switchboard_mcp_events::{Config as Mcp, Listeners};
use switchboard_server::sql;
use switchboard_store::{Outcome, Store};
use tokio_postgres::{Config, NoTls};

const DAY: SignedDuration = SignedDuration::from_hours(24);

struct Log {
    store: Arc<Store>,
    listeners: Listeners,
}

/// A log with a target, `pool`.
async fn log(database: &str) -> Log {
    let log = open(fresh_store(database).await.expect("a fresh log"));
    log.sql("CREATE TARGET TYPE worker VERSION 1; CREATE TARGET pool TYPE worker")
        .await;
    log
}

fn open(store: Store) -> Log {
    let store = Arc::new(store);
    Log {
        store: store.clone(),
        listeners: Listeners::new(store, Mcp::default()),
    }
}

impl Log {
    async fn sql(&self, text: &str) -> Vec<Value> {
        let ran = sql::run(&self.listeners, "tester", None, text).await;
        match ran.expect("runs").pop() {
            Some(Outcome::Rows { rows, .. }) => rows.into_iter().map(Value::Object).collect(),
            _ => Vec::new(),
        }
    }

    async fn subscribe(&self, name: &str, source: &str) {
        let query = format!("SELECT * FROM {source} DELIVER TO pool");
        self.sql(&format!("CREATE SUBSCRIPTION {name} AS {query}"))
            .await;
    }

    async fn tick(&self, now: Timestamp) {
        self.store.tick(now).await.expect("ticks");
    }

    /// The times of the ticks of `schedule`, in the log's order.
    async fn ticks(&self, schedule: &str) -> Vec<Timestamp> {
        let sql = format!(
            "SELECT scheduled_at FROM system.cron.ticked WHERE schedule = '{schedule}' \
             ORDER BY _position"
        );
        let time = |row: &Value| row["scheduled_at"].as_str().expect("a time").parse();
        let rows = self.sql(&sql).await;
        rows.iter().map(|row| time(row).expect("a time")).collect()
    }

    /// How many ticks wait for the subscription `name`.
    async fn waiting(&self, name: &str) -> i64 {
        let sql = format!("SELECT lag FROM system.keys WHERE subscription = '{name}'");
        let rows = self.sql(&sql).await;
        rows.first()
            .map_or(0, |row| row["lag"].as_i64().expect("a count"))
    }
}

/// Midnight in UTC, `days` after the last one.
fn midnight(days: i32) -> Timestamp {
    let second = Timestamp::now().as_second();
    let last = Timestamp::from_second(second - second.rem_euclid(86400)).expect("in range");
    last + DAY * days
}

/// As if nothing had looked since the subscriptions were defined, two days ago.
async fn move_back(database: &str) {
    let mut config: Config = postgres()
        .await
        .expect("Postgres")
        .parse()
        .expect("a config");
    let connected = config.dbname(database).connect(NoTls).await;
    let (client, connection) = connected.expect("connects");
    tokio::spawn(connection);
    let earlier = "UPDATE subscriptions SET defined_at = defined_at - interval '2 days'";
    client.execute(earlier, &[]).await.expect("moved back");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_schedule_ticks_once_for_each_time() {
    let log = log("swb_cron_once").await;
    for (name, source) in [
        ("daily", "CRON('0 0 * * *')"),
        ("also_daily", "CRON('0  0 * * *', 'utc')"),
        ("noon", "CRON('0 12 * * *')"),
        ("tokyo", "CRON('0 0 * * *', 'Asia/Tokyo')"),
    ] {
        log.subscribe(name, source).await;
    }
    let now = midnight(2) + SignedDuration::from_mins(1);
    // Two servers, each looking several times at once.
    let mut config: Config = postgres()
        .await
        .expect("Postgres")
        .parse()
        .expect("a config");
    let other = Store::connect(config.dbname("swb_cron_once").clone()).await;
    let other = open(other.expect("the same log"));
    let looks = (0..8).map(|n| {
        let store = [&log, &other][n % 2].store.clone();
        tokio::spawn(async move { store.tick(now).await })
    });
    for look in looks.collect::<Vec<_>>() {
        look.await.expect("finished").expect("ticks");
    }
    let sql = "SELECT schedule, scheduled_at, _occurred_at, _appended_by \
               FROM system.cron.ticked WHERE time_zone = 'UTC' AND schedule = '0 0 * * *'";
    let at = midnight(2).strftime("%Y-%m-%d %H:%M:%S+00").to_string();
    let tick = json!({
        "schedule": "0 0 * * *",
        "scheduled_at": at,
        "_occurred_at": at,
        "_appended_by": "switchboard",
    });
    assert_eq!(log.sql(sql).await, [tick]);
    // Each is only its own schedule's, in its own zone.
    for name in ["daily", "also_daily", "tokyo"] {
        assert_eq!(log.waiting(name).await, 1, "{name}");
    }
    log.tick(midnight(3)).await;
    assert_eq!(log.waiting("daily").await, 2);
}

#[tokio::test]
async fn after_a_while_without_only_the_last_one_ticks() {
    let log = log("swb_cron_missed").await;
    log.subscribe("daily", "CRON('0 0 * * *')").await;
    log.tick(midnight(1)).await;
    log.tick(midnight(5) + SignedDuration::from_hours(1)).await;
    log.tick(midnight(6)).await;
    let expected = [midnight(1), midnight(5), midnight(6)];
    assert_eq!(log.ticks("0 0 * * *").await, expected);
}

#[tokio::test]
async fn a_schedule_ticks_only_while_a_subscription_reads_it() {
    let log = log("swb_cron_live").await;
    log.tick(midnight(1)).await;
    log.subscribe("s", "CRON('0 0 * * *')").await;
    // Its last time was before the subscription.
    log.tick(Timestamp::now()).await;
    assert_eq!(
        log.sql("SELECT * FROM system.cron.ticked").await,
        [] as [Value; 0]
    );
    log.tick(midnight(1)).await;
    log.sql("ALTER SUBSCRIPTION s AS SELECT * FROM CRON('0 12 * * *') DELIVER TO pool")
        .await;
    log.tick(midnight(3)).await;
    log.sql("DROP SUBSCRIPTION s").await;
    log.tick(midnight(5)).await;
    assert_eq!(log.ticks("0 0 * * *").await, [midnight(1)]);
    let noon = midnight(2) + SignedDuration::from_hours(12);
    assert_eq!(log.ticks("0 12 * * *").await, [noon]);
}

#[tokio::test]
async fn a_new_subscription_starts_with_the_next_time() {
    let log = log("swb_cron_next").await;
    log.subscribe("first", "CRON('0 0 * * *')").await;
    move_back("swb_cron_next").await;
    log.subscribe("second", "CRON('0 0 * * *')").await;
    log.tick(Timestamp::now()).await;
    assert_eq!(log.ticks("0 0 * * *").await, [midnight(0)]);
    assert_eq!(log.waiting("first").await, 1);
    assert_eq!(log.waiting("second").await, 0);
    log.tick(midnight(1)).await;
    assert_eq!(log.waiting("first").await, 2);
    assert_eq!(log.waiting("second").await, 1);
}

#[tokio::test]
async fn the_service_appends_what_is_due() {
    let log = log("swb_cron_service").await;
    log.subscribe("s", "CRON('0 0 * * *')").await;
    move_back("swb_cron_service").await;
    let mut appended = log.store.appended();
    appended.mark_unchanged();
    let service = tokio::spawn(switchboard_server::tick(log.store.clone()));
    let waited = tokio::time::timeout(Duration::from_secs(10), appended.changed()).await;
    waited.expect("in time").expect("the store is open");
    service.abort();
    assert_eq!(log.ticks("0 0 * * *").await, [midnight(0)]);
}
