//! SQLSTATE codes: why something failed, as Postgres and the SQL standard number it.

use std::borrow::Cow;
use std::fmt;

/// A code that's been published never changes its meaning. For a failure that no standard code
/// fits, add one that starts with `SB`: the standard leaves classes from `I` to `Z` to us.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlState(Cow<'static, str>);

macro_rules! codes {
    ($($name:ident $code:literal $condition:literal)*) => {
        impl SqlState {
    /// A statement that's refused. Whoever ran it gets the error, so this isn't recorded.
    pub(crate) const REFUSED: Self = Self(Cow::Borrowed("42000"));

            $(pub const $name: Self = Self(Cow::Borrowed($code));)*

            /// The codes in the docs, each with Postgres's name for it.
            pub const DOCUMENTED: &[(Self, &str)] = &[$((Self::$name, $condition)),*];
        }
    };
}

// From Postgres's errcodes.txt, except the ones that start with `SB`, which are ours. The
// reference page for `system.error` has the same list.
codes! {
    CANNOT_CONNECT "08001" "sqlclient_unable_to_establish_sqlconnection"
    CONNECTION_FAILURE "08006" "connection_failure"
    PROTOCOL_VIOLATION "08P01" "protocol_violation"
    NUMERIC_VALUE_OUT_OF_RANGE "22003" "numeric_value_out_of_range"
    NULL_VALUE_NOT_ALLOWED "22004" "null_value_not_allowed"
    INVALID_DATETIME_FORMAT "22007" "invalid_datetime_format"
    DATETIME_FIELD_OVERFLOW "22008" "datetime_field_overflow"
    DIVISION_BY_ZERO "22012" "division_by_zero"
    INVALID_TEXT_REPRESENTATION "22P02" "invalid_text_representation"
    UNTRANSLATABLE_CHARACTER "22P05" "untranslatable_character"
    NOT_NULL_VIOLATION "23502" "not_null_violation"
    EXTERNAL_ROUTINE_EXCEPTION "38000" "external_routine_exception"
    PROGRAM_LIMIT_EXCEEDED "54000" "program_limit_exceeded"
    LEASE_EXPIRED "SB001" "lease_expired"
}

impl SqlState {
    /// The code of an error that Postgres raised.
    pub fn from_postgres(code: &str) -> Self {
        Self(Cow::Owned(code.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SqlState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
