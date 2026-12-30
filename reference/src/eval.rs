//! Evaluates bound expressions. Values are `Const`s, with SQL's three-valued logic.

use std::cmp::Ordering;

use serde_json::{Number, Value};
use switchboard_dialect::ast::{BinaryOp, Function};
use switchboard_dialect::bound::{Expr, ExprKind};
use switchboard_dialect::types::{Const, Type};

use crate::{Error, Result, Row};

/// Every operand is evaluated, even ones SQL could skip, so an error anywhere is reported.
pub fn eval(expr: &Expr, row: &Row) -> Result<Const> {
    Ok(match &*expr.kind {
        ExprKind::Column(key) => row[key].clone(),
        ExprKind::Const(value) => value.clone(),
        ExprKind::Not(inner) => boolean(holds(inner, row)?.map(|value| !value)),
        ExprKind::Negate(inner) => match eval(inner, row)? {
            Const::Int(value) => integer(value.checked_neg(), expr.ty)?,
            Const::Double(value) => Const::Double(-value),
            other => other,
        },
        ExprKind::Binary { op, left, right } => {
            binary(*op, &eval(left, row)?, &eval(right, row)?, expr.ty)?
        }
        ExprKind::IsNull { expr, negated } => {
            Const::Bool((eval(expr, row)? == Const::Null) != *negated)
        }
        ExprKind::In {
            expr,
            list,
            negated,
        } => {
            let value = eval(expr, row)?;
            let items = list.iter().map(|item| eval(item, row));
            let found = any_equal(&value, &items.collect::<Result<Vec<_>>>()?);
            boolean(found.map(|found| found != *negated))
        }
        ExprKind::EqAny { expr, array } => match (eval(expr, row)?, eval(array, row)?) {
            (value, Const::Array(items)) => boolean(any_equal(&value, &items)),
            _ => Const::Null,
        },
        ExprKind::Case {
            branches,
            otherwise,
        } => {
            let mut result = None;
            for (when, then) in branches {
                let (when, then) = (holds(when, row)?, eval(then, row)?);
                if when == Some(true) && result.is_none() {
                    result = Some(then);
                }
            }
            let otherwise = eval(otherwise, row)?;
            result.unwrap_or(otherwise)
        }
        ExprKind::Cast(inner) => cast(eval(inner, row)?, expr.ty)?,
        ExprKind::Like {
            expr,
            pattern,
            ignores_case,
            negated,
        } => match (eval(expr, row)?, eval(pattern, row)?) {
            (Const::Text(mut text), Const::Text(mut pattern)) => {
                if *ignores_case {
                    (text, pattern) = (lower(&text), lower(&pattern));
                }
                Const::Bool(like(&text, &pattern)? != *negated)
            }
            _ => Const::Null,
        },
        ExprKind::Call { function, args } => {
            let args = args.iter().map(|arg| eval(arg, row));
            call(*function, args.collect::<Result<Vec<_>>>()?)?
        }
        ExprKind::JsonbSet {
            target,
            path,
            value,
        } => match (eval(target, row)?, eval(value, row)?) {
            (Const::Json(target), Const::Json(value)) => {
                Const::Json(json_set(target, path, value)?)
            }
            _ => Const::Null,
        },
        ExprKind::ToJsonb(value) => {
            let value = eval(value, row)?.to_json();
            value.map_or(Const::Null, Const::Json)
        }
    })
}

/// A condition. `None` is NULL.
pub fn holds(expr: &Expr, row: &Row) -> Result<Option<bool>> {
    Ok(truth(&eval(expr, row)?))
}

fn truth(value: &Const) -> Option<bool> {
    match value {
        Const::Bool(value) => Some(*value),
        Const::Null => None,
        other => unreachable!("the binder checked this is a condition, got {other:?}"),
    }
}

fn boolean(value: Option<bool>) -> Const {
    value.map_or(Const::Null, Const::Bool)
}

