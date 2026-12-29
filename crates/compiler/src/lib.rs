//! Compiles the dialect's typed AST to Postgres SQL. User SQL never reaches Postgres as
//! written: everything this crate emits comes from `switchboard_dialect`'s AST.
