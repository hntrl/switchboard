//! Prints our AST as canonical SQL. Parsing the output gives the same AST back, which is
//! what lets the catalog store an event type as its statement.

use std::fmt::{self, Display, Formatter, Write};

use sqlparser::keywords::ALL_KEYWORDS;

use crate::ast::*;
use crate::catalog::EventType;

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
            Self::AttachMcpServer {
                server,
                url,
                listen,
                token,
                auto_refresh,
            } => {
                let server = event_name(&server.value);
                write!(f, "ATTACH MCP SERVER {server} URL {}", string(url))?;
                if !listen.is_empty() {
                    write!(f, " LISTEN {}", list(listen))?;
                }
                if let Some(token) = token {
                    write!(f, " TOKEN {token}")?;
                }
                if *auto_refresh {
                    f.write_str(" AUTO REFRESH ON")?;
                }
                Ok(())
            }
            Self::RefreshMcpServer { server } => {
                write!(f, "ALTER MCP SERVER {} REFRESH", event_name(&server.value))
            }
            Self::SetAutoRefresh { server, on } => {
                let server = event_name(&server.value);
                let on = if *on { "ON" } else { "OFF" };
                write!(f, "ALTER MCP SERVER {server} AUTO REFRESH {on}")
            }
            Self::SetMcpToken { server, token } => {
                let server = event_name(&server.value);
                write!(f, "ALTER MCP SERVER {server} TOKEN {token}")
            }
            Self::DetachMcpServer { server } => {
                write!(f, "DETACH MCP SERVER {}", event_name(&server.value))
            }
            Self::CreateTargetType {
                if_not_exists,
                target_type,
            } => {
                let guard = if *if_not_exists { "IF NOT EXISTS " } else { "" };
                write!(f, "CREATE TARGET TYPE {guard}{target_type}")
            }
            Self::DropTargetType { target_type } => {
                write!(f, "DROP TARGET TYPE {}", resource(target_type))
            }
            Self::CreateTarget {
                target,
                ty,
                options,
            } => {
                write!(
                    f,
                    "CREATE TARGET {} TYPE {}",
                    resource(target),
                    resource(ty)
                )?;
                if !options.is_empty() {
                    write!(f, " OPTIONS {}", settings(options))?;
                }
                Ok(())
            }
            Self::AlterTarget { target, options } => {
                write!(
                    f,
                    "ALTER TARGET {} OPTIONS {}",
                    resource(target),
                    settings(options)
                )
            }
            Self::DropTarget { target } => write!(f, "DROP TARGET {}", resource(target)),
            Self::CreateSubscription(subscription) => {
                write!(f, "CREATE SUBSCRIPTION {subscription}")
            }
            Self::AlterSubscription(subscription) => {
                write!(f, "ALTER SUBSCRIPTION {subscription}")
            }
            Self::DropSubscription { subscription } => {
                write!(f, "DROP SUBSCRIPTION {}", resource(subscription))
            }
            Self::ResumeKey { subscription, key } => {
                write!(f, "RESUME KEY {} {}", resource(subscription), string(key))
            }
            Self::SkipEvent {
                subscription,
                key,
                position,
            } => {
                let subscription = resource(subscription);
                write!(f, "SKIP EVENT {subscription} {} AT {position}", string(key))
            }
            Self::CreateProjection { projection, query } => {
                write!(f, "CREATE PROJECTION {} AS {query}", resource(projection))
            }
            Self::AlterProjection { projection, query } => {
                write!(f, "ALTER PROJECTION {} AS {query}", resource(projection))
            }
            Self::DropProjection { projection } => {
                write!(f, "DROP PROJECTION {}", resource(projection))
            }
            Self::CreateAggregate(aggregate) => write!(f, "CREATE AGGREGATE {aggregate}"),
            Self::Insert(insert) => insert.fmt(f),
            Self::Select(select) => select.fmt(f),
        }
    }
}

impl Display for Listen {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&event_name(&self.event.value))?;
        if self.arguments.is_empty() {
            return Ok(());
        }
        write!(f, " {}", settings(&self.arguments))
    }
}

