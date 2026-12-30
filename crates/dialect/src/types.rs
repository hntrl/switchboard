//! Column types and constants of those types.

use std::fmt;

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use serde_json::Value as Json;

use crate::sqlstate::SqlState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Type {
    Text,
    Int,
    BigInt,
    Double,
    Boolean,
    Timestamptz,
    Interval,
    Jsonb,
    Array(Scalar),
}

/// What an array can hold. Anything richer is `JSONB`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scalar {
    Text,
    Int,
    BigInt,
    Double,
    Boolean,
}

impl From<Scalar> for Type {
    fn from(scalar: Scalar) -> Self {
        match scalar {
            Scalar::Text => Self::Text,
            Scalar::Int => Self::Int,
            Scalar::BigInt => Self::BigInt,
            Scalar::Double => Self::Double,
            Scalar::Boolean => Self::Boolean,
        }
    }
}

impl Type {
    pub fn is_integer(self) -> bool {
        matches!(self, Self::Int | Self::BigInt)
    }

    pub fn is_number(self) -> bool {
        self.is_integer() || self == Self::Double
    }

    /// Whether `<`, `>` and `ORDER BY` work on it.
    pub fn is_ordered(self) -> bool {
        !matches!(self, Self::Jsonb | Self::Array(_))
    }

    /// It as the item of an array, if arrays of it exist.
    pub fn scalar(self) -> Option<Scalar> {
        Some(match self {
            Self::Text => Scalar::Text,
            Self::Int => Scalar::Int,
            Self::BigInt => Scalar::BigInt,
            Self::Double => Scalar::Double,
            Self::Boolean => Scalar::Boolean,
            _ => return None,
        })
    }

    /// Whether every value of `self` converts to `to` without loss, so it happens implicitly.
    pub fn widens_to(self, to: Self) -> bool {
        matches!(
            (self, to),
            (Self::Int, Self::BigInt | Self::Double) | (Self::BigInt, Self::Double)
        )
    }

    /// Whether `CAST` is allowed. `TEXT` casts fail at run time on text that doesn't fit.
    pub fn casts_to(self, to: Self) -> bool {
        self == to
            || (self.is_number() && to.is_number())
            || (to == Self::Text
                && matches!(
                    self,
                    Self::Int | Self::BigInt | Self::Boolean | Self::Timestamptz | Self::Interval
                ))
            || (self == Self::Text
                && (to.is_number() || matches!(to, Self::Boolean | Self::Timestamptz)))
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Text => "TEXT",
            Self::Int => "INT",
            Self::BigInt => "BIGINT",
            Self::Double => "DOUBLE PRECISION",
            Self::Boolean => "BOOLEAN",
            Self::Timestamptz => "TIMESTAMPTZ",
            Self::Interval => "INTERVAL",
            Self::Jsonb => "JSONB",
            Self::Array(scalar) => return write!(f, "{}[]", Type::from(*scalar)),
        })
    }
}

/// A constant. Its type is carried beside it, because `Null` has every type and `Int` holds
/// both integer types.
#[derive(Debug, Clone, PartialEq)]
pub enum Const {
    Null,
    Bool(bool),
    Int(i64),
    Double(f64),
    Text(String),
    Timestamptz(Timestamp),
    /// Whole seconds.
    Interval(i64),
    Json(Json),
    Array(Vec<Const>),
}

/// Longer than any delay or age worth writing, and far inside Postgres's range.
const MAX_INTERVAL_SECONDS: i64 = 100 * 366 * 24 * 60 * 60;

/// Why a value isn't of a type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invalid(pub SqlState, pub String);

impl Invalid {
    fn text(problem: String) -> Self {
        Self(SqlState::INVALID_TEXT_REPRESENTATION, problem)
    }
}

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.1)
    }
}

