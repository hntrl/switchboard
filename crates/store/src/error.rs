use std::fmt;

use deadpool_postgres::PoolError;
use switchboard_dialect::{Diagnostic, SqlState};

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