/// `(name = value, …)`
fn settings<T: Display>(options: &[(Name, T)]) -> String {
    let options: Vec<String> = options.iter().map(|(n, v)| format!("{n} = {v}")).collect();
    format!("({})", list(&options))
}

impl Display for TargetType {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{} VERSION {}", resource(&self.name), self.version)?;
        for (of, options) in [
            ("TARGET", &self.target_options),
            ("SUBSCRIPTION", &self.subscription_options),
        ] {
            if !options.is_empty() {
                write!(f, " {of} OPTIONS ({})", list(options))?;
            }
        }
        Ok(())
    }
}

impl Display for OptionDef {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.name, self.ty)?;
        if self.not_null {
            f.write_str(" NOT NULL")?;
        }
        match &self.default {
            Some(default) => write!(f, " DEFAULT {default}"),
            None => Ok(()),
        }
    }
}

impl Display for Aggregate {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}({} {}) (STATE = {}, INIT = {}, STEP = {})",
            resource(&self.name),
            self.row,
            list(&self.from),
            self.state,
            self.init,
            string(&self.step.to_string())
        )
    }
}

impl Display for Subscription {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{} AS {}", resource(&self.name), self.query)?;
        if !self.partition_by.is_empty() {
            write!(f, " PARTITION BY {}", list(&self.partition_by))?;
        }
        if let Some(seconds) = self.coalesce_after {
            write!(f, " COALESCE AFTER {seconds} SECONDS")?;
        }
        write!(f, " MAX ATTEMPTS {}", self.max_attempts)?;
        let Retry { after, up_to } = self.retry;
        write!(f, " RETRY AFTER {after} SECONDS UP TO {up_to} SECONDS")?;
        if let Some(position) = self.from_position {
            write!(f, " FROM POSITION {position}")?;
        }
        match &self.deliver_to {
            DeliverTo::Target(target) => write!(f, " DELIVER TO {}", resource(target))?,
            DeliverTo::Current(_) => f.write_str(" DELIVER TO CURRENT")?,
        }
        if !self.options.is_empty() {
            write!(f, " WITH {}", settings(&self.options))?;
        }
        Ok(())
    }
}

