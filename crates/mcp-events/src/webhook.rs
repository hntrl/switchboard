//! Receives events from MCP servers that deliver by webhook, signed as Standard Webhooks.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use aws_lc_rs::hmac;
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::post;
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::{Value, json};
use switchboard_dialect::{Diagnostic, SqlState};
use switchboard_store::{Batch, Listener, Status};
use tokio::sync::mpsc;

use crate::client::{Client, Position, Subscription};
use crate::listeners::{Listeners, Trouble, arrival, terminated};

/// Where the service takes deliveries.
const PATH: &str = "/webhooks/mcp";
/// The lifetime to ask for. The server decides.
const TTL: Duration = Duration::from_secs(60 * 60);
/// How far a delivery's timestamp can be from now.
const TOLERANCE: i64 = 5 * 60;

/// The subscriptions deliveries can be for.
pub(crate) struct Receiver {
    callback: Option<String>,
    open: Mutex<Vec<Arc<Open>>>,
}

/// One subscription's receiving end. Its secret lasts as long as the process: after a
/// restart the listener subscribes again with a new one.
struct Open {
    /// The server's name for the subscription, once it's known.
    id: Mutex<Option<String>>,
    key: hmac::Key,
    /// Held while a delivery is stored, so that they go one at a time.
    listener: tokio::sync::Mutex<Listener>,
    trouble: mpsc::Sender<Trouble>,
}

/// Takes a subscription off the list when its listener stops.
struct Registered<'a>(&'a Receiver, Arc<Open>);

impl Drop for Registered<'_> {
    fn drop(&mut self) {
        lock(&self.0.open).retain(|open| !Arc::ptr_eq(open, &self.1));
    }
}

impl Receiver {
    pub fn new(public_url: Option<String>) -> Self {
        let callback = public_url.map(|url| format!("{}{PATH}", url.trim_end_matches('/')));
        Self {
            callback,
            open: Mutex::default(),
        }
    }

    /// The subscription that signed a delivery, or `None` if none did. `id` is what the
    /// server calls it, which on a first delivery may be news.
    fn signer(&self, id: &str, headers: &HeaderMap, body: &[u8]) -> Option<Arc<Open>> {
        let open = lock(&self.open);
        let signer = open.iter().find(|open| {
            let known = lock(&open.id);
            known.as_deref().is_none_or(|known| known == id) && signed(&open.key, headers, body)
        })?;
        lock(&signer.id).get_or_insert_with(|| id.to_owned());
        Some(signer.clone())
    }
}

impl Listeners {
    /// The endpoint MCP servers deliver to.
    pub fn webhooks(self: Arc<Self>) -> Router {
        Router::new().route(PATH, post(deliver)).with_state(self)
    }

    pub(crate) async fn webhook(
        &self,
        client: &Client,
        subscription: &Subscription,
        listener: &mut Listener,
    ) -> Result<(), Trouble> {
        let Some(callback) = &self.receiver.callback else {
            let problem = "the MCP server delivers this event only by webhook, and this service \
                           has no public URL";
            let problem = Diagnostic::new(problem, None);
            return Err(Trouble::Stop(problem.code(SqlState::FEATURE_NOT_SUPPORTED)));
        };
        let mut secret = [0; 32];
        SystemRandom::new()
            .fill(&mut secret)
            .expect("the system has randomness");
        let (trouble, mut troubles) = mpsc::channel(1);
        let open = Arc::new(Open {
            id: Mutex::default(),
            key: hmac::Key::new(hmac::HMAC_SHA256, &secret),
            listener: tokio::sync::Mutex::new(listener.clone()),
            trouble,
        });
        lock(&self.receiver.open).push(open.clone());
        let _registered = Registered(&self.receiver, open.clone());
        let secret = format!("whsec_{}", BASE64_STANDARD.encode(secret));
        loop {
            // Not held across the call: the server may deliver before it answers.
            let cursor = open.listener.lock().await.cursor.clone();
            let granted = client
                .subscribe(subscription, cursor.as_deref(), callback, &secret, TTL)
                .await?;
            *lock(&open.id) = Some(granted.id);
            let batch = Batch {
                events: Vec::new(),
                cursor: Some(granted.cursor),
                gap: granted.truncated,
            };
            {
                let mut open = open.listener.lock().await;
                self.receive(&mut open, batch).await?;
                listener.cursor.clone_from(&open.cursor);
            }
            self.report(listener, Status::Listening, None).await;
            let left = granted.refresh_before.map_or(TTL, |at| {
                Duration::try_from(at.duration_since(Timestamp::now())).unwrap_or_default()
            });
            // Halfway leaves time to try again.
            let refresh = tokio::time::sleep((left / 2).max(Duration::from_millis(500)));
            tokio::select! {
                () = refresh => {}
                Some(trouble) = troubles.recv() => {
                    if !matches!(trouble, Trouble::Retry(_)) {
                        // Best effort: without it the server stops at the grant's end.
                        let _ = client.unsubscribe(subscription, callback).await;
                    }
                    return Err(trouble);
                }
            }
        }
    }
}

