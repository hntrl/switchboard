//! The lease fault checker: workers and writers run at once while calls get cut off, workers
//! die holding leases, and the service crashes. Then it checks what every worker saw.
//!
//! A failure prints its seed, and `cargo xtask repro <seed>` runs it again. The seed fixes the
//! workload and the faults but not how the tasks interleave, so it can take a few runs.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, header};
use fastrand::Rng;
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use switchboard_conformance::{fresh_store, postgres};
use switchboard_mcp_events::{Config as Mcp, Listeners};
use switchboard_server::sql;
use switchboard_store::{Error, Outcome, Store};
use tokio::time::{Instant, sleep, timeout};
use tokio_postgres::{Client, Config, NoTls};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const DATABASE: &str = "swb_leases";
const SEED: &str = "SWITCHBOARD_SEED";
/// How many logs one run builds. `SWITCHBOARD_CASES` asks for more.
const CASES: &str = "SWITCHBOARD_CASES";

const WRITERS: u64 = 3;
const WORKERS: u64 = 6;
const EVENTS_EACH: usize = 40;
const LEASE: f64 = 0.15;
const MAX_ATTEMPTS: i64 = 3;
/// Long enough to deliver everything once the faults stop.
const DRAIN: Duration = Duration::from_secs(30);

const SETUP: &str = "
CREATE EVENT job.queued VERSION 1 (
  k TEXT, wanted BOOLEAN NOT NULL, poison BOOLEAN NOT NULL, w INT NOT NULL, s INT NOT NULL
);
CREATE TARGET TYPE worker VERSION 1;
CREATE TARGET pool TYPE worker;
CREATE SUBSCRIPTION each AS SELECT *, 1 / s AS one FROM job.queued WHERE wanted AND 1 / w = 1
  PARTITION BY k MAX ATTEMPTS 3 RETRY AFTER 0 SECONDS DELIVER TO pool;
CREATE SUBSCRIPTION bursts AS SELECT *, 1 / s AS one FROM job.queued WHERE wanted AND 1 / w = 1
  PARTITION BY k COALESCE AFTER 1 SECOND MAX ATTEMPTS 3 RETRY AFTER 0 SECONDS
  DELIVER TO pool;
INSERT INTO job.queued (_id, k, wanted, poison, w, s) VALUES ('first', 'a', TRUE, FALSE, 1, 1);
";
/// Made by a run of `each` on key `a`, so what it delivers has that key too. It's the one that
/// waits between attempts, because it has the fewest events: 1 second, and then 2.
const SHARES: &str = "CREATE SUBSCRIPTION shares AS SELECT * FROM job.queued
  WHERE wanted AND k = 'b' MAX ATTEMPTS 3 RETRY AFTER 1 SECOND DELIVER TO CURRENT";

#[tokio::test]
async fn leases_hold_through_faults() {
    let number = |name| {
        std::env::var(name)
            .ok()
            .map(|n| n.parse::<u64>().expect(name))
    };
    let seeds: Vec<u64> = match number(SEED) {
        Some(seed) => vec![seed],
        // Short enough to type.
        None => (0..number(CASES).unwrap_or(3))
            .map(|_| fastrand::u64(..1 << 32))
            .collect(),
    };
    for seed in seeds {
        if let Err(problem) = case(seed).await {
            panic!("{SEED}={seed}\n{problem}");
        }
    }
}