impl Display for OptionValue {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Constant(value) => write!(f, "{value}"),
            Self::Column(name) => write!(f, "{name}"),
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

/// The CREATE EVENT that would make `event` as its latest version stands.
pub(crate) fn definition(event: &EventType) -> String {
    let version = event.latest();
    let columns = version.columns.iter().map(|column| {
        let not_null = if column.not_null { " NOT NULL" } else { "" };
        let check = column.check.as_ref();
        let check = check.map_or(String::new(), |check| format!(" CHECK ({})", check.text));
        format!("{} {}{not_null}{check}", ident(&column.name), column.ty)
    });
    let unique = version.unique.iter().map(|columns| {
        let columns: Vec<String> = columns.iter().map(|column| ident(column)).collect();
        format!("UNIQUE ({})", list(&columns))
    });
    let elements: Vec<String> = columns.chain(unique).collect();
    let description = version.description.as_ref();
    let description = description.map_or(String::new(), |d| format!(" DESCRIPTION {}", string(d)));
    format!(
        "CREATE EVENT {} VERSION {} ({}){description}",
        event_name(&event.name),
        version.number,
        list(&elements)
    )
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
        let distinct = if self.distinct { "DISTINCT " } else { "" };
        let (items, from) = (list(&self.items), list(&self.from));
        write!(f, "SELECT {distinct}{items} FROM {from}")?;
        if let Some(alias) = &self.alias {
            write!(f, " AS {alias}")?;
        }
        if let Some(join) = &self.join {
            let left = if join.is_left { "LEFT " } else { "" };
            write!(f, " {left}JOIN {}", join.source)?;
            if let Some(alias) = &join.alias {
                write!(f, " AS {alias}")?;
            }
            write!(f, " ON {}", join.on)?;
        }
        if let Some(position) = self.as_of {
            write!(f, " AS OF POSITION {position}")?;
        }
        if let Some(position) = self.min_position {
            write!(f, " WITH (MIN_POSITION = {position})")?;
        }
        if let Some(seconds) = self.session {
            write!(f, " WINDOW SESSION ({seconds} SECONDS)")?;
        }
        if let Some(filter) = &self.filter {
            write!(f, " WHERE {filter}")?;
        }
        if !self.group_by.is_empty() {
            write!(f, " GROUP BY {}", list(&self.group_by))?;
        }
        if let Some(having) = &self.having {
            write!(f, " HAVING {having}")?;
        }
        if !self.order_by.is_empty() {
            write!(f, " ORDER BY {}", list(&self.order_by))?;
        }
        if let Some(limit) = self.limit {
            write!(f, " LIMIT {limit}")?;
        }
        match self.offset {
            Some(offset) => write!(f, " OFFSET {offset}"),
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
            Self::Cron(cron) => {
                let (schedule, time_zone) = (&cron.schedule.value, &cron.time_zone.value);
                write!(f, "CRON({}, {})", string(schedule), string(time_zone))
            }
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
                Some(qualifier) => {
                    let parts: Vec<String> = qualifier.value.split('.').map(ident).collect();
                    write!(f, "{}.{name}", parts.join("."))
                }
                None => name.fmt(f),
            },
            ExprKind::Literal(literal) => literal.fmt(f),
            ExprKind::Not(expr) => write!(f, "NOT {}", operand(expr)),
            // `-5` is a literal, so negating one takes parentheses.
            ExprKind::Negate(expr) if matches!(&*expr.kind, ExprKind::Literal(_)) => {
                write!(f, "-({expr})")
            }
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
            ExprKind::Between {
                expr,
                low,
                high,
                negated,
            } => {
                let not = if *negated { "NOT " } else { "" };
                let (low, high) = (operand(low), operand(high));
                write!(f, "{} {not}BETWEEN {low} AND {high}", operand(expr))
            }
            ExprKind::Like {
                expr,
                pattern,
                ignores_case,
                negated,
            } => {
                let not = if *negated { "NOT " } else { "" };
                let like = if *ignores_case { "ILIKE" } else { "LIKE" };
                write!(f, "{} {not}{like} {}", operand(expr), operand(pattern))
            }
            ExprKind::EqAny { expr, array } => {
                write!(f, "{} = ANY({})", operand(expr), operand(array))
            }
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
            ExprKind::Aggregate { name, arg } => {
                let arg = arg.as_ref().map_or("*".to_owned(), Expr::to_string);
                if Builtin::named(&name.value).is_some() {
                    write!(f, "{}({arg})", name.value)
                } else {
                    write!(f, "{}({arg})", resource(name))
                }
            }
        }
    }
}

fn chains(op: BinaryOp) -> bool {
    use BinaryOp::*;
    matches!(
        op,
        Or | And | Add | Subtract | Multiply | JsonGet | JsonGetText | Concat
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
        | ExprKind::Call { .. }
        | ExprKind::Aggregate { .. } => expr.to_string(),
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
    if is_plain(name) && !is_keyword(name) {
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

/// A subscription's or a target's name. Every keyword gets quotes, because `TYPE`, `IF` and
/// `CURRENT` mean something where one goes.
fn resource(name: &Name) -> String {
    let keyword = name.value.to_ascii_uppercase();
    if is_plain(&name.value) && ALL_KEYWORDS.binary_search(&keyword.as_str()).is_err() {
        name.value.clone()
    } else {
        quoted(&name.value)
    }
}

fn is_plain(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Keywords that are common column names, and that the parser reads as one anywhere. It
/// takes most others too, but only in some places, so those get quotes.
const COLUMN_KEYWORDS: [&str; 12] = [
    "action",
    "data",
    "description",
    "key",
    "message",
    "name",
    "number",
    "source",
    "state",
    "type",
    "value",
    "version",
];

fn is_keyword(name: &str) -> bool {
    // The list is sorted, in upper case.
    let keyword = name.to_ascii_uppercase();
    ALL_KEYWORDS.binary_search(&keyword.as_str()).is_ok() && !COLUMN_KEYWORDS.contains(&name)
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
