//! Switchboard's SQL dialect: the only SQL parser in the workspace.
//!
//! `sqlparser` is only the front end. Its AST is lowered into ours by a deny-by-default
//! match, so anything not lowered fails with a diagnostic naming the construct. The dialect
//! has no statements yet: every statement is refused. The front end is `sqlparser`'s Postgres
//! dialect until our statements need their own `Dialect` hooks.

use std::fmt;

use sqlparser::ast::{self, Spanned};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::Parser;

/// A statement in our language. Empty until the first statement lands.
#[derive(Debug)]
pub enum Statement {}

/// Where a diagnostic points, 1-based like `sqlparser`'s locations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Location {
    pub line: u64,
    pub column: u64,
}

/// An error for the caller, usually an agent: what went wrong and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub message: String,
    pub at: Option<Location>,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.at {
            Some(at) => write!(f, "{}:{}: {}", at.line, at.column, self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for Diagnostic {}

/// Parses `sql` into our statements, or the first diagnostic.
pub fn parse(sql: &str) -> Result<Vec<Statement>, Diagnostic> {
    let parsed = Parser::parse_sql(&PostgreSqlDialect {}, sql).map_err(|e| Diagnostic {
        message: e.to_string(),
        at: None,
    })?;
    parsed.iter().map(lower).collect()
}

fn lower(statement: &ast::Statement) -> Result<Statement, Diagnostic> {
    let message = match statement {
        ast::Statement::Update(_) => "`UPDATE` isn't supported: the log is append-only",
        ast::Statement::Delete(_) => "`DELETE` isn't supported: the log is append-only",
        ast::Statement::Truncate(_) => "`TRUNCATE` isn't supported: the log is append-only",
        ast::Statement::Merge(_) => "`MERGE` isn't supported: the log is append-only",
        _ => "this statement isn't supported yet",
    };
    let start = statement.span().start;
    Err(Diagnostic {
        message: message.to_owned(),
        at: (start.line > 0).then_some(Location {
            line: start.line,
            column: start.column,
        }),
    })
}
