use std::fmt;

use deadpool_postgres::PoolError;
use switchboard_dialect::Diagnostic;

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
            Self::Rejected(diagnostic) | Self::Rebuilding(diagnostic) => diagnostic.fmt(f),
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
