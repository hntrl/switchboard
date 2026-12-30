use std::fmt;

use deadpool_postgres::PoolError;
use switchboard_dialect::ast::Statement;
use switchboard_dialect::{Diagnostic, SqlState};

#[derive(Debug)]
pub enum Error {
    /// The caller's statement can't run. The diagnostic says what to change.
    Rejected(Diagnostic),
    /// The statement reads a projection that has yet to catch up. It can run once that has.
    Rebuilding(Diagnostic),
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

    /// Why it failed.
    pub fn code(&self) -> SqlState {
        match self {
            Self::Rejected(diagnostic) | Self::Rebuilding(diagnostic) => diagnostic.code.clone(),
            Self::LeaseEnded => SqlState::LEASE_EXPIRED,
            Self::Database(error) | Self::Pool(PoolError::Backend(error)) => {
                match error.as_db_error() {
                    Some(db) => SqlState::from_postgres(db.code().code()),
                    None if matches!(self, Self::Pool(_)) => SqlState::CANNOT_CONNECT,
                    None => SqlState::CONNECTION_FAILURE,
                }
            }
            Self::Pool(_) => SqlState::CANNOT_CONNECT,
        }
    }

    /// Whether Postgres can't be used at all just now: it's gone, stopping, starting or full.
    pub(crate) fn is_outage(&self) -> bool {
        let code = self.code();
        let class = code.as_str().get(..2);
        class.is_some_and(|class| ["08", "53", "57"].contains(&class))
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
    /// such as text too long for a `UNIQUE` index. 23502 is an upcast's NULL in a `NOT NULL`
    /// column.
    fn from(error: tokio_postgres::Error) -> Self {
        match error.as_db_error() {
            Some(db) => {
                let code = db.code().code();
                if !code.starts_with("22") && !code.starts_with("54") && code != "23502" {
                    return Self::Database(error);
                }
                let code = SqlState::from_postgres(code);
                Self::Rejected(Diagnostic::new(db.message(), None).code(code))
            }
            None => Self::Database(error),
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
            Self::Rejected(diagnostic) | Self::Rebuilding(diagnostic) => diagnostic.fmt(f),
            Self::LeaseEnded => f.write_str("this lease has ended"),
            Self::Database(error) => match error.as_db_error() {
                Some(db) => write!(f, "Postgres: {}", db.message()),
                None => write!(f, "Postgres: {error}"),
            },
            Self::Pool(PoolError::Backend(error)) if error.as_db_error().is_some() => {
                let problem = error.as_db_error().map_or("", |db| db.message());
                write!(f, "couldn't get a Postgres connection: {problem}")
            }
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
