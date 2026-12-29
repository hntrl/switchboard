//! Expressions over the columns of a subquery named `e`.

use switchboard_dialect::ast::BinaryOp;
use switchboard_dialect::bound::{Expr, ExprKind};
use switchboard_dialect::types::{Const, Type};

use crate::{literal, output, quoted, type_name};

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
        ExprKind::Cast(inner) => format!("({})::{}", expr(inner), type_name(bound.ty)),
        ExprKind::Coalesce(args) => {
            let args: Vec<String> = args.iter().map(expr).collect();
            format!("COALESCE({})", args.join(", "))
        }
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