fn binary(op: BinaryOp, left: &Const, right: &Const, ty: Type) -> Result<Const> {
    use BinaryOp as Op;
    match op {
        Op::And => {
            return Ok(boolean(match (truth(left), truth(right)) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            }));
        }
        Op::Or => {
            return Ok(boolean(match (truth(left), truth(right)) {
                (Some(true), _) | (_, Some(true)) => Some(true),
                (Some(false), Some(false)) => Some(false),
                _ => None,
            }));
        }
        _ => {}
    }
    if matches!(left, Const::Null) || matches!(right, Const::Null) {
        return Ok(Const::Null);
    }
    Ok(match op {
        Op::Eq => Const::Bool(equal(left, right)),
        Op::NotEq => Const::Bool(!equal(left, right)),
        Op::Lt => Const::Bool(compare(left, right).is_lt()),
        Op::LtEq => Const::Bool(compare(left, right).is_le()),
        Op::Gt => Const::Bool(compare(left, right).is_gt()),
        Op::GtEq => Const::Bool(compare(left, right).is_ge()),
        Op::Concat => match (left, right) {
            (Const::Text(left), Const::Text(right)) => Const::Text(format!("{left}{right}")),
            _ => unreachable!("the binder made both sides text"),
        },
        Op::JsonGet => {
            json_get(left, right).map_or(Const::Null, |value| Const::Json(value.clone()))
        }
        Op::JsonGetText => match json_get(left, right) {
            None | Some(Value::Null) => Const::Null,
            Some(Value::String(text)) => Const::Text(text.clone()),
            Some(value) => Const::Text(json_text(value)?),
        },
        Op::Add | Op::Subtract | Op::Multiply | Op::Divide | Op::Modulo => {
            arithmetic(op, left, right, ty)?
        }
        Op::And | Op::Or => unreachable!("returned above"),
    })
}

fn call(function: Function, args: Vec<Const>) -> Result<Const> {
    match function {
        Function::Coalesce | Function::Greatest | Function::Least => {
            let mut known = args.into_iter().filter(|arg| *arg != Const::Null);
            let found = match function {
                Function::Coalesce => known.next(),
                Function::Greatest => known.max_by(compare),
                _ => known.min_by(compare),
            };
            return Ok(found.unwrap_or(Const::Null));
        }
        Function::Nullif => {
            let is_same = !args.contains(&Const::Null) && equal(&args[0], &args[1]);
            let value = args.into_iter().next();
            return Ok(value.filter(|_| !is_same).unwrap_or(Const::Null));
        }
        _ if args.contains(&Const::Null) => return Ok(Const::Null),
        _ => {}
    }
    Ok(match (function, &args[..]) {
        (Function::Lower, [Const::Text(text)]) => Const::Text(lower(text)),
        (Function::Upper, [Const::Text(text)]) => Const::Text(text.chars().map(upper).collect()),
        (Function::Length, [Const::Text(text)]) => {
            Const::Int(text.chars().count().try_into().expect("a short text"))
        }
        (Function::Trim, [Const::Text(text)]) => Const::Text(text.trim_matches(' ').to_owned()),
        (Function::Substring, [Const::Text(text), Const::Int(start), length @ ..]) => {
            let end = match length {
                [Const::Int(length)] if *length < 0 => {
                    return Err(fails(format!("a substring {length} long")));
                }
                [Const::Int(length)] => start + length,
                _ => i64::MAX,
            };
            let within = (1..).zip(text.chars());
            let within = within.filter(|(n, _)| (*start..end).contains(n));
            Const::Text(within.map(|(_, c)| c).collect())
        }
        (Function::Round, [Const::Double(value)]) => Const::Double(value.round_ties_even()),
        _ => unreachable!("the binder checked the arguments of {function:?}: {args:?}"),
    })
}

/// Case changes one character for one, so `ß` has no upper case. `ᾳ` has one, though Rust gives
/// it two letters: the character it's the lower case of.
fn upper(c: char) -> char {
    let lower = |upper: &char| *upper != c && only(upper.to_lowercase()) == Some(c);
    let one = only(c.to_uppercase()).or_else(|| ('\u{1f88}'..='\u{1ffc}').find(lower));
    one.unwrap_or(c)
}

fn lower(text: &str) -> String {
    let lower = |c: char| match c {
        'İ' => 'i',
        c => only(c.to_lowercase()).unwrap_or(c),
    };
    text.chars().map(lower).collect()
}

fn only(mut chars: impl Iterator<Item = char>) -> Option<char> {
    chars.next().filter(|_| chars.next().is_none())
}

/// Whether `text` matches `pattern`, in which `%` is anything, `_` is one character, and a
/// backslash makes the next one plain.
fn like(text: &str, pattern: &str) -> Result<bool> {
    enum Part {
        Any,
        One,
        Is(char),
    }
    let mut parts = Vec::new();
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        parts.push(match c {
            '%' => Part::Any,
            '_' => Part::One,
            '\\' => Part::Is(
                chars
                    .next()
                    .ok_or_else(|| fails(format!("LIKE '{pattern}'")))?,
            ),
            c => Part::Is(c),
        });
    }
    let text: Vec<char> = text.chars().collect();
    // Whether what's been read of the pattern matches the first `n` characters.
    let mut matches = vec![false; text.len() + 1];
    matches[0] = true;
    for part in parts {
        let before = matches.clone();
        for n in 0..=text.len() {
            matches[n] = match part {
                Part::Any => before[n] || n > 0 && matches[n - 1],
                Part::One => n > 0 && before[n - 1],
                Part::Is(c) => n > 0 && before[n - 1] && text[n - 1] == c,
            };
        }
    }
    Ok(matches[text.len()])
}