/// A delivery, as the worker that got it saw it.
#[derive(Debug, Clone)]
struct Delivery {
    subscription: &'static str,
    key: String,
    lease: String,
    worker: String,
    attempt: i64,
    positions: Vec<i64>,
    granted: Timestamp,
    /// By the last answer the worker got.
    until: Timestamp,
    /// When its worker asked to release it with an error, if it did.
    failed: Option<Timestamp>,
    end: End,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum End {
    /// Nobody asked for it to end, so it had to run out.
    None,
    Acked,
    /// The call to ack it was cut off, so it may be acked or not.
    MaybeAcked,
    /// Released, or maybe.
    Released,
}

struct World {
    /// The service, replaced when it crashes.
    log: RwLock<(Arc<Listeners>, Router)>,
    config: Config,
    admin: Client,
    deliveries: Mutex<Vec<Delivery>>,
    /// No more faults.
    calm: CancellationToken,
    /// Everything is delivered.
    done: CancellationToken,
}

async fn case(seed: u64) -> Result<(), String> {
    let mut rng = Rng::with_seed(seed);
    let store = fresh_store(DATABASE).await.expect("a log");
    let log = listeners(store);
    let url = postgres().await.expect("started");
    let (admin, connection) = url
        .parse::<Config>()
        .expect("a URL")
        .connect(NoTls)
        .await
        .expect("a connection");
    tokio::spawn(connection);
    let mut config: Config = url.parse().expect("a URL");
    config.dbname(DATABASE);
    let world = Arc::new(World {
        log: RwLock::new(serve(log)),
        config,
        admin,
        deliveries: Mutex::default(),
        calm: CancellationToken::new(),
        done: CancellationToken::new(),
    });
    world.sql("setup", SETUP).await.expect("setup runs");
    let (log, _) = world.log();
    let store = log.store();
    let taken = store
        .take("setup", "each", 1, Duration::from_secs(60))
        .await;
    let run = taken.expect("takes").remove(0);
    let shares = sql::run(&log, "setup", Some(&run.token), SHARES).await;
    shares.expect("defined");
    store.release(&run.id, None).await.expect("released");

    let writers = (0..WRITERS).map(|n| tokio::spawn(write(world.clone(), n, rng.fork())));
    let writers: Vec<_> = writers.collect();
    let workers = (0..WORKERS).map(|n| tokio::spawn(work(world.clone(), n, rng.fork())));
    let workers: Vec<_> = workers.collect();
    let supervisor = tokio::spawn(supervise(world.clone()));
    let crashes = tokio::spawn(crash(world.clone(), rng.fork()));
    for writer in writers {
        writer.await.expect("a writer finishes");
    }
    // Matches again everything that's waiting, and comes to the same.
    let alter = "ALTER SUBSCRIPTION each AS SELECT *, 1 / s AS one FROM job.queued \
                 WHERE wanted AND 1 / w = 1 AND TRUE PARTITION BY k MAX ATTEMPTS 3 \
                 RETRY AFTER 0 SECONDS DELIVER TO pool";
    world.insist("setup", alter).await;
    sleep(Duration::from_millis(300)).await;
    world.calm.cancel();
    crashes.await.expect("crashes stop");

    let deadline = Instant::now() + DRAIN;
    let waiting = "SELECT * FROM system.keys WHERE lag > 0";
    while !world.rows(waiting).await.is_empty() {
        if Instant::now() > deadline {
            let stuck = world.rows(waiting).await;
            return Err(format!("still waiting: {stuck:#?}"));
        }
        sleep(Duration::from_millis(50)).await;
    }
    world.done.cancel();
    for worker in workers {
        worker.await.expect("a worker finishes");
    }
    supervisor.await.expect("the supervisor finishes");
    check(&world).await
}

fn listeners(store: Store) -> Arc<Listeners> {
    Arc::new(Listeners::new(Arc::new(store), Mcp::default()))
}

fn serve(log: Arc<Listeners>) -> (Arc<Listeners>, Router) {
    let router = switchboard_server::router(
        log.clone(),
        Vec::new(),
        Vec::new(),
        CancellationToken::new(),
    );
    (log, router)
}

impl World {
    fn log(&self) -> (Arc<Listeners>, Router) {
        self.log.read().expect("no panics").clone()
    }

    async fn sql(&self, caller: &str, text: &str) -> Result<Vec<Outcome>, Error> {
        let ran = sql::run(&self.log().0, caller, None, text).await;
        ran.map_err(|failure| failure.error)
    }

    /// Runs `text` until the service answers.
    async fn insist(&self, caller: &str, text: &str) -> Vec<Outcome> {
        loop {
            match self.sql(caller, text).await {
                Ok(outcomes) => return outcomes,
                Err(Error::Rejected(problem)) => panic!("{text}\n{problem}"),
                Err(_) => sleep(Duration::from_millis(5)).await,
            }
        }
    }

    async fn rows(&self, text: &str) -> Vec<Value> {
        match self.insist("reader", text).await.pop() {
            Some(Outcome::Rows { rows, .. }) => rows.into_iter().map(Value::Object).collect(),
            other => panic!("rows, not {other:?}"),
        }
    }

