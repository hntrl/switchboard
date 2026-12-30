//! A client for one MCP server's events, over streamable HTTP: JSON-RPC in a POST, answered
//! with JSON or a stream of server-sent events.

use std::fmt;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use futures_util::{Stream, StreamExt, stream};
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use sse_stream::SseStream;
use switchboard_dialect::ast::Secret;
use switchboard_dialect::{Diagnostic, SqlState};

use crate::rpc::{self, EXTENSION, PROTOCOL};

/// How long a server has to answer, except to keep a stream open.
const TIMEOUT: Duration = Duration::from_secs(30);

/// The most events to ask for at once.
const MAX_EVENTS: u64 = 100;

/// Why a call failed.
#[derive(Debug)]
pub enum Fault {
    /// The server's own answer.
    Refused(rpc::Error),
    /// No usable answer: it couldn't be reached, or it isn't speaking the protocol.
    Failed(SqlState, String),
}

impl Fault {
    pub(crate) fn malformed(problem: impl Into<String>) -> Self {
        Self::Failed(SqlState::PROTOCOL_VIOLATION, problem.into())
    }

    pub fn code(&self) -> SqlState {
        match self {
            Self::Refused(error) => match error.code {
                rpc::NOT_FOUND => SqlState::UNDEFINED_OBJECT,
                rpc::FORBIDDEN => SqlState::INVALID_AUTHORIZATION,
                rpc::INVALID_PARAMS => SqlState::INVALID_PARAMETER_VALUE,
                rpc::METHOD_NOT_FOUND | rpc::UNSUPPORTED => SqlState::FEATURE_NOT_SUPPORTED,
                _ => SqlState::CONNECTION_REFUSED,
            },
            Self::Failed(code, _) => code.clone(),
        }
    }

    /// What it says, with its code.
    pub(crate) fn diagnostic(&self) -> Diagnostic {
        Diagnostic::new(self.to_string(), None).code(self.code())
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(error) => write!(f, "the MCP server said: {}", error.message),
            Self::Failed(_, problem) => f.write_str(problem),
        }
    }
}

impl From<reqwest::Error> for Fault {
    fn from(error: reqwest::Error) -> Self {
        // `error` alone says only which step failed.
        let error = error.without_url();
        let mut text = format!("couldn't reach the MCP server: {error}");
        let mut source = std::error::Error::source(&error);
        while let Some(cause) = source {
            text = format!("{text}: {cause}");
            source = cause.source();
        }
        let code = if error.is_connect() {
            SqlState::CANNOT_CONNECT
        } else {
            SqlState::CONNECTION_FAILURE
        };
        Self::Failed(code, text)
    }
}

pub type Result<T, E = Fault> = std::result::Result<T, E>;

/// An event type, from `events/list`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Descriptor {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub delivery: Vec<String>,
    #[serde(default)]
    pub input_schema: Value,
    #[serde(default)]
    pub payload_schema: Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Occurrence {
    pub event_id: String,
    #[serde(default)]
    pub timestamp: String,
    #[serde(default)]
    pub data: Map<String, Value>,
}

/// Where a message leaves its subscription.
#[derive(Debug, Deserialize)]
pub struct Position {
    /// Absent, or null when the type has no replay.
    #[serde(default, deserialize_with = "present")]
    pub cursor: Option<Option<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    /// Each is an [`Occurrence`], if it can be read.
    pub events: Vec<Value>,
    pub cursor: Option<String>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default)]
    pub next_poll_ms: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Grant {
    pub id: String,
    /// Null for no expiry.
    pub refresh_before: Option<jiff::Timestamp>,
    pub cursor: Option<String>,
    #[serde(default)]
    pub truncated: bool,
}

/// Tells a null field from an absent one.
fn present<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

/// What to listen to: an event type, with arguments.
#[derive(Debug, Clone)]
pub struct Subscription {
    pub event: Descriptor,
    pub arguments: Map<String, Value>,
}