fn arithmetic(op: BinaryOp, left: &Const, right: &Const, ty: Type) -> Result<Const> {
    use BinaryOp as Op;
    match (left, right) {
        (Const::Int(left), Const::Int(right)) => {
            let result = match op {
                Op::Add => left.checked_add(*right),
                Op::Subtract => left.checked_sub(*right),
                Op::Multiply => left.checked_mul(*right),
                Op::Divide => left.checked_div(*right),
                _ => left.checked_rem(*right),
            };
            integer(result, ty)
        }
        (Const::Double(left), Const::Double(right)) => {
            let result = match op {
                Op::Add => left + right,
                Op::Subtract => left - right,
                Op::Multiply => left * right,
                _ => left / right,
            };
            // Postgres refuses results that overflow, underflow or divide by zero.
            let underflows = result == 0.0
                && *left != 0.0
                && matches!(op, Op::Multiply | Op::Divide)
                && *right != 0.0;
            if !result.is_finite() || underflows {
                return Err(fails(format!("{left} {} {right}", op.sql())));
            }
            Ok(Const::Double(result))
        }
        _ => unreachable!("the binder made both sides the same number type"),
    }
}

pub fn integer(value: Option<i64>, ty: Type) -> Result<Const> {
    value
        .filter(|value| ty == Type::BigInt || i32::try_from(*value).is_ok())
        .map(Const::Int)
        .ok_or_else(|| fails(format!("no {ty} holds the result")))
}

fn fails(problem: String) -> Error {
    Error::MayFail(problem)
}

#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    reason = "what the casts mean"
)]
fn cast(value: Const, to: Type) -> Result<Const> {
    let text = match value {
        Const::Null => return Ok(Const::Null),
        Const::Int(value) if to == Type::Double => return Ok(Const::Double(value as f64)),
        Const::Int(value) if to == Type::Text => return Ok(Const::Text(value.to_string())),
        Const::Int(value) => return integer(Some(value), to),
        Const::Bool(value) if to == Type::Text => return Ok(Const::Text(value.to_string())),
        // 2^63 is exact as a double, and the first one no BIGINT holds.
        Const::Double(value) if value.abs() < 9_223_372_036_854_775_808.0 => {
            return integer(Some(value.round_ties_even() as i64), to);
        }
        Const::Text(text) => text,
        Const::Timestamptz(_) | Const::Interval(_) if to == Type::Text => {
            return Ok(from_json(&value.to_json().expect("not NULL"), Type::Text));
        }
        other => return Err(fails(format!("{other:?} as {to}"))),
    };
    // Postgres reads more spellings than these, so anything else may work.
    let read = match to {
        Type::Int | Type::BigInt => match text.parse() {
            Ok(value) => return integer(Some(value), to),
            Err(_) => None,
        },
        Type::Double => text
            .parse()
            .ok()
            .filter(|v: &f64| v.is_finite())
            .map(Const::Double),
        Type::Boolean => text.parse().ok().map(Const::Bool),
        _ => Const::from_text(&text, to).ok(),
    };
    read.ok_or_else(|| fails(format!("'{text}' as {to}")))
}

/// `value` as one of `items`, where a NULL might be a match.
fn any_equal(value: &Const, items: &[Const]) -> Option<bool> {
    if items.is_empty() {
        return Some(false);
    }
    if *value == Const::Null {
        return None;
    }
    if items.iter().any(|i| *i != Const::Null && equal(value, i)) {
        return Some(true);
    }
    (!items.contains(&Const::Null)).then_some(false)
}

fn equal(left: &Const, right: &Const) -> bool {
    match (left, right) {
        (Const::Json(left), Const::Json(right)) => json_equal(left, right),
        _ => compare(left, right).is_eq(),
    }
}

/// Orders two values of one type. Text goes by bytes.
pub fn compare(left: &Const, right: &Const) -> Ordering {
    match (left, right) {
        (Const::Bool(left), Const::Bool(right)) => left.cmp(right),
        (Const::Int(left), Const::Int(right)) | (Const::Interval(left), Const::Interval(right)) => {
            left.cmp(right)
        }
        (Const::Double(left), Const::Double(right)) => {
            left.partial_cmp(right).expect("doubles are finite")
        }
        (Const::Text(left), Const::Text(right)) => left.cmp(right),
        (Const::Timestamptz(left), Const::Timestamptz(right)) => left.cmp(right),
        (Const::Array(left), Const::Array(right)) => {
            let pairs = left.iter().zip(right).map(|(l, r)| compare(l, r));
            let first = { pairs }.find(|ordering| ordering.is_ne());
            first.unwrap_or_else(|| left.len().cmp(&right.len()))
        }
        _ => unreachable!("the binder checked these compare: {left:?}, {right:?}"),
    }
}