    /// Calls the worker protocol. `None` if the service crashed under it.
    async fn call(&self, worker: &str, method: &str, params: Value) -> Option<Result<Value, i64>> {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let request = Request::post("/worker")
            .header(header::HOST, "localhost")
            .header(header::CONTENT_TYPE, "application/json")
            .header("switchboard-caller", worker)
            .body(Body::from(body.to_string()))
            .expect("valid");
        let response = self.log().1.oneshot(request).await.expect("infallible");
        let body = to_bytes(response.into_body(), usize::MAX).await;
        let body: Value = serde_json::from_slice(&body.expect("a body")).expect("JSON");
        match body["error"]["code"].as_i64() {
            None => Some(Ok(body["result"].clone())),
            Some(-32603) => None,
            Some(-32001) => Some(Err(-32001)),
            Some(_) => panic!("{method}: {body}"),
        }
    }

    fn record(&self, delivery: Delivery) {
        self.deliveries.lock().expect("no panics").push(delivery);
    }
}

/// Appends events, sending each again until the service says it has it.
async fn write(world: Arc<World>, n: u64, mut rng: Rng) {
    let caller = format!("writer-{n}");
    for id in 0..EVENTS_EACH {
        let key = rng.choice(["'a'", "'b'", "'c'", "'d'", "'e'", "NULL"]);
        // The WHERE fails on a `w` of 0, and the SELECT on an `s` of 0.
        let (wanted, poison, w, s) = match rng.u32(..100) {
            0..5 => (true, false, 0, 1),
            5..10 => (true, false, 1, 0),
            _ => (rng.u32(..100) < 85, rng.u32(..100) < 4, 1, 1),
        };
        let text = format!(
            "INSERT INTO job.queued (_id, k, wanted, poison, w, s) \
             VALUES ('{id}', {}, {wanted}, {poison}, {w}, {s})",
            key.expect("not empty"),
        );
        // Cut off, so whether it was appended is unknown until it's sent again.
        if rng.u32(..100) < 15 {
            let cut = Duration::from_micros(rng.u64(..8000));
            let _ = timeout(cut, world.sql(&caller, &text)).await;
        }
        world.insist(&caller, &text).await;
        sleep(Duration::from_millis(rng.u64(..20))).await;
    }
}

async fn work(world: Arc<World>, n: u64, mut rng: Rng) {
    // Each death is a new worker.
    let mut life = 0;
    while !world.done.is_cancelled() {
        let name = format!("worker-{n}.{life}");
        let subscription = rng.choice(["each", "bursts", "shares"]).expect("not empty");
        let take = json!({
            "subscription": subscription, "limit": rng.u32(1..4), "lease": LEASE, "wait": 0.05,
        });
        let taking = world.call(&name, "subscriptions/take", take);
        let taken = if !world.calm.is_cancelled() && rng.u32(..100) < 5 {
            // Cut off, so any lease it took runs out with nobody to see it.
            let cut = Duration::from_micros(rng.u64(..8000));
            timeout(cut, taking).await.ok().flatten()
        } else {
            taking.await
        };
        let Some(Ok(taken)) = taken else {
            sleep(Duration::from_millis(5)).await;
            continue;
        };
        for lease in taken["leases"].as_array().expect("leases") {
            let until = time(&lease["leased_until"]);
            let events = lease["events"].as_array().expect("events");
            let mut delivery = Delivery {
                subscription,
                key: lease["key"].as_str().expect("a key").to_owned(),
                lease: lease["lease"].as_str().expect("an id").to_owned(),
                worker: name.clone(),
                attempt: lease["attempt"].as_i64().expect("a number"),
                positions: events.iter().map(position).collect(),
                granted: until - SignedDuration::from_secs_f64(LEASE),
                until,
                failed: None,
                end: End::None,
            };
            let poisoned = events.iter().any(|event| event["poison"] == true);
            let survived = deliver(&world, &mut rng, &mut delivery, poisoned).await;
            world.record(delivery);
            if !survived {
                life += 1;
                break;
            }
        }
    }
}

/// Handles one delivery, well or badly. False if the worker died of it.
async fn deliver(world: &World, rng: &mut Rng, delivery: &mut Delivery, poisoned: bool) -> bool {
    let (worker, lease) = (delivery.worker.clone(), json!({ "lease": delivery.lease }));
    let mut fault = rng.u32(..100);
    if world.calm.is_cancelled() {
        fault = 99;
    }
    if poisoned {
        delivery.end = End::Released;
        delivery.failed = Some(Timestamp::now());
        let params = json!({ "lease": delivery.lease, "error": "poison" });
        world.call(&worker, "subscriptions/release", params).await;
        return true;
    }
    match fault {
        0..12 => return false,
        12..20 => {
            delivery.end = End::MaybeAcked;
            let cut = Duration::from_micros(rng.u64(..5000));
            let _ = timeout(cut, world.call(&worker, "subscriptions/ack", lease)).await;
            return true;
        }
        20..27 => {
            delivery.end = End::Released;
            world.call(&worker, "subscriptions/release", lease).await;
            return true;
        }
        // Too slow, so someone else may have the key by the time it acks.
        27..35 => sleep(Duration::from_secs_f64(LEASE * 1.3)).await,
        35..50 => {
            for _ in 0..3 {
                sleep(Duration::from_secs_f64(LEASE * 0.6)).await;
                let params = json!({ "lease": delivery.lease, "duration": LEASE });
                match world.call(&worker, "subscriptions/extend", params).await {
                    Some(Ok(extended)) => delivery.until = time(&extended["leased_until"]),
                    Some(Err(_)) => return true,
                    None => {}
                }
            }
        }
        _ => sleep(Duration::from_millis(rng.u64(..10))).await,
    }
    delivery.end = match world.call(&worker, "subscriptions/ack", lease).await {
        Some(Ok(_)) => End::Acked,
        Some(Err(_)) => End::None,
        None => End::MaybeAcked,
    };
    // Its run ends badly, maybe after someone else got the key. That's nothing to the key.
    if delivery.end == End::Acked && rng.bool() {
        sleep(Duration::from_millis(rng.u64(..20))).await;
        let params = json!({ "lease": delivery.lease, "error": "the run died" });
        world.call(&worker, "subscriptions/release", params).await;
    }
    true
}

/// Skips poison events, and resumes keys that parked for any other reason.
async fn supervise(world: Arc<World>) {
    let parked = "SELECT subscription, key FROM system.keys WHERE status = 'parked'";
    while !world.done.is_cancelled() {
        for row in world.rows(parked).await {
            let (name, key) = (row["subscription"].as_str(), row["key"].as_str());
            let (name, key) = (name.expect("text"), key.expect("text"));
            let events = "SELECT positions FROM system.key.parked";
            let last = format!(
                "{events} WHERE subscription = '{name}' AND key = '{key}' \
                 ORDER BY _position DESC LIMIT 1"
            );
            let positions = world.rows(&last).await[0]["positions"].clone();
            let positions = positions.as_array().expect("an array").iter();
            let mut poison = Vec::new();
            for at in positions {
                let sql =
                    format!("SELECT _position FROM job.queued WHERE poison AND _position = {at}");
                poison.extend(world.rows(&sql).await);
            }
            let recover = match poison.first() {
                Some(event) => format!("SKIP EVENT {name} '{key}' AT {}", position(event)),
                None => format!("RESUME KEY {name} '{key}'"),
            };
            // It may run and lose its answer, so the next try finds nothing to do.
            let _ = world.sql("supervisor", &recover).await;
        }
        sleep(Duration::from_millis(20)).await;
    }
}

/// Kills the service's connections and starts it again, over and over.
async fn crash(world: Arc<World>, mut rng: Rng) {
    while !world.calm.is_cancelled() {
        sleep(Duration::from_millis(rng.u64(50..300))).await;
        let sql = "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = $1";
        world.admin.query(sql, &[&DATABASE]).await.expect("runs");
        let store = Store::connect(world.config.clone()).await.expect("a log");
        *world.log.write().expect("no panics") = serve(listeners(store));
    }
}

async fn check(world: &World) -> Result<(), String> {
    let events = world.rows("SELECT * FROM job.queued").await;
    let appended = usize::try_from(WRITERS).expect("small") * EVENTS_EACH + 1;
    let ids: BTreeSet<_> = events
        .iter()
        .map(|event| (event["_appended_by"].to_string(), event["_id"].to_string()))
        .collect();
    if events.len() != appended || ids.len() != appended {
        return Err(format!("{appended} appends made {} events", events.len()));
    }
    let head = &world
        .rows("SELECT _position FROM log ORDER BY _position DESC LIMIT 1")
        .await[0];
    let head = position(head);
    let all = world.rows("SELECT _position FROM log").await;
    if i64::try_from(all.len()) != Ok(head) {
        return Err(format!("{} events end at {head}", all.len()));
    }

    check_recorded(world).await?;
    let mut lanes: BTreeMap<(&str, String), Vec<Delivery>> = BTreeMap::new();
    for delivery in world.deliveries.lock().expect("no panics").drain(..) {
        let lane = lanes.entry((delivery.subscription, delivery.key.clone()));
        lane.or_default().push(delivery);
    }
    for subscription in ["each", "bursts", "shares"] {
        let mut queued: BTreeMap<String, Vec<(i64, bool)>> = BTreeMap::new();
        for event in events.iter().filter(|event| event["wanted"] == true) {
            let key = match event["k"].as_str() {
                Some("b") if subscription == "shares" => "a",
                _ if subscription == "shares" => continue,
                key => key.unwrap_or_default(),
            };
            if subscription != "shares" && (event["w"] == 0 || event["s"] == 0) {
                continue;
            }
            let queue = queued.entry(key.to_owned()).or_default();
            queue.push((position(event), event["poison"] == true));
        }
        for (key, queue) in queued {
            let mut lane = lanes
                .remove(&(subscription, key.clone()))
                .unwrap_or_default();
            lane.sort_by_key(|delivery| delivery.granted);
            check_lane(subscription, &queue, &lane)
                .map_err(|problem| format!("{subscription} '{key}': {problem}\n{lane:#?}"))?;
        }
    }
    match lanes.keys().next() {
        Some(key) => Err(format!("{key:?} has no events")),
        None => {
            check_failed(world, &events).await?;
            check_parked(world).await
        }
    }
}

/// Checks that `deliveries` has what every worker saw, says how each one ended, and shows no key
/// going to two at a time. `system.deliveries` hides leases, so this reads the table.
async fn check_recorded(world: &World) -> Result<(), String> {
    // The last runs to go unreleased take a lease's time to run out.
    sleep(Duration::from_secs_f64(LEASE)).await;
    let store = world.log().0.store().clone();
    store.expire().await.expect("expires");
    let (tables, connection) = world.config.connect(NoTls).await.expect("a connection");
    tokio::spawn(connection);
    let sql = "SELECT FROM (SELECT coalesce(acked_at, ended_at) AS freed_at, \
               lead(started_at) OVER (PARTITION BY subscription, key ORDER BY started_at) \
               AS next FROM deliveries) AS lane WHERE freed_at > next";
    let overlaps = tables.query(sql, &[]).await.expect("runs").len();
    if overlaps > 0 {
        return Err(format!(
            "{overlaps} deliveries started before the last was over"
        ));
    }
    let sql = "SELECT lease, subscription, key, worker, attempt::int8, positions, \
               acked_at IS NOT NULL, outcome, error FROM deliveries";
    let rows = tables.query(sql, &[]).await.expect("runs");
    let mut recorded = BTreeMap::new();
    for row in &rows {
        let Some(outcome) = row.get::<_, Option<&str>>(7) else {
            return Err(format!("never ended: {row:?}"));
        };
        let ended: (bool, &str, Option<&str>) = (row.get(6), outcome, row.get(8));
        recorded.insert(row.get::<_, &str>(0), (row, ended));
    }
    for seen in world.deliveries.lock().expect("no panics").iter() {
        let Some((row, ended)) = recorded.get(seen.lease.as_str()) else {
            return Err(format!("not recorded: {seen:#?}"));
        };
        let is_same = row.get::<_, &str>(1) == seen.subscription
            && row.get::<_, &str>(2) == seen.key
            && row.get::<_, &str>(3) == seen.worker
            && row.get::<_, i64>(4) == seen.attempt
            && row.get::<_, Vec<i64>>(5) == seen.positions;
        let fits = match (seen.end, ended) {
            // Nobody asked for more, or the answer was that it had ended.
            (End::None | End::Released, (false, "expired", None)) => true,
            (End::Released, (false, "released", None)) => seen.failed.is_none(),
            (End::Released, (false, "failed", Some("poison"))) => seen.failed.is_some(),
            (End::Acked | End::MaybeAcked, (true, "expired", None)) => true,
            (End::Acked, (true, "failed", Some("the run died"))) => true,
            (End::MaybeAcked, (false, "expired", None)) => true,
            _ => false,
        };
        if !is_same || !fits {
            return Err(format!("recorded as {row:?} {ended:?}: {seen:#?}"));
        }
    }
    Ok(())
}

/// Checks that each event a query fails on was recorded once for each subscription.
async fn check_failed(world: &World, events: &[Value]) -> Result<(), String> {
    let mut expected = Vec::new();
    for subscription in ["each", "bursts"] {
        for event in events {
            let key = match (event["w"].as_i64(), event["s"].as_i64()) {
                (Some(0), _) => Value::Null,
                (_, Some(0)) => json!(event["k"].as_str().unwrap_or_default()),
                _ => continue,
            };
            expected.push((position(event), subscription, key.to_string()));
        }
    }
    let failed = world.rows("SELECT * FROM system.query.failed").await;
    let mut actual: Vec<_> = failed
        .iter()
        .map(|failed| {
            let at = failed["position"].as_i64().expect("a position");
            let name = failed["subscription"].as_str().expect("a name");
            (at, name, failed["key"].to_string())
        })
        .collect();
    expected.sort();
    actual.sort();
    if expected != actual {
        return Err(format!("failed on {actual:?}, not {expected:?}"));
    }
    Ok(())
}

/// Checks that nobody got a key while someone else held it, or too soon after a failed attempt.
fn check_holders(subscription: &str, lane: &[Delivery]) -> Result<(), String> {
    for (one, next) in lane.iter().zip(lane.iter().skip(1)) {
        if one.end == End::None && next.granted < one.until {
            return Err(format!(
                "{} got it while {} held it",
                next.worker, one.worker
            ));
        }
        if next.attempt != one.attempt + 1 {
            continue;
        }
        let failed = match one.end {
            End::None => one.until,
            // The one that failed may have been a take that was cut off.
            _ => one.failed.unwrap_or(one.granted).min(one.until),
        };
        let wait = match subscription {
            "shares" => Duration::from_secs(1 << (one.attempt - 1)),
            _ => Duration::ZERO,
        };
        if next.granted < failed + wait {
            return Err(format!("{} got it too soon to try again", next.worker));
        }
    }
    Ok(())
}

/// Checks one key's deliveries, in the order they were granted, against its events: each
/// one's position, and whether it's poison.
fn check_lane(subscription: &str, queue: &[(i64, bool)], lane: &[Delivery]) -> Result<(), String> {
    check_holders(subscription, lane)?;
    // Where the key may be: past which event. An answer that got lost leaves both.
    let mut past = BTreeSet::from([0]);
    for delivery in lane {
        let last = *delivery.positions.last().ok_or("an empty delivery")?;
        if subscription != "bursts" && delivery.positions.len() != 1 {
            return Err(format!("{:?} came at once", delivery.positions));
        }
        // A poison event may have been skipped. Nothing else may be missing.
        past.retain(|past| {
            let due = queue
                .iter()
                .filter(|(at, _)| (past + 1..=last).contains(at));
            let mut due = due.filter(|(at, poison)| !poison || delivery.positions.contains(at));
            delivery
                .positions
                .iter()
                .all(|at| due.next().map(|due| due.0) == Some(*at))
                && due.next().is_none()
        });
        if past.is_empty() {
            return Err(format!("{:?} came out of order", delivery.positions));
        }
        match delivery.end {
            End::Acked => past = BTreeSet::from([last]),
            End::MaybeAcked => drop(past.insert(last)),
            End::None | End::Released => {}
        }
        if !(1..=MAX_ATTEMPTS).contains(&delivery.attempt) {
            return Err(format!("attempt {}", delivery.attempt));
        }
    }
    let missed = queue.iter().find(|(at, poison)| {
        !poison && !lane.iter().any(|delivery| delivery.positions.contains(at))
    });
    match missed {
        // A take that was cut off may have delivered it, but nobody could ack that.
        Some((at, _)) => Err(format!("{at} was never delivered")),
        None => Ok(()),
    }
}

async fn check_parked(world: &World) -> Result<(), String> {
    for parked in world.rows("SELECT * FROM system.key.parked").await {
        if parked["attempts"] != MAX_ATTEMPTS || parked["_appended_by"] != "switchboard" {
            return Err(format!("parked early: {parked}"));
        }
    }
    let left = world
        .rows("SELECT * FROM system.keys WHERE status <> 'idle'")
        .await;
    match left.first() {
        Some(key) => Err(format!("not idle: {key}")),
        None => Ok(()),
    }
}

fn position(event: &Value) -> i64 {
    event["_position"].as_i64().expect("a position")
}

fn time(value: &Value) -> Timestamp {
    value
        .as_str()
        .and_then(|text| text.parse().ok())
        .expect("a time")
}
