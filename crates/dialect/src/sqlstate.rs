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
    CONNECTION_REFUSED "08004" "sqlserver_rejected_establishment_of_sqlconnection"
    CONNECTION_FAILURE "08006" "connection_failure"
    PROTOCOL_VIOLATION "08P01" "protocol_violation"
    FEATURE_NOT_SUPPORTED "0A000" "feature_not_supported"
    NUMERIC_VALUE_OUT_OF_RANGE "22003" "numeric_value_out_of_range"
    NULL_VALUE_NOT_ALLOWED "22004" "null_value_not_allowed"
    INVALID_DATETIME_FORMAT "22007" "invalid_datetime_format"
    DATETIME_FIELD_OVERFLOW "22008" "datetime_field_overflow"
    DIVISION_BY_ZERO "22012" "division_by_zero"
    INVALID_PARAMETER_VALUE "22023" "invalid_parameter_value"
    INVALID_TEXT_REPRESENTATION "22P02" "invalid_text_representation"
    UNTRANSLATABLE_CHARACTER "22P05" "untranslatable_character"
    NOT_NULL_VIOLATION "23502" "not_null_violation"
    INVALID_AUTHORIZATION "28000" "invalid_authorization_specification"
    DEPENDENT_OBJECTS_STILL_EXIST "2BP01" "dependent_objects_still_exist"
    EXTERNAL_ROUTINE_EXCEPTION "38000" "external_routine_exception"
    REFUSED "42000" "syntax_error_or_access_rule_violation"
    UNDEFINED_OBJECT "42704" "undefined_object"
    PROGRAM_LIMIT_EXCEEDED "54000" "program_limit_exceeded"
    LEASE_EXPIRED "SB001" "lease_expired"
    EVENTS_MISSED "SB002" "events_missed"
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
