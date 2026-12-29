//! Switchboard's SQL dialect: the only SQL parser in the workspace.
//!
//! [`parse`] turns text into our [`ast`]. `sqlparser` supplies the tokens and the expression
//! parser; its AST is lowered into ours by a deny-by-default match and never leaves this
//! crate. [`catalog`] holds event types and the rules for changing them, and [`bind`]
//! resolves a statement against them into [`bound`], which is what gets compiled.

pub mod ast;
pub mod bind;
pub mod bound;
pub mod catalog;
mod diagnostic;
mod lower;
mod mcp;
mod parse;
mod print;
pub mod types;

pub use diagnostic::{Diagnostic, Location};
pub use lower::is_name;
pub use parse::parse;
pub use print::{event_name, ident};