impl Const {
    /// Reads a string literal written where a `ty` is expected. Only the types SQL can't
    /// write any other way take strings.
    pub fn from_text(text: &str, ty: Type) -> Result<Self, Invalid> {
        match ty {
            Type::Text => Ok(Self::Text(text.to_owned())),
            Type::Timestamptz => timestamptz(text).map(Self::Timestamptz).ok_or_else(|| {
                let problem = format!(
                    "'{text}' isn't a timestamp: write '2026-01-31T09:30:00Z', or \
                     '2026-01-31' for midnight UTC"
                );
                Invalid(SqlState::INVALID_DATETIME_FORMAT, problem)
            }),
            Type::Interval => interval(text).map(Self::Interval).ok_or_else(|| {
                let problem = format!("'{text}' isn't an interval: write '5 minutes', '1 hour 30 minutes' or '01:30:00'");
                Invalid(SqlState::INVALID_DATETIME_FORMAT, problem)
            }),
            Type::Jsonb => match serde_json::from_str(text) {
                Ok(json) if has_nul(&json) => Err(Invalid(
                    SqlState::UNTRANSLATABLE_CHARACTER,
                    "JSON strings can't contain \\u0000".to_owned(),
                )),
                Ok(json) => Ok(Self::Json(json)),
                Err(error) => Err(Invalid::text(format!(
                    "'{text}' isn't JSON ({error}): a JSON string needs its own double quotes"
                ))),
            },
            _ => Err(Invalid::text(format!("expected {ty}, got a string"))),
        }
    }

    /// Reads a JSON value as a `ty`.
    pub fn from_json(value: Json, ty: Type) -> Result<Self, Invalid> {
        let shown = |value: &Json| match value {
            Json::Array(_) => "an array".to_owned(),
            Json::Object(_) => "an object".to_owned(),
            value => value.to_string(),
        };
        match (ty, value) {
            (_, Json::Null) => Ok(Self::Null),
            (Type::Jsonb, value) => Ok(Self::Json(value)),
            (Type::Boolean, Json::Bool(value)) => Ok(Self::Bool(value)),
            (Type::Int | Type::BigInt, Json::Number(number)) => integer(&number)
                .filter(|n| ty == Type::BigInt || i32::try_from(*n).is_ok())
                .map(Self::Int)
                .ok_or_else(|| {
                    let whole = number.as_f64().is_some_and(|value| value.fract() == 0.0);
                    let code = match whole {
                        true => SqlState::NUMERIC_VALUE_OUT_OF_RANGE,
                        false => SqlState::INVALID_TEXT_REPRESENTATION,
                    };
                    Invalid(code, format!("got {number}"))
                }),
            (Type::Double, Json::Number(number)) => number
                .as_f64()
                .map(Self::Double)
                .ok_or_else(|| Invalid::text(format!("got {number}"))),
            (Type::Array(item), Json::Array(items)) => items
                .into_iter()
                .map(|value| match Self::from_json(value, item.into())? {
                    Self::Null => Err(Invalid(
                        SqlState::NULL_VALUE_NOT_ALLOWED,
                        "arrays can't hold null".to_owned(),
                    )),
                    value => Ok(value),
                })
                .collect::<Result<_, _>>()
                .map(Self::Array),
            (Type::Text | Type::Timestamptz, Json::String(text)) => Self::from_text(&text, ty),
            (_, value) => Err(Invalid::text(format!("got {}", shown(&value)))),
        }
    }

    /// How the value is stored in an event's `data`, and shown. One value has one spelling,
    /// which is what `UNIQUE` compares. Times and intervals are spelled as Postgres does, with
    /// 24 hours always a day. `NULL` isn't stored.
    pub fn to_json(&self) -> Option<Json> {
        Some(match self {
            Self::Null | Self::Json(Json::Null) => return None,
            Self::Bool(value) => (*value).into(),
            Self::Int(value) => (*value).into(),
            // Adding zero turns -0.0 into 0.0.
            Self::Double(value) => (*value + 0.0).into(),
            Self::Text(value) => value.as_str().into(),
            Self::Timestamptz(value) => {
                value.strftime("%Y-%m-%d %H:%M:%S%.f+00").to_string().into()
            }
            Self::Interval(seconds) => interval_text(*seconds).into(),
            Self::Json(value) => value.clone(),
            Self::Array(values) => values.iter().map(Self::to_json).collect(),
        })
    }
}