/// Takes one delivery. It's stored before the answer says so.
async fn deliver(
    State(listeners): State<Arc<Listeners>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(id) = header(&headers, "x-mcp-subscription-id") else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    // Unknown may mean not yet: the server tries again.
    let Some(open) = listeners.receiver.signer(id, &headers, &body) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let batch = match body["type"].as_str() {
        Some("verification") => {
            return Json(json!({ "challenge": body["challenge"] })).into_response();
        }
        Some("terminated") => {
            // It's full only if the listener is already stopping.
            let _ = open.trouble.try_send(terminated(&body["error"]));
            return StatusCode::OK.into_response();
        }
        Some("gap") => Batch {
            events: Vec::new(),
            cursor: Some(body["cursor"].as_str().map(str::to_owned)),
            gap: true,
        },
        Some(_) => return StatusCode::OK.into_response(),
        None => match Position::deserialize(&body) {
            Ok(Position { cursor }) => Batch {
                cursor,
                events: vec![arrival(body)],
                gap: false,
            },
            Err(_) => return StatusCode::BAD_REQUEST.into_response(),
        },
    };
    let mut listener = open.listener.lock().await;
    match listeners.receive(&mut listener, batch).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(trouble) => {
            let _ = open.trouble.try_send(trouble);
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

/// Whether `key` signed this delivery, recently.
fn signed(key: &hmac::Key, headers: &HeaderMap, body: &[u8]) -> bool {
    let (Some(id), Some(timestamp), Some(signatures)) = (
        header(headers, "webhook-id"),
        header(headers, "webhook-timestamp"),
        header(headers, "webhook-signature"),
    ) else {
        return false;
    };
    let now = Timestamp::now().as_second();
    let recent = timestamp
        .parse::<i64>()
        .is_ok_and(|at| now.abs_diff(at) <= TOLERANCE.unsigned_abs());
    let message = [id.as_bytes(), b".", timestamp.as_bytes(), b".", body].concat();
    recent
        && signatures
            .split(' ')
            .filter_map(|signature| signature.strip_prefix("v1,"))
            .filter_map(|signature| BASE64_STANDARD.decode(signature).ok())
            .any(|signature| hmac::verify(key, &message, &signature).is_ok())
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delivery(key: &hmac::Key, at: i64, body: &str) -> HeaderMap {
        let tag = hmac::sign(key, format!("msg_1.{at}.{body}").as_bytes());
        let signature = format!("v1,AAAA v1,{}", BASE64_STANDARD.encode(tag));
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("webhook-id", "msg_1".to_owned()),
            ("webhook-timestamp", at.to_string()),
            ("webhook-signature", signature),
        ] {
            headers.insert(name, value.parse().expect("a header"));
        }
        headers
    }

    #[test]
    fn only_recent_signed_deliveries_count() {
        let key = hmac::Key::new(hmac::HMAC_SHA256, &[7; 32]);
        let other = hmac::Key::new(hmac::HMAC_SHA256, &[8; 32]);
        let now = Timestamp::now().as_second();
        let headers = delivery(&key, now, "{}");
        assert!(signed(&key, &headers, b"{}"));
        assert!(!signed(&other, &headers, b"{}"));
        assert!(!signed(&key, &headers, b"{ }"));
        assert!(!signed(&key, &delivery(&key, now - 301, "{}"), b"{}"));
        assert!(!signed(&key, &HeaderMap::new(), b"{}"));
    }
}