/// The messages of a response, until it ends.
pub type Messages = Pin<Box<dyn Stream<Item = Result<Value>> + Send>>;

pub struct Client {
    http: reqwest::Client,
    url: String,
    token: Option<Secret>,
    next_id: AtomicU64,
}

impl Client {
    pub fn new(http: reqwest::Client, url: String, token: Option<Secret>) -> Self {
        Self {
            http,
            url,
            token,
            next_id: AtomicU64::new(1),
        }
    }

    /// Every event type the server offers, or an error if it offers none.
    pub async fn list(&self) -> Result<Vec<Descriptor>> {
        #[derive(Deserialize)]
        struct Discovered {
            capabilities: Value,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Listed {
            events: Vec<Descriptor>,
            next_cursor: Option<String>,
        }
        let discovered: Discovered = self.call("server/discover", json!({}), &[]).await?;
        if discovered.capabilities["extensions"][EXTENSION].is_null() {
            return Err(Fault::Failed(
                SqlState::FEATURE_NOT_SUPPORTED,
                "the MCP server doesn't offer MCP Events".to_owned(),
            ));
        }
        let mut events = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let params = cursor
                .as_ref()
                .map_or(json!({}), |c| json!({ "cursor": c }));
            let page: Listed = self.call("events/list", params, &[]).await?;
            for event in page.events {
                // A type whose headers can't be sent can't be subscribed to.
                let usable = headers(&event.input_schema).is_ok();
                if usable
                    && !events
                        .iter()
                        .any(|other: &Descriptor| other.name == event.name)
                {
                    events.push(event);
                }
            }
            if page.next_cursor.is_none() || page.next_cursor == cursor {
                return Ok(events);
            }
            cursor = page.next_cursor;
        }
    }

    pub async fn poll(&self, to: &Subscription, cursor: Option<&str>) -> Result<Page> {
        let params = json!({
            "name": to.event.name,
            "arguments": to.arguments,
            "cursor": cursor,
            "maxEvents": MAX_EVENTS,
        });
        self.call("events/poll", params, &to.headers()).await
    }

    /// Opens a push stream. Its first message hasn't been checked.
    pub async fn stream(&self, to: &Subscription, cursor: Option<&str>) -> Result<Messages> {
        let params = json!({
            "name": to.event.name,
            "arguments": to.arguments,
            "cursor": cursor,
        });
        let headers = to.headers();
        timely(self.send("events/stream", params, &headers)).await
    }

