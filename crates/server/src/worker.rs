//! The worker protocol: JSON-RPC over HTTP, one request per POST. Workers consume
//! subscriptions with it, and it never writes an event of theirs.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use switchboard_mcp_events::{Listeners, rpc};
use switchboard_store::{Error, Lease, Store};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::caller;

/// The lease named in the call isn't the worker's any more.
const LEASE_ENDED: i32 = -32001;

/// How often a waiting `take` looks for what this process isn't told of: events another
/// process appended, keys that went quiet, and leases that ran out.
const RECHECK: Duration = Duration::from_secs(1);

const MAX_KEYS: u32 = 100;
const MAX_LEASE: f64 = 24.0 * 60.0 * 60.0;
/// Under a minute, so a worker that's waiting still counts as online.
const MAX_WAIT: f64 = 30.0;

pub fn routes(listeners: Arc<Listeners>, stopping: CancellationToken) -> Router {
    Router::new()
        .route("/worker", post(call))
        .with_state(Worker {
            listeners,
            stopping,
        })
}

#[derive(Clone)]
struct Worker {
    listeners: Arc<Listeners>,
    stopping: CancellationToken,
}

#[derive(Deserialize)]
struct Request {
    #[serde(default)]
    id: Value,
    method: String,
    #[serde(default)]
    params: Value,
}

/// Durations are in seconds.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Take {
    subscription: String,
    #[serde(default = "one")]
    limit: u32,
    lease: f64,
    #[serde(default)]
    wait: f64,
}

fn one() -> u32 {
    1
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ack {
    lease: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Extend {
    lease: String,
    duration: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    lease: String,
    #[serde(default)]
    error: Option<String>,
}

async fn call(
    State(worker): State<Worker>,
    headers: HeaderMap,
    Json(request): Json<Request>,
) -> Json<Value> {
    let result = worker
        .answer(caller(&headers), &request.method, request.params)
        .await;
    let mut response = json!({ "jsonrpc": "2.0", "id": request.id });
    match result {
        Ok(result) => response["result"] = result,
        Err(error) => response["error"] = json!(error),
    }
    Json(response)
}

impl Worker {
    async fn answer(&self, name: &str, method: &str, params: Value) -> Result<Value, rpc::Error> {
        let store = self.listeners.store();
        match method {
            "subscriptions/take" => self.take(store, name, read(params)?).await,
            "subscriptions/ack" => {
                let Ack { lease } = read(params)?;
                store.ack(&lease).await.map_err(failed)?;
                Ok(json!({}))
            }
            "subscriptions/extend" => {
                let Extend { lease, duration } = read(params)?;
                let duration = lasting("duration", duration)?;
                let until = store.extend(&lease, duration).await.map_err(failed)?;
                Ok(json!({ "leased_until": until.to_string() }))
            }
            "subscriptions/release" => {
                let Release { lease, error } = read(params)?;
                let released = store.release(&lease, error.as_deref()).await;
                released.map_err(failed)?;
                Ok(json!({}))
            }
            method => Err(rpc::Error {
                code: rpc::METHOD_NOT_FOUND,
                message: format!("there's no method `{method}`"),
                data: Value::Null,
            }),
        }
    }

    async fn take(&self, store: &Store, name: &str, take: Take) -> Result<Value, rpc::Error> {
        if !(1..=MAX_KEYS).contains(&take.limit) {
            let problem = format!("`limit` has to be from 1 to {MAX_KEYS}");
            return Err(rpc::Error::invalid(problem));
        }
        if !(0.0..=MAX_WAIT).contains(&take.wait) {
            let problem = format!("`wait` has to be from 0 to {MAX_WAIT} seconds");
            return Err(rpc::Error::invalid(problem));
        }
        let duration = lasting("lease", take.lease)?;
        let deadline = Instant::now() + Duration::from_secs_f64(take.wait);
        let (mut appended, mut freed) = (store.appended(), store.freed());
        loop {
            appended.borrow_and_update();
            freed.borrow_and_update();
            let leases = store.take(name, &take.subscription, take.limit, duration);
            let leases = leases.await.map_err(failed)?;
            if !leases.is_empty() || Instant::now() >= deadline || self.stopping.is_cancelled() {
                let leases: Vec<Value> = leases.into_iter().map(to_json).collect();
                return Ok(json!({ "leases": leases }));
            }
            tokio::select! {
                _ = appended.changed() => {}
                _ = freed.changed() => {}
                () = tokio::time::sleep_until(deadline.min(Instant::now() + RECHECK)) => {}
                () = self.stopping.cancelled() => {}
            }
        }
    }
}

fn to_json(lease: Lease) -> Value {
    json!({
        "lease": lease.id,
        "token": lease.token,
        "key": lease.key,
        "origin": lease.origin,
        "options": lease.options,
        "attempt": lease.attempt,
        "leased_until": lease.leased_until.to_string(),
        "positions": lease.positions,
        "events": lease.events,
    })
}

fn read<T: DeserializeOwned>(params: Value) -> Result<T, rpc::Error> {
    serde_json::from_value(params).map_err(|error| rpc::Error::invalid(error.to_string()))
}

fn lasting(name: &str, seconds: f64) -> Result<Duration, rpc::Error> {
    if seconds > 0.0 && seconds <= MAX_LEASE {
        return Ok(Duration::from_secs_f64(seconds));
    }
    Err(rpc::Error::invalid(format!(
        "`{name}` has to be more than 0 and at most {MAX_LEASE} seconds"
    )))
}

fn failed(error: Error) -> rpc::Error {
    let code = match error {
        Error::Rejected(_) | Error::Rebuilding(_) => rpc::INVALID_PARAMS,
        Error::LeaseEnded => LEASE_ENDED,
        Error::Database(_) | Error::Pool(_) => rpc::INTERNAL,
    };
    rpc::Error {
        code,
        message: error.to_string(),
        data: Value::Null,
    }
}
