//! What both sides of MCP Events share.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The protocol revision the extension needs.
pub const PROTOCOL: &str = "2026-07-28";

/// The extension's name, in a server's capabilities.
pub const EXTENSION: &str = "io.modelcontextprotocol/events";

/// Ties each message of a push stream to its request, in `_meta`.
pub const SUBSCRIPTION_ID: &str = "io.modelcontextprotocol/subscriptionId";

pub const NOT_FOUND: i32 = -32023;
pub const FORBIDDEN: i32 = -32024;
pub const UNSUPPORTED: i32 = -32026;
pub const INVALID_PARAMS: i32 = -32602;
pub const METHOD_NOT_FOUND: i32 = -32601;
pub const INTERNAL: i32 = -32603;

/// A JSON-RPC error.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Error {
    pub code: i32,
    pub message: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub data: Value,
}

impl Error {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self {
            code: INVALID_PARAMS,
            message: message.into(),
            data: Value::Null,
        }
    }

    pub fn no_event(name: &str) -> Self {
        Self {
            code: NOT_FOUND,
            message: format!("there's no event `{name}`"),
            data: json!({ "kind": "event" }),
        }
    }

    /// `name` has a new version that isn't the old one with more columns.
    pub fn changed(name: &str) -> Self {
        Self {
            code: UNSUPPORTED,
            message: format!("`{name}` has changed: list the events again"),
            data: json!({ "feature": "payloadSchema", "reason": "schema_changed" }),
        }
    }
}
