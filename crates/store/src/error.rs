use std::fmt;

use deadpool_postgres::PoolError;
use switchboard_dialect::Diagnostic;
use switchboard_dialect::ast::Statement;

#[derive(Debug)]
pub enum Error {
    /// The caller's statement can't run. The diagnostic says what to change.
    Rejected(Diagnostic),
    /// The worker's lease ran out, or was acked or released.
    LeaseEnded,
    /// Postgres failed, or couldn't be reached.
    Database(tokio_postgres::Error),
    Pool(PoolError),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    pub(crate) fn rejected(message: impl Into<String>) -> Self {
        Self::Rejected(Diagnostic::new(message, None))
    }
}

impl From<Diagnostic> for Error {
    fn from(diagnostic: Diagnostic) -> Self {
        Self::Rejected(diagnostic)
    }
}

impl From<tokio_postgres::Error> for Error {
    /// SQLSTATE class 22 is a value the statement can't handle, such as text that isn't a
    /// number in a cast, or a division by zero. Class 54 is one of Postgres's size limits,
    /// such as text too long for a `UNIQUE` index.
    fn from(error: tokio_postgres::Error) -> Self {
        match error.as_db_error() {
            Some(db) if matches!(&db.code().code()[..2], "22" | "54") => {
                Self::rejected(db.message())
            }
            _ => Self::Database(error),
        }
    }
}

impl From<PoolError> for Error {
    fn from(error: PoolError) -> Self {
        Self::Pool(error)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rejected(diagnostic) => diagnostic.fmt(f),
            Self::LeaseEnded => f.write_str("this lease has ended"),
            Self::Database(error) => match error.as_db_error() {
                Some(db) => write!(f, "Postgres: {}", db.message()),
                None => write!(f, "Postgres: {error}"),
            },
            Self::Pool(error) => write!(f, "couldn't get a Postgres connection: {error}"),
        }
    }
}

impl std::error::Error for Error {}

/// Why a call failed. Nothing in it took effect.
#[derive(Debug)]
pub struct Failure {
    /// The statement that failed, counted from 1. `None` if it was the call's only one, or none
    /// of them.
    pub statement: Option<usize>,
    pub error: Error,
}

impl Failure {
    /// The one at `index` of `statements` failed.
    pub fn at(statements: &[Statement], index: usize, error: Error) -> Self {
        Self {
            statement: (statements.len() > 1).then_some(index + 1),
            error,
        }
    }
}

impl<E: Into<Error>> From<E> for Failure {
    fn from(error: E) -> Self {
        Self {
            statement: None,
            error: error.into(),
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error.fmt(f)?;
        match self.statement {
            Some(n) => write!(
                f,
                "\nstatement {n} failed, so nothing in this call took effect"
            ),
            None => Ok(()),
        }
    }
}

impl std::error::Error for Failure {}