    pub async fn subscribe(
        &self,
        to: &Subscription,
        cursor: Option<&str>,
        callback: &str,
        secret: &str,
        ttl: Duration,
    ) -> Result<Grant> {
        let params = json!({
            "name": to.event.name,
            "arguments": to.arguments,
            "delivery": { "mode": "webhook", "url": callback, "secret": secret },
            "cursor": cursor,
            "ttlMs": u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX),
        });
        self.call("events/subscribe", params, &to.headers()).await
    }

    pub async fn unsubscribe(&self, to: &Subscription, callback: &str) -> Result<()> {
        let params = json!({
            "name": to.event.name,
            "arguments": to.arguments,
            "delivery": { "mode": "webhook", "url": callback },
        });
        let done: Result<Value> = self.call("events/unsubscribe", params, &to.headers()).await;
        done.map(drop)
    }

    /// Opens a stream that says when the event types change. `None` if the server doesn't
    /// offer one.
    pub async fn changes(&self) -> Result<Option<Messages>> {
        let params = json!({ "notifications": { "eventsListChanged": true } });
        let opened = async {
            let mut messages = self.send("subscriptions/listen", params, &[]).await?;
            let first = messages.next().await.transpose()?.unwrap_or_default();
            let agreed = first["method"] == "notifications/subscriptions/acknowledged"
                && first["params"]["notifications"]["eventsListChanged"] == true;
            Ok(agreed.then_some(messages))
        };
        timely(opened).await
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        params: Value,
        headers: &[(String, String)],
    ) -> Result<T> {
        let answer = async {
            let mut messages = self.send(method, params, headers).await?;
            while let Some(message) = messages.next().await {
                if let Some(answer) = answer(message?) {
                    return answer;
                }
            }
            Err(Fault::malformed(format!(
                "the MCP server didn't answer {method}"
            )))
        };
        serde_json::from_value(timely(answer).await?).map_err(|error| {
            Fault::malformed(format!(
                "the MCP server's answer to {method} is malformed: {error}"
            ))
        })
    }

    async fn send(
        &self,
        method: &str,
        mut params: Value,
        headers: &[(String, String)],
    ) -> Result<Messages> {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": PROTOCOL,
            "io.modelcontextprotocol/clientInfo": {
                "name": "switchboard",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "io.modelcontextprotocol/clientCapabilities": { "extensions": { EXTENSION: {} } },
        });
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let body = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let mut request = self
            .http
            .post(&self.url)
            .header(ACCEPT, "application/json, text/event-stream")
            .header("mcp-protocol-version", PROTOCOL)
            .header("mcp-method", method);
        if let Some(token) = &self.token {
            request = request.bearer_auth(token.reveal());
        }
        for (name, value) in headers {
            request = request.header(name, header_value(value));
        }
        let response = request.json(&body).send().await?;
        let status = response.status();
        let content_type = response.headers().get(CONTENT_TYPE);
        let content_type = content_type.and_then(|value| value.to_str().ok());
        if content_type.is_some_and(|value| value.starts_with("text/event-stream")) {
            let events = SseStream::from_bytes_stream(response.bytes_stream());
            let messages = events.filter_map(async |event| match event {
                Ok(event) => event.data.filter(|data| !data.is_empty()).map(|data| {
                    serde_json::from_str(&data).map_err(|error| {
                        Fault::malformed(format!(
                            "the MCP server sent a malformed message: {error}"
                        ))
                    })
                }),
                Err(error) => {
                    let problem = format!("the stream broke: {error}");
                    Some(Err(Fault::Failed(SqlState::CONNECTION_FAILURE, problem)))
                }
            });
            return Ok(Box::pin(messages));
        }
        match serde_json::from_slice(&response.bytes().await?) {
            Ok(message) if status.is_success() || answer(Value::clone(&message)).is_some() => {
                Ok(Box::pin(stream::iter([Ok(message)])))
            }
            _ => {
                let code = match status.as_u16() {
                    401 | 403 => SqlState::INVALID_AUTHORIZATION,
                    200..300 => SqlState::PROTOCOL_VIOLATION,
                    _ => SqlState::CONNECTION_REFUSED,
                };
                let problem = format!("the MCP server answered HTTP {status}");
                Err(Fault::Failed(code, problem))
            }
        }
    }
}

impl Subscription {
    /// The headers that mirror the parameters, for servers' gateways.
    fn headers(&self) -> Vec<(String, String)> {
        let annotated = headers(&self.event.input_schema).unwrap_or_default();
        let mirrored = annotated.into_iter().filter_map(|(path, header)| {
            let mut steps = path.iter();
            let first = self.arguments.get(steps.next()?)?;
            let value = match steps.try_fold(first, |value, step| value.get(step))? {
                Value::String(text) => text.clone(),
                value @ (Value::Bool(_) | Value::Number(_)) => value.to_string(),
                _ => return None,
            };
            Some((format!("Mcp-Param-{header}"), value))
        });
        [("Mcp-Name".to_owned(), self.event.name.clone())]
            .into_iter()
            .chain(mirrored)
            .collect()
    }
}

/// The result or error in `message`, or `None` for a notification.
pub fn answer(mut message: Value) -> Option<Result<Value>> {
    if message["error"].is_object() {
        let error = serde_json::from_value(message["error"].take());
        return Some(Err(match error {
            Ok(error) => Fault::Refused(error),
            Err(error) => Fault::malformed(format!("the MCP server's error is malformed: {error}")),
        }));
    }
    message.get_mut("result").map(|result| Ok(result.take()))
}