/// JSON Schema counts 1.0 as an integer.
#[expect(
    clippy::cast_possible_truncation,
    reason = "checked to be whole and in range"
)]
fn integer(number: &serde_json::Number) -> Option<i64> {
    number.as_i64().or_else(|| {
        let value = number.as_f64()?;
        (value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0).then_some(value as i64)
    })
}

fn timestamptz(text: &str) -> Option<Timestamp> {
    let at = match text.parse::<Timestamp>() {
        Ok(at) => at,
        Err(_) => Date::strptime("%Y-%m-%d", text)
            .ok()?
            .to_zoned_datetime(TimeZone::UTC)
            .ok()?
            .timestamp(),
    };
    // Postgres keeps microseconds and has no year 0.
    let at = Timestamp::from_microsecond(at.as_microsecond()).ok()?;
    (at.to_zoned_datetime(TimeZone::UTC).year() >= 1).then_some(at)
}

fn interval_text(seconds: i64) -> String {
    let (days, rest) = (seconds / 86400, seconds % 86400);
    let time = format!("{:02}:{:02}:{:02}", rest / 3600, rest / 60 % 60, rest % 60);
    let day = if days == 1 { "day" } else { "days" };
    match (days, rest) {
        (0, _) => time,
        (_, 0) => format!("{days} {day}"),
        _ => format!("{days} {day} {time}"),
    }
}

/// `[<n> <unit> …] [<hours>:<minutes>:<seconds>]`, in seconds.
fn interval(text: &str) -> Option<i64> {
    let mut words: Vec<&str> = text.split_whitespace().collect();
    let mut total: i64 = 0;
    if let Some(time) = words.pop_if(|word| word.contains(':')) {
        let parts: Vec<u32> = time
            .split(':')
            .map(|part| part.parse().ok())
            .collect::<Option<_>>()?;
        let [hours, minutes @ ..60, seconds @ ..60] = parts[..] else {
            return None;
        };
        total = i64::from(hours) * 3600 + i64::from(minutes * 60 + seconds);
    } else if words.is_empty() {
        return None;
    }
    if !words.len().is_multiple_of(2) {
        return None;
    }
    for pair in words.chunks(2) {
        let unit = match pair[1].to_ascii_lowercase().trim_end_matches('s') {
            "second" => 1,
            "minute" => 60,
            "hour" => 60 * 60,
            "day" => 24 * 60 * 60,
            _ => return None,
        };
        let count: u32 = pair[0].parse().ok()?;
        total = total.checked_add(i64::from(count) * unit)?;
    }
    (total <= MAX_INTERVAL_SECONDS).then_some(total)
}

/// Postgres can't store `\u0000`, in `jsonb` or in `text`.
fn has_nul(json: &Json) -> bool {
    match json {
        Json::String(text) => text.contains('\0'),
        Json::Array(items) => items.iter().any(has_nul),
        Json::Object(map) => map
            .iter()
            .any(|(key, value)| key.contains('\0') || has_nul(value)),
        Json::Null | Json::Bool(_) | Json::Number(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_value_that_doesnt_fit_has_postgres_code() {
        for (value, ty, code) in [
            (json!("two"), Type::Int, "22P02"),
            (json!(1.5), Type::BigInt, "22P02"),
            (json!(3_000_000_000_i64), Type::Int, "22003"),
            (json!(1e300), Type::BigInt, "22003"),
            (json!("someday"), Type::Timestamptz, "22007"),
            (json!([1, null]), Type::Array(Scalar::Int), "22004"),
        ] {
            let refused = Const::from_json(value.clone(), ty).expect_err("doesn't fit");
            assert_eq!(refused.0.as_str(), code, "{value}");
        }
    }
}
