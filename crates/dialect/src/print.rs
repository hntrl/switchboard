//! Prints our AST as canonical SQL. Parsing the output gives the same AST back, which is
//! what lets the catalog store an event type as its statement.

use std::fmt::{self, Display, Formatter, Write};

use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::Parser;

use crate::ast::*;

impl Display for Statement {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::CreateEvent { event, schema } => {
                write!(f, "CREATE EVENT {} {schema}", event_name(&event.value))
            }
            Self::AddVersion {
                event,
                schema,
                upcast,
            } => {
                write!(f, "ALTER EVENT {} ADD {schema}", event_name(&event.value))?;
                if let Some(Upcast { from, items }) = upcast {
                    write!(f, " UPCAST FROM {from} AS SELECT {}", list(items))?;
                }
                Ok(())
            }
            Self::DropEvent { event } => write!(f, "DROP EVENT {}", event_name(&event.value)),
            Self::Insert(insert) => insert.fmt(f),
            Self::Select(select) => select.fmt(f),
        }
    }
}

impl Display for Schema {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "VERSION {} (", self.version)?;
        let mut separator = "";
        for column in &self.columns {
            write!(f, "{separator}{} {}", column.name, column.ty)?;
            if column.not_null {
                f.write_str(" NOT NULL")?;
            }
            if let Some(check) = &column.check {
                write!(f, " CHECK ({check})")?;
            }
            separator = ", ";
        }
        for columns in &self.unique {
            write!(f, "{separator}UNIQUE ({})", list(columns))?;
            separator = ", ";
        }
        f.write_char(')')?;
        match &self.description {
            Some(description) => write!(f, " DESCRIPTION {}", string(description)),
            None => Ok(()),
        }
    }
}

impl Display for Insert {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "INSERT INTO {}", event_name(&self.event.value))?;
        if !self.in_response_to.is_empty() {
            let ids: Vec<String> = self.in_response_to.iter().map(|id| string(id)).collect();
            write!(f, " IN RESPONSE TO ({})", list(&ids))?;
        }
        write!(f, " ({}) VALUES ", list(&self.columns))?;
        for (n, row) in self.rows.iter().enumerate() {
            let separator = if n == 0 { "" } else { ", " };
            write!(f, "{separator}({})", list(row))?;
        }
        Ok(())
    }
}

impl Display for InsertValue {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Literal(literal) => literal.fmt(f),
            Self::Array(items) => write!(f, "ARRAY[{}]", list(items)),
        }
    }
}

impl Display for Select {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "SELECT {} FROM {}", list(&self.items), list(&self.from))?;
        if let Some(alias) = &self.alias {
            write!(f, " AS {alias}")?;
        }
        if let Some(filter) = &self.filter {
            write!(f, " WHERE {filter}")?;
        }
        if !self.order_by.is_empty() {
            write!(f, " ORDER BY {}", list(&self.order_by))?;
        }
        match self.limit {
            Some(limit) => write!(f, " LIMIT {limit}"),
            None => Ok(()),
        }
    }
}

impl Display for SelectItem {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Wildcard => f.write_char('*'),
            Self::Expr { expr, alias: None } => expr.fmt(f),
            Self::Expr {
                expr,
                alias: Some(alias),
            } => write!(f, "{expr} AS {alias}"),
        }
    }
}

impl Display for Source {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Log => f.write_str("log"),
            Self::Event {
                name,
                version: None,
            } => f.write_str(&event_name(&name.value)),
            Self::Event {
                name,
                version: Some(version),
            } => write!(f, "{}@{version}", event_name(&name.value)),
            Self::Prefix(name) => write!(f, "{}.*", event_name(&name.value)),
        }
    }
}

impl Display for OrderBy {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        self.expr.fmt(f)?;
        if self.descending {
            f.write_str(" DESC")?;
        }
        match self.nulls_first {
            Some(true) => f.write_str(" NULLS FIRST"),
            Some(false) => f.write_str(" NULLS LAST"),
            None => Ok(()),
        }
    }
}

impl Display for Literal {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => f.write_str("NULL"),
            Self::Bool(true) => f.write_str("TRUE"),
            Self::Bool(false) => f.write_str("FALSE"),
            Self::Int(value) => value.fmt(f),
            // Debug always writes a point or an exponent, so it stays a DOUBLE.
            Self::Float(value) => write!(f, "{value:?}"),
            Self::String(value) => f.write_str(&string(value)),
        }
    }
}

