//! Lowers `sqlparser`'s AST into ours. The match is deny by default: a node kind that isn't
//! listed fails with a diagnostic naming what was written.

use sqlparser::ast::{self, BinaryOperator, DataType, Spanned, UnaryOperator, Value};

use crate::ast::{BinaryOp, Builtin, Expr, ExprKind, Function, Literal, Name, OrderBy};
use crate::diagnostic::{Diagnostic, Location, Result};
use crate::types::{Scalar, Type};

/// Deep enough for any written query, shallow enough to recurse over on any stack.
const MAX_DEPTH: usize = 128;

pub fn expr(parsed: &ast::Expr) -> Result<Expr> {
    lower(parsed, 0)
}

fn lower(parsed: &ast::Expr, depth: usize) -> Result<Expr> {
    if depth > MAX_DEPTH {
        return Err(
            Diagnostic::new("this expression is nested too deeply", start(parsed))
                .hint("use `IN (…)` instead of a long chain of `OR`"),
        );
    }
    let lower = |parsed: &ast::Expr| lower(parsed, depth + 1);
    let kind = match parsed {
        ast::Expr::Nested(inner) => return lower(inner),
        ast::Expr::Identifier(name) => ExprKind::Column {
            qualifier: None,
            name: column_name(name)?,
        },
        ast::Expr::CompoundIdentifier(parts) => {
            let (name, before) = parts.split_last().ok_or_else(|| unsupported(parsed))?;
            let before = before.iter().map(|part| Ok(column_name(part)?.value));
            ExprKind::Column {
                qualifier: Some(Name {
                    value: before.collect::<Result<Vec<_>>>()?.join("."),
                    at: start(parsed),
                }),
                name: column_name(name)?,
            }
        }
        ast::Expr::Value(value) => ExprKind::Literal(literal(value)?),
        ast::Expr::UnaryOp { op, expr } => match (op, &**expr) {
            (UnaryOperator::Not, expr) => ExprKind::Not(lower(expr)?),
            (UnaryOperator::Minus, ast::Expr::Value(value)) => {
                ExprKind::Literal(negative(value).ok_or_else(|| unsupported(parsed))?)
            }
            (UnaryOperator::Minus, expr) => ExprKind::Negate(lower(expr)?),
            _ => return Err(unsupported(parsed)),
        },
        ast::Expr::BinaryOp { left, op, right } => ExprKind::Binary {
            op: binary_op(op)
                .ok_or_else(|| Diagnostic::new(format!("`{op}` isn't supported"), start(parsed)))?,
            left: lower(left)?,
            right: lower(right)?,
        },
        ast::Expr::IsNull(expr) => ExprKind::IsNull {
            expr: lower(expr)?,
            negated: false,
        },
        ast::Expr::IsNotNull(expr) => ExprKind::IsNull {
            expr: lower(expr)?,
            negated: true,
        },
        ast::Expr::In {
            expr,
            target: ast::InTarget::List(list),
            negated,
            global: false,
        } if !list.is_empty() => ExprKind::In {
            expr: lower(expr)?,
            list: list.iter().map(lower).collect::<Result<_>>()?,
            negated: *negated,
        },
        ast::Expr::Between {
            expr,
            negated,
            low,
            high,
        } => ExprKind::Between {
            expr: lower(expr)?,
            low: lower(low)?,
            high: lower(high)?,
            negated: *negated,
        },
        ast::Expr::Like {
            negated,
            any: false,
            expr,
            pattern,
            escape_char: None,
        }
        | ast::Expr::ILike {
            negated,
            any: false,
            expr,
            pattern,
            escape_char: None,
        } => ExprKind::Like {
            expr: lower(expr)?,
            pattern: lower(pattern)?,
            ignores_case: matches!(parsed, ast::Expr::ILike { .. }),
            negated: *negated,
        },
        ast::Expr::AnyOp {
            left,
            compare_op: BinaryOperator::Eq,
            right,
            is_some: false,
        } => ExprKind::EqAny {
            expr: lower(left)?,
            array: lower(right)?,
        },
        ast::Expr::Case {
            operand,
            conditions,
            else_result,
            ..
        } => ExprKind::Case {
            operand: operand.as_deref().map(lower).transpose()?,
            branches: conditions
                .iter()
                .map(|branch| Ok((lower(&branch.condition)?, lower(&branch.result)?)))
                .collect::<Result<_>>()?,
            otherwise: else_result.as_deref().map(lower).transpose()?,
        },
        ast::Expr::Cast {
            kind: ast::CastKind::Cast | ast::CastKind::DoubleColon,
            expr,
            data_type,
            format: None,
        } => ExprKind::Cast {
            expr: lower(expr)?,
            ty: data_type_at(data_type, start(parsed))?,
        },
        ast::Expr::Function(function) => call(function, parsed, lower)?,
        // These have a syntax of their own in SQL, so they aren't parsed as calls.
        ast::Expr::Trim {
            trim_where: None,
            trim_what: None,
            expr,
            trim_characters: None,
        } => built_in(Function::Trim, vec![lower(expr)?], parsed)?,
        ast::Expr::Substring {
            expr,
            substring_from: Some(from),
            substring_for,
            shorthand: false,
            ..
        } => {
            let args = [expr, from].into_iter().chain(substring_for);
            let args = args.map(|arg| lower(arg)).collect::<Result<_>>()?;
            built_in(Function::Substring, args, parsed)?
        }
        _ => return Err(unsupported(parsed)),
    };
    Ok(Expr {
        kind: Box::new(kind),
        at: start(parsed),
    })
}

