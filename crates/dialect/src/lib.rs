//! Switchboard's SQL dialect: the only SQL parser in the workspace.
//!
//! [`parse`] turns text into our [`ast`]. `sqlparser` runs the parse, with a dialect of ours
//! whose hook reads our statements. `sqlparser`'s AST is lowered into ours by a
//! deny-by-default match and never leaves this crate. [`catalog`] holds every named resource
//! and the rules for changing it, and [`bind`] resolves a statement against it into
//! [`bound`], which is what gets compiled.

pub mod ast;
pub mod bind;
pub mod bound;
pub mod catalog;
mod commas;
mod cron;
mod delivery;
mod diagnostic;
mod dialect;
mod lower;
mod mcp;
mod parse;
mod print;
mod projections;
mod sqlstate;
pub mod types;

pub use cron::TICKED;
pub use diagnostic::{Diagnostic, Location};
pub use lower::is_name;
pub use parse::{data_type, expression, parse};
pub use print::{event_name, ident};
pub use sqlstate::SqlState;
