//! The Postgres log and everything stored beside it: the single writer and insert path, the
//! catalog, subscription keys and leases, and projector state.
//!
//! `events` knows nothing about subscriptions, leases, targets or MCP; `cargo xtask
//! boundaries` enforces that.

pub mod events;