/// One item of `ORDER BY`.
pub fn order_by(parsed: &ast::OrderByExpr) -> Result<OrderBy> {
    let ast::OrderByExpr {
        expr: by,
        options: ast::OrderByOptions { sort, nulls_first },
        with_fill: None,
    } = parsed
    else {
        return Err(Diagnostic::new(
            "`WITH FILL` isn't supported",
            start(&parsed.expr),
        ));
    };
    let descending = match sort {
        None | Some(ast::OrderBySort::Asc) => false,
        Some(ast::OrderBySort::Desc) => true,
        Some(ast::OrderBySort::Using(_)) => {
            return Err(
                Diagnostic::new("`ORDER BY … USING` isn't supported", start(by))
                    .hint("use `ASC` or `DESC`"),
            );
        }
    };
    Ok(OrderBy {
        expr: expr(by)?,
        descending,
        nulls_first: *nulls_first,
    })
}

fn call(
    call: &ast::Function,
    parsed: &ast::Expr,
    lower: impl Fn(&ast::Expr) -> Result<Expr>,
) -> Result<ExprKind> {
    let name = match &call.name.0[..] {
        [ast::ObjectNamePart::Identifier(name)] => column_name(name)?,
        _ => return Err(no_function(&call.name.to_string(), start(parsed))),
    };
    let function = Function::ALL.iter().find(|f| f.name() == name.value);
    let ast::Function {
        name: _,
        uses_odbc_syntax: false,
        parameters: ast::FunctionArguments::None,
        args: ast::FunctionArguments::List(list),
        within_group,
        filter: None,
        null_treatment: None,
        over: None,
    } = call
    else {
        return Err(unsupported(parsed));
    };
    if !within_group.is_empty() || list.duplicate_treatment.is_some() || !list.clauses.is_empty() {
        return Err(unsupported(parsed));
    }
    let Some(function) = function else {
        let arg = match &list.args[..] {
            [ast::FunctionArg::Unnamed(ast::FunctionArgExpr::Wildcard)] => None,
            [ast::FunctionArg::Unnamed(ast::FunctionArgExpr::Expr(arg))] => Some(lower(arg)?),
            _ => return Err(no_function(&name.value, start(parsed))),
        };
        return Ok(ExprKind::Aggregate { name, arg });
    };
    let args: Vec<Expr> = list
        .args
        .iter()
        .map(|arg| match arg {
            ast::FunctionArg::Unnamed(ast::FunctionArgExpr::Expr(arg)) => lower(arg),
            _ => Err(unsupported(parsed)),
        })
        .collect::<Result<_>>()?;
    built_in(*function, args, parsed)
}

fn built_in(function: Function, args: Vec<Expr>, parsed: &ast::Expr) -> Result<ExprKind> {
    let (usage, fits) = function.takes(args.len());
    if fits {
        return Ok(ExprKind::Call { function, args });
    }
    let problem = format!("it's `{}{usage}`", function.name());
    let problem = Diagnostic::new(problem, start(parsed));
    Err(match function {
        Function::Round => problem.hint("for two decimals, write `round(x * 100) / 100`"),
        _ => problem,
    })
}

/// `name` is neither a function nor an aggregate.
pub fn no_function(name: &str, at: Option<Location>) -> Diagnostic {
    let functions = Function::ALL.iter().map(|function| function.name());
    let aggregates = Builtin::ALL.iter().map(|aggregate| aggregate.name());
    let list = |names: Vec<&str>| format!("`{}`", names.join("`, `"));
    Diagnostic::new(format!("`{name}()` isn't supported"), at).hint(format!(
        "the functions are {}, and the aggregates {}",
        list(functions.collect()),
        list(aggregates.collect())
    ))
}