async fn timely<T>(call: impl Future<Output = Result<T>>) -> Result<T> {
    let late = |_| {
        let problem = "the MCP server took too long to answer".to_owned();
        Fault::Failed(SqlState::CONNECTION_FAILURE, problem)
    };
    tokio::time::timeout(TIMEOUT, call).await.map_err(late)?
}

/// Each `x-mcp-header` of an `inputSchema`: the path of its property, and the header's name.
/// Fails if any can't be sent.
fn headers(schema: &Value) -> Result<Vec<(Vec<String>, String)>, ()> {
    fn walk(
        schema: &Value,
        path: &mut Vec<String>,
        found: &mut Vec<(Vec<String>, String)>,
    ) -> Result<(), ()> {
        if let Some(header) = schema.get("x-mcp-header") {
            let header = header.as_str().filter(|name| is_token(name)).ok_or(())?;
            let is_scalar = matches!(
                schema["type"].as_str(),
                Some("string" | "integer" | "boolean")
            );
            let taken = found
                .iter()
                .any(|(_, other)| other.eq_ignore_ascii_case(header));
            if path.is_empty() || !is_scalar || taken {
                return Err(());
            }
            found.push((path.clone(), header.to_owned()));
        }
        for (name, property) in schema["properties"].as_object().into_iter().flatten() {
            path.push(name.clone());
            walk(property, path, found)?;
            path.pop();
        }
        Ok(())
    }
    let mut found = Vec::new();
    walk(schema, &mut Vec::new(), &mut found)?;
    Ok(found)
}

fn is_token(name: &str) -> bool {
    let token = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c);
    !name.is_empty() && name.chars().all(token)
}

/// Text that a header can't carry as it is goes as Base64.
fn header_value(text: &str) -> String {
    let plain = text.chars().all(|c| matches!(c, ' '..='~'))
        && text.trim() == text
        && !(text.starts_with("=?base64?") && text.ends_with("?="));
    if plain {
        text.to_owned()
    } else {
        format!("=?base64?{}?=", BASE64_STANDARD.encode(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_carry_any_text() {
        assert_eq!(header_value("clock-tick"), "clock-tick");
        assert_eq!(header_value(" x"), "=?base64?IHg=?=");
        assert_eq!(header_value("é"), "=?base64?w6k=?=");
        assert_eq!(
            header_value("=?base64?eA==?="),
            "=?base64?PT9iYXNlNjQ/ZUE9PT89?="
        );
    }

    #[test]
    fn annotated_arguments_become_headers() {
        let schema = json!({ "properties": {
            "repo": { "type": "string", "x-mcp-header": "Repo" },
            "page": { "properties": { "size": { "type": "integer", "x-mcp-header": "Size" } } },
        } });
        let event = json!({ "name": "push", "delivery": ["poll"], "inputSchema": schema });
        let arguments = json!({ "repo": "a/b", "page": { "size": 5 } });
        let subscription = Subscription {
            event: serde_json::from_value(event).expect("a descriptor"),
            arguments: arguments.as_object().expect("an object").clone(),
        };
        let pair = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        assert_eq!(
            subscription.headers(),
            [
                pair("Mcp-Name", "push"),
                pair("Mcp-Param-Repo", "a/b"),
                pair("Mcp-Param-Size", "5"),
            ]
        );
        for bad in [
            json!({ "properties": { "a": { "type": "string", "x-mcp-header": "a b" } } }),
            json!({ "properties": { "a": { "type": "object", "x-mcp-header": "A" } } }),
            json!({ "properties": {
                "a": { "type": "string", "x-mcp-header": "A" },
                "b": { "type": "string", "x-mcp-header": "a" },
            } }),
        ] {
            assert!(headers(&bad).is_err(), "{bad}");
        }
    }
}
