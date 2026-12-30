//! Expressions over the columns of a subquery named `e`.

use switchboard_dialect::ast::{BinaryOp, Function};
use switchboard_dialect::bound::{Expr, ExprKind};
use switchboard_dialect::types::{Const, Type};

use crate::{literal, output, quoted, to_text, type_name};

pub fn expr(bound: &Expr) -> String {
    match &*bound.kind {
        ExprKind::Column(key) => format!("e.{}", quoted(key)),
        ExprKind::Const(value) => constant(value, bound.ty),
        ExprKind::Not(inner) => format!("(NOT {})", expr(inner)),
        ExprKind::Negate(inner) => format!("(- {})", expr(inner)),
        ExprKind::Binary { op, left, right } => {
            // Text compares by bytes, whatever collation the database has.
            let sides = match op {
                BinaryOp::Lt | BinaryOp::LtEq | BinaryOp::Gt | BinaryOp::GtEq => {
                    (sort_key(left), sort_key(right))
                }
                _ => (expr(left), expr(right)),
            };
            format!("({} {} {})", sides.0, op.sql(), sides.1)
        }
        ExprKind::IsNull { expr: of, negated } => {
            let not = if *negated { "NOT " } else { "" };
            format!("({} IS {not}NULL)", expr(of))
        }
        ExprKind::In {
            expr: of,
            list,
            negated,
        } => {
            let not = if *negated { "NOT " } else { "" };
            let items: Vec<String> = list.iter().map(expr).collect();
            format!("({} {not}IN ({}))", expr(of), items.join(", "))
        }
        ExprKind::Like {
            expr: of,
            pattern,
            ignores_case,
            negated,
        } => {
            let not = if *negated { "NOT " } else { "" };
            match ignores_case {
                true => format!("({} {not}ILIKE {})", cased(of), cased(pattern)),
                false => format!("({} {not}LIKE {})", expr(of), expr(pattern)),
            }
        }
        ExprKind::EqAny { expr: of, array } => format!("({} = ANY({}))", expr(of), expr(array)),
        ExprKind::Case {
            branches,
            otherwise,
        } => {
            let branches: String = branches
                .iter()
                .map(|(when, then)| format!(" WHEN {} THEN {}", expr(when), expr(then)))
                .collect();
            format!("(CASE{branches} ELSE {} END)", expr(otherwise))
        }
        ExprKind::Cast(inner) if bound.ty == Type::Text => to_text(&expr(inner), inner.ty),
        ExprKind::Cast(inner) => format!("({})::{}", expr(inner), type_name(bound.ty)),
        ExprKind::Call { function, args } => call(*function, args),
        ExprKind::JsonbSet {
            target,
            path,
            value,
        } => {
            let path: Vec<String> = path.iter().map(|segment| literal(segment)).collect();
            format!(
                "jsonb_set({}, ARRAY[{}], {})",
                expr(target),
                path.join(", "),
                expr(value)
            )
        }
        ExprKind::ToJsonb(value) => output(value),
    }
}

fn call(function: Function, args: &[Expr]) -> String {
    let list = |arg: fn(&Expr) -> String| args.iter().map(arg).collect::<Vec<_>>().join(", ");
    let name = function.name();
    // A collation goes on to whatever uses the result, and two of them can't meet.
    match function {
        Function::Lower | Function::Upper => {
            format!("({name}({}) COLLATE \"default\")", list(cased))
        }
        Function::Greatest | Function::Least if args[0].ty == Type::Text => {
            format!("({name}({}) COLLATE \"default\")", list(sort_key))
        }
        // `trim` is syntax, and this is the function behind it.
        Function::Trim => format!("btrim({})", list(expr)),
        _ => format!("{name}({})", list(expr)),
    }
}

/// `bound` where its case matters. Upper and lower case are Unicode's, whatever collation the
/// database has.
fn cased(bound: &Expr) -> String {
    format!("({} COLLATE \"pg_c_utf8\")", expr(bound))
}

/// `bound` where its order matters.
pub fn sort_key(bound: &Expr) -> String {
    let key = expr(bound);
    if bound.ty == Type::Text {
        format!("({key} COLLATE \"C\")")
    } else {
        key
    }
}

pub fn constant(value: &Const, ty: Type) -> String {
    let text = match value {
        Const::Null => "NULL".to_owned(),
        Const::Bool(value) => value.to_string(),
        Const::Int(value) => literal(&value.to_string()),
        Const::Double(value) => literal(&format!("{value:?}")),
        Const::Text(value) => literal(value),
        Const::Json(value) => literal(&value.to_string()),
        Const::Array(items) => {
            let Type::Array(item) = ty else {
                unreachable!("an array isn't {ty}");
            };
            let items: Vec<String> = items.iter().map(|v| constant(v, item.into())).collect();
            format!("ARRAY[{}]", items.join(", "))
        }
        Const::Timestamptz(_) | Const::Interval(_) => match value.to_json().expect("not NULL") {
            serde_json::Value::String(text) => literal(&text),
            other => unreachable!("{ty} constants are written as strings, got {other}"),
        },
    };
    // `->` picks its key or index form by type, so constants always say theirs.
    format!("{text}::{}", type_name(ty))
}