fn binary_op(op: &BinaryOperator) -> Option<BinaryOp> {
    Some(match op {
        BinaryOperator::Or => BinaryOp::Or,
        BinaryOperator::And => BinaryOp::And,
        BinaryOperator::Eq => BinaryOp::Eq,
        BinaryOperator::NotEq => BinaryOp::NotEq,
        BinaryOperator::Lt => BinaryOp::Lt,
        BinaryOperator::LtEq => BinaryOp::LtEq,
        BinaryOperator::Gt => BinaryOp::Gt,
        BinaryOperator::GtEq => BinaryOp::GtEq,
        BinaryOperator::Plus => BinaryOp::Add,
        BinaryOperator::Minus => BinaryOp::Subtract,
        BinaryOperator::Multiply => BinaryOp::Multiply,
        BinaryOperator::Divide => BinaryOp::Divide,
        BinaryOperator::Modulo => BinaryOp::Modulo,
        BinaryOperator::Arrow => BinaryOp::JsonGet,
        BinaryOperator::LongArrow => BinaryOp::JsonGetText,
        BinaryOperator::StringConcat => BinaryOp::Concat,
        _ => return None,
    })
}

pub fn literal(value: &ast::ValueWithSpan) -> Result<Literal> {
    let at = Location::known(value.span.start);
    match &value.value {
        Value::Null => Ok(Literal::Null),
        Value::Boolean(value) => Ok(Literal::Bool(*value)),
        Value::Number(digits, false) => number(digits)
            .ok_or_else(|| Diagnostic::new(format!("`{digits}` doesn't fit in a BIGINT"), at)),
        Value::SingleQuotedString(text) | Value::EscapedStringLiteral(text) => string(text, at),
        Value::DollarQuotedString(text) => string(&text.value, at),
        other => Err(Diagnostic::new(
            format!("the literal `{other}` isn't supported"),
            at,
        )),
    }
}

/// The literal `-<value>`, or `None` if `value` isn't a number.
pub fn negative(value: &ast::ValueWithSpan) -> Option<Literal> {
    match &value.value {
        Value::Number(digits, false) => number(&format!("-{digits}")),
        _ => None,
    }
}

/// Whole numbers are integers; a point or an exponent makes a `DOUBLE PRECISION`.
fn number(digits: &str) -> Option<Literal> {
    if digits.contains(['.', 'e', 'E']) {
        let value: f64 = digits.parse().ok()?;
        value.is_finite().then_some(Literal::Float(value))
    } else {
        digits.parse().ok().map(Literal::Int)
    }
}

fn string(text: &str, at: Option<Location>) -> Result<Literal> {
    if text.contains('\0') {
        return Err(Diagnostic::new("strings can't contain NUL", at));
    }
    Ok(Literal::String(text.to_owned()))
}

/// Longer names would be cut short, and could collide, in Postgres.
const MAX_NAME_BYTES: usize = 63;

/// Unquoted names fold to lower case, as in Postgres.
pub fn column_name(ident: &ast::Ident) -> Result<Name> {
    let at = Location::known(ident.span.start);
    let value = match ident.quote_style {
        None => ident.value.to_lowercase(),
        Some('"') => ident.value.clone(),
        Some(_) => return Err(Diagnostic::new("names take double quotes", at)),
    };
    if !is_name(&value) {
        return Err(Diagnostic::new(
            format!("a name is 1 to {MAX_NAME_BYTES} bytes, without NUL"),
            at,
        ));
    }
    Ok(Name { value, at })
}

/// Whether `value` can name a column, or one part of an event.
pub fn is_name(value: &str) -> bool {
    !value.is_empty() && !value.contains('\0') && value.len() <= MAX_NAME_BYTES
}

