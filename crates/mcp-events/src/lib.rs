//! MCP Events (SEP-3415): listeners for attached servers, which are the only outbound
//! connections the layer makes, and the read-only `events/list`, `events/poll` and
//! `events/stream` surface over the log.

mod client;
mod listeners;
pub mod rpc;
mod schema;
pub mod surface;
mod webhook;

pub use listeners::{Config, Listeners};