impl Display for Expr {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match &*self.kind {
            ExprKind::Column { qualifier, name } => match qualifier {
                Some(qualifier) => write!(f, "{qualifier}.{name}"),
                None => name.fmt(f),
            },
            ExprKind::Literal(literal) => literal.fmt(f),
            ExprKind::Not(expr) => write!(f, "NOT {}", operand(expr)),
            ExprKind::Negate(expr) => write!(f, "-{}", operand(expr)),
            ExprKind::Binary { op, left, right } => {
                // A chain like `a AND b AND c` nests to the left. Printing it flat keeps
                // long chains inside the parser's nesting limit.
                match &*left.kind {
                    ExprKind::Binary { op: inner, .. } if inner == op && chains(*op) => {
                        left.fmt(f)?;
                    }
                    _ => f.write_str(&operand(left))?,
                }
                write!(f, " {} {}", op.sql(), operand(right))
            }
            ExprKind::IsNull { expr, negated } => {
                let not = if *negated { "NOT " } else { "" };
                write!(f, "{} IS {not}NULL", operand(expr))
            }
            ExprKind::In {
                expr,
                list: items,
                negated,
            } => {
                let not = if *negated { "NOT " } else { "" };
                write!(f, "{} {not}IN ({})", operand(expr), list(items))
            }
            ExprKind::EqAny { expr, array } => write!(f, "{} = ANY({array})", operand(expr)),
            ExprKind::Case {
                operand,
                branches,
                otherwise,
            } => {
                f.write_str("CASE")?;
                if let Some(operand) = operand {
                    write!(f, " {operand}")?;
                }
                for (when, then) in branches {
                    write!(f, " WHEN {when} THEN {then}")?;
                }
                if let Some(otherwise) = otherwise {
                    write!(f, " ELSE {otherwise}")?;
                }
                f.write_str(" END")
            }
            ExprKind::Cast { expr, ty } => write!(f, "CAST({expr} AS {ty})"),
            ExprKind::Call { function, args } => write!(f, "{}({})", function.name(), list(args)),
        }
    }
}

fn chains(op: BinaryOp) -> bool {
    use BinaryOp::*;
    matches!(
        op,
        Or | And | Add | Subtract | Multiply | JsonGet | JsonGetText
    )
}

/// `expr` as an operand: anything that isn't a single unit gets parentheses, so printing
/// never relies on precedence.
fn operand(expr: &Expr) -> String {
    match &*expr.kind {
        ExprKind::Literal(Literal::Int(value)) if *value < 0 => format!("({expr})"),
        ExprKind::Literal(Literal::Float(value)) if value.is_sign_negative() => {
            format!("({expr})")
        }
        ExprKind::Column { .. }
        | ExprKind::Literal(_)
        | ExprKind::Case { .. }
        | ExprKind::Cast { .. }
        | ExprKind::Call { .. } => expr.to_string(),
        _ => format!("({expr})"),
    }
}

impl Display for Name {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&ident(&self.value))
    }
}

/// An identifier, quoted only when it has to be.
pub fn ident(name: &str) -> String {
    if is_plain(name) && reads_as_column(name) {
        name.to_owned()
    } else {
        quoted(name)
    }
}

/// An event name. Every keyword is fine in one, so only the characters matter.
pub fn event_name(name: &str) -> String {
    let segments: Vec<String> = name
        .split('.')
        .map(|segment| {
            if is_plain(segment) {
                segment.to_owned()
            } else {
                quoted(segment)
            }
        })
        .collect();
    segments.join(".")
}

fn is_plain(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Whether the parser takes the bare word as a column wherever an expression can start.
/// `case`, `interval` and `null` are among those it doesn't.
fn reads_as_column(name: &str) -> bool {
    use sqlparser::ast::Expr as Parsed;
    let parses = |sql: &str, wanted: fn(&Parsed) -> bool| {
        Parser::new(&PostgreSqlDialect {})
            .try_with_sql(sql)
            .and_then(|mut parser| {
                let expr = parser.parse_expr()?;
                parser.expect_token(&sqlparser::tokenizer::Token::EOF)?;
                Ok(expr)
            })
            .is_ok_and(|expr| wanted(&expr))
    };
    !name.eq_ignore_ascii_case("unique")
        && parses(name, |e| matches!(e, Parsed::Identifier(_)))
        && parses(&format!("({name} = 1)"), |e| {
            matches!(e, Parsed::Nested(inner) if matches!(&**inner,
                Parsed::BinaryOp { left, .. } if matches!(**left, Parsed::Identifier(_))))
        })
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn string(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn list<T: Display>(items: &[T]) -> String {
    let items: Vec<String> = items.iter().map(T::to_string).collect();
    items.join(", ")
}