pub fn data_type_at(data_type: &DataType, at: Option<Location>) -> Result<Type> {
    let instead = match data_type {
        DataType::Text => return Ok(Type::Text),
        DataType::Int(None) | DataType::Integer(None) | DataType::Int4(None) => {
            return Ok(Type::Int);
        }
        DataType::BigInt(None) | DataType::Int8(None) => return Ok(Type::BigInt),
        DataType::DoublePrecision | DataType::Float8 => return Ok(Type::Double),
        DataType::Boolean | DataType::Bool => return Ok(Type::Boolean),
        DataType::Timestamp(None, ast::TimezoneInfo::Tz | ast::TimezoneInfo::WithTimeZone) => {
            return Ok(Type::Timestamptz);
        }
        DataType::Interval {
            fields: None,
            precision: None,
        } => return Ok(Type::Interval),
        DataType::JSONB => return Ok(Type::Jsonb),
        DataType::Array(ast::ArrayElemTypeDef::SquareBracket(item, None)) => {
            let scalar = match data_type_at(item, at)? {
                Type::Text => Scalar::Text,
                Type::Int => Scalar::Int,
                Type::BigInt => Scalar::BigInt,
                Type::Double => Scalar::Double,
                Type::Boolean => Scalar::Boolean,
                _ => {
                    return Err(
                        Diagnostic::new(format!("`{data_type}` isn't supported"), at)
                            .hint("use JSONB for lists of anything but text, numbers and booleans"),
                    );
                }
            };
            return Ok(Type::Array(scalar));
        }
        DataType::Varchar(_)
        | DataType::CharVarying(_)
        | DataType::Char(_)
        | DataType::Character(_)
        | DataType::String(_)
        | DataType::Uuid => "TEXT",
        DataType::SmallInt(_) | DataType::Int2(_) | DataType::TinyInt(_) => "INT",
        DataType::Numeric(_)
        | DataType::Decimal(_)
        | DataType::Real
        | DataType::Float(_)
        | DataType::Float4
        | DataType::Double(_) => "DOUBLE PRECISION",
        DataType::Timestamp(..) | DataType::Datetime(_) | DataType::Date => "TIMESTAMPTZ",
        DataType::JSON => "JSONB",
        _ => {
            return Err(
                Diagnostic::new(format!("the type `{data_type}` isn't supported"), at).hint(
                    "the types are TEXT, INT, BIGINT, DOUBLE PRECISION, BOOLEAN, TIMESTAMPTZ, \
                     INTERVAL, JSONB and arrays such as TEXT[]",
                ),
            );
        }
    };
    Err(
        Diagnostic::new(format!("the type `{data_type}` isn't supported"), at)
            .hint(format!("use {instead}")),
    )
}

/// Names the construct, with what to write instead where there's one answer.
fn unsupported(parsed: &ast::Expr) -> Diagnostic {
    let (what, hint) = match parsed {
        ast::Expr::Like { any: true, .. } | ast::Expr::ILike { any: true, .. } => {
            ("`LIKE ANY`", Some("write each pattern, joined by `OR`"))
        }
        ast::Expr::Like { .. } | ast::Expr::ILike { .. } => (
            "`ESCAPE`",
            Some("a backslash is the escape: `LIKE '100\\%'`"),
        ),
        ast::Expr::Trim { .. } => (
            "this form of `trim`",
            Some("`trim(text)` takes the spaces off both ends"),
        ),
        ast::Expr::Substring { .. } => (
            "this form of `substring`",
            Some("write `substring(text, start, length)`"),
        ),
        ast::Expr::Floor { .. } => ("`floor()`", Some("`round(x)` gives the nearest")),
        ast::Expr::Ceil { .. } => ("`ceil()`", Some("`round(x)` gives the nearest")),
        ast::Expr::SimilarTo { .. } => ("`SIMILAR TO`", None),
        ast::Expr::IsTrue(_) | ast::Expr::IsNotFalse(_) => {
            ("`IS TRUE`", Some("use the boolean itself"))
        }
        ast::Expr::IsFalse(_) | ast::Expr::IsNotTrue(_) => ("`IS FALSE`", Some("use `NOT`")),
        ast::Expr::IsDistinctFrom(..) | ast::Expr::IsNotDistinctFrom(..) => {
            ("`IS DISTINCT FROM`", Some("use `=` and `IS NULL`"))
        }
        ast::Expr::AnyOp { .. } => ("`ANY` with this operator", Some("use `x = ANY(array)`")),
        ast::Expr::AllOp { .. } => ("`ALL`", None),
        ast::Expr::Subquery(_)
        | ast::Expr::Exists { .. }
        | ast::Expr::In {
            target: ast::InTarget::Subquery(_),
            ..
        } => (
            "a subquery",
            Some("run it first, then use its values in this query"),
        ),
        ast::Expr::Interval(_) => (
            "`INTERVAL '…'`",
            Some("compare the column with a plain string: `x > '5 minutes'`"),
        ),
        ast::Expr::TypedString(_) => (
            "a typed string",
            Some("write the string alone; it takes the column's type"),
        ),
        ast::Expr::Array(_) => ("`ARRAY[…]` here", Some("use `x IN (…)`")),
        ast::Expr::Function(ast::Function { over: Some(_), .. }) => (
            "`OVER (…)`",
            Some("fold with `GROUP BY`; `latest_by_position(x)` gives the last value"),
        ),
        ast::Expr::Function(_) => ("this form of function call", None),
        _ => ("this expression", None),
    };
    let diagnostic = Diagnostic::new(format!("{what} isn't supported"), start(parsed));
    match hint {
        Some(hint) => diagnostic.hint(hint),
        None => diagnostic,
    }
}

fn start(parsed: &ast::Expr) -> Option<Location> {
    Location::known(parsed.span().start)
}