/// Whether two JSON values are the same, with `1` and `1.0` the same number.
pub fn json_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => {
            left.as_i64().zip(right.as_i64()).map_or_else(
                || left.as_f64() == right.as_f64(),
                |(left, right)| left == right,
            )
        }
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len() && left.iter().zip(right).all(|(l, r)| json_equal(l, r))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .all(|(key, l)| right.get(key).is_some_and(|r| json_equal(l, r)))
        }
        _ => left == right,
    }
}

/// Postgres's `jsonb_set`, which adds the last part of `path` if it isn't there.
fn json_set(mut target: Value, path: &[String], value: Value) -> Result<Value> {
    let Some((last, parents)) = path.split_last() else {
        return Ok(target);
    };
    if !target.is_object() && !target.is_array() {
        return Err(fails("a path in a value on its own".to_owned()));
    }
    let mut at = &mut target;
    for part in parents {
        let next = match at {
            Value::Object(map) => map.get_mut(part),
            Value::Array(items) => match place(part, items.len())? {
                Ok(n) => items.get_mut(n),
                Err(_) => None,
            },
            _ => None,
        };
        match next {
            Some(next) => at = next,
            None => return Ok(target),
        }
    }
    match at {
        Value::Object(map) => drop(map.insert(last.clone(), value)),
        Value::Array(items) => match place(last, items.len())? {
            Ok(n) => items[n] = value,
            Err(Ordering::Less) => items.insert(0, value),
            Err(_) => items.push(value),
        },
        _ => {}
    }
    Ok(target)
}

/// The item that `part` of a path names, or which side of the array it's off.
fn place(part: &str, len: usize) -> Result<Result<usize, Ordering>> {
    let index: i64 = part
        .parse()
        .map_err(|_| fails(format!("'{part}' in an array")))?;
    let len = i64::try_from(len).expect("a short array");
    let index = if index < 0 { index + len } else { index };
    Ok(match usize::try_from(index) {
        Err(_) => Err(Ordering::Less),
        Ok(_) if index >= len => Err(Ordering::Greater),
        Ok(n) => Ok(n),
    })
}

fn json_get<'a>(value: &'a Const, key: &Const) -> Option<&'a Value> {
    let Const::Json(value) = value else {
        unreachable!("the binder checked this is JSONB");
    };
    match key {
        Const::Text(key) => value.as_object()?.get(key),
        Const::Int(index) => {
            // As in Postgres, a value on its own reads as an array of one.
            let items = match value {
                Value::Array(items) => items.as_slice(),
                Value::Object(_) => return None,
                alone => std::slice::from_ref(alone),
            };
            // A negative index counts from the end.
            let len = i64::try_from(items.len()).ok()?;
            let index = if *index < 0 { index + len } else { *index };
            items.get(usize::try_from(index).ok()?)
        }
        _ => unreachable!("the binder only lets a string or a number through"),
    }
}

/// A JSON value as `jsonb` prints it: keys ordered by length, then by bytes.
fn json_text(value: &Value) -> Result<String> {
    Ok(match value {
        Value::Number(number) => number_text(number)?,
        Value::Array(items) => {
            let items = items.iter().map(json_text).collect::<Result<Vec<_>>>()?;
            format!("[{}]", items.join(", "))
        }
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by_key(|(key, _)| (key.len(), *key));
            let entries = entries.into_iter().map(|(key, value)| {
                let key = Value::from(key.as_str());
                Ok(format!("{key}: {}", json_text(value)?))
            });
            format!("{{{}}}", entries.collect::<Result<Vec<_>>>()?.join(", "))
        }
        other => other.to_string(),
    })
}

fn number_text(number: &Number) -> Result<String> {
    let text = number.to_string();
    if text.contains('e') {
        // Postgres writes every digit out, which nothing here needs.
        return Err(fails(format!("the text of {text}")));
    }
    Ok(text)
}

/// A stored value, read back as its column's type.
pub fn from_json(value: &Value, ty: Type) -> Const {
    let read = match (value, ty) {
        (_, Type::Jsonb) => Some(Const::Json(value.clone())),
        (Value::Bool(value), Type::Boolean) => Some(Const::Bool(*value)),
        (Value::Number(value), Type::Int | Type::BigInt) => value.as_i64().map(Const::Int),
        (Value::Number(value), Type::Double) => value.as_f64().map(Const::Double),
        (Value::String(text), Type::Text) => Some(Const::Text(text.clone())),
        (Value::String(text), Type::Timestamptz | Type::Interval) => {
            Const::from_text(text, ty).ok()
        }
        (Value::Array(items), Type::Array(item)) => {
            let items = items.iter().map(|value| from_json(value, item.into()));
            Some(Const::Array(items.collect()))
        }
        _ => None,
    };
    read.unwrap_or_else(|| unreachable!("INSERT stored {value} as {ty}"))
}
