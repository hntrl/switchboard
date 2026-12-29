//! Compiles bound statements to Postgres SQL. User SQL never reaches Postgres as written:
//! everything here is built from `switchboard_dialect::bound`, and [`literal`] and
//! [`quoted`] are the only ways text gets in.
//!
//! The SQL runs against the store's `events` and `mcp_listeners` tables and expects its
//! session's `TimeZone` to be UTC.

mod expr;

use switchboard_dialect::bound::{Expr, MCP_SERVERS_COLUMNS, PAYLOAD, Read, Relation, Select};
use switchboard_dialect::catalog::{Column, EventType, Version};
use switchboard_dialect::types::{Scalar, Type};

use expr::{expr, sort_key};

/// The system columns of the `events` table, under the names the dialect gives them.
const SYSTEM: &str = "position AS _position, event AS _event, version AS _version, id AS _id, \
                      occurred_at AS _occurred_at, recorded_at AS _recorded_at, \
                      appended_by AS _appended_by, in_response_to AS _in_response_to, \
                      data AS _data";

/// The same columns, passed through a subquery.
const SYSTEM_NAMES: &str = "_position, _event, _version, _id, _occurred_at, _recorded_at, \
                            _appended_by, _in_response_to, _data";

/// Each output comes back as one `jsonb` column, in order. At most `max_rows` rows.
pub fn select(select: &Select, max_rows: u64) -> String {
    let outputs: Vec<String> = select.outputs.iter().map(|o| output(&o.expr)).collect();
    let filter = match &select.filter {
        Some(filter) => format!(" WHERE {}", expr(filter)),
        None => String::new(),
    };
    let order_by: Vec<String> = select
        .order_by
        .iter()
        .map(|order| {
            let direction = if order.descending { "DESC" } else { "ASC" };
            let nulls = if order.nulls_first { "FIRST" } else { "LAST" };
            format!("{} {direction} NULLS {nulls}", sort_key(&order.expr))
        })
        .collect();
    let limit = select.limit.map_or(max_rows, |limit| limit.min(max_rows));
    format!(
        "SELECT {} FROM ({}) AS e{filter} ORDER BY {} LIMIT {limit}",
        outputs.join(", "),
        relation(&select.relation),
        order_by.join(", "),
    )
}

/// An output value as JSON, spelled the way `Const::to_json` spells it in `data`.
fn output(value: &Expr) -> String {
    let sql = expr(value);
    let sql = match value.ty {
        Type::Timestamptz => format!(r#"to_char({sql}, 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')"#),
        Type::Interval => format!("'PT' || trim_scale(extract(epoch FROM {sql})) || 'S'"),
        _ => sql,
    };
    format!("to_jsonb({sql})")
}

fn relation(relation: &Relation) -> String {
    match relation {
        Relation::Log => format!("SELECT {SYSTEM} FROM events"),
        Relation::Events { reads, columns } => {
            let reads: Vec<String> = reads.iter().map(|read| events(read, columns)).collect();
            reads.join(" UNION ALL ")
        }
        Relation::McpServers => {
            let columns = MCP_SERVERS_COLUMNS.map(|(name, _)| quoted(name));
            format!("SELECT {} FROM mcp_listeners", columns.join(", "))
        }
    }
}

/// An event type read at one version: a branch for each version it was written with, each
/// upcast step by step.
fn events(read: &Read, columns: &[String]) -> String {
    let event = &*read.event;
    let branches: Vec<String> = event
        .versions
        .iter()
        .enumerate()
        .take_while(|(_, written)| written.number <= read.version)
        .map(|(n, written)| {
            let steps = event.versions[n + 1..]
                .iter()
                .take_while(|version| version.number <= read.version);
            let read = steps.fold(stored(event, written), |before, version| {
                upcast(&before, version)
            });
            let columns: String = columns.iter().map(|c| format!(", {}", quoted(c))).collect();
            format!("SELECT {SYSTEM_NAMES}{columns} FROM ({read}) AS e")
        })
        .collect();
    branches.join(" UNION ALL ")
}

/// The events written at `version`, with their columns typed.
fn stored(event: &EventType, version: &Version) -> String {
    let columns: String = version.columns.iter().map(typed).collect();
    format!(
        "SELECT {SYSTEM}{columns} FROM events WHERE event = {} AND version = {}",
        literal(&event.name),
        version.number
    )
}

fn upcast(before: &str, version: &Version) -> String {
    let columns: String = version
        .columns
        .iter()
        .zip(&version.upcast)
        .map(|(column, value)| format!(", {} AS {}", expr(value), quoted(&column.name)))
        .collect();
    format!("SELECT {SYSTEM_NAMES}{columns} FROM ({before}) AS e")
}

/// A declared column, read out of `data`.
fn typed(column: &Column) -> String {
    let key = literal(&column.name);
    let value = match column.ty {
        Type::Text => format!("data->>{key}"),
        Type::Jsonb => format!("data->{key}"),
        Type::Array(item) => format!(
            "CASE WHEN data ? {key} THEN ARRAY(SELECT item::{} \
             FROM jsonb_array_elements_text(data->{key}) WITH ORDINALITY AS items(item, n) \
             ORDER BY n) END",
            type_name(item.into())
        ),
        ty => format!("(data->>{key})::{}", type_name(ty)),
    };
    format!(", {value} AS {}", quoted(&column.name))
}

/// Each `CHECK` of `version`, in order, for the payload `$1::jsonb`. `None` if it has none.
pub fn checks(version: &Version) -> Option<String> {
    let checks: Vec<String> = version
        .columns
        .iter()
        .filter_map(|column| column.check.as_ref())
        .map(|check| expr(&check.expr))
        .collect();
    if checks.is_empty() {
        return None;
    }
    let columns: String = version.columns.iter().map(typed).collect();
    Some(format!(
        "SELECT ARRAY[{}] FROM (SELECT data AS {PAYLOAD}{columns} FROM (SELECT $1::jsonb AS data) \
         AS payload) AS e",
        checks.join(", ")
    ))
}

/// Reads every stored event at its latest version and counts those with a NULL in a NOT NULL
/// column. It fails if an upcast does.
pub fn verify_upcast(event: &EventType) -> String {
    let latest = event.latest();
    let columns: Vec<String> = latest.columns.iter().map(|c| c.name.clone()).collect();
    let read = Read {
        event: event.clone().into(),
        version: latest.number,
    };
    let nulls: Vec<String> = latest
        .columns
        .iter()
        .filter(|column| column.not_null)
        .map(|column| format!("{} IS NULL", quoted(&column.name)))
        .collect();
    let nulls = if nulls.is_empty() {
        "FALSE".to_owned()
    } else {
        nulls.join(" OR ")
    };
    // Aggregating each row's text keeps the planner from skipping columns nothing uses.
    format!(
        "SELECT count(*) FILTER (WHERE {nulls}), max(length((e.*)::text)) FROM ({}) AS e",
        events(&read, &columns)
    )
}

/// The partial index behind one `UNIQUE`. `data` spells each value one way, so comparing its
/// text compares the values, whichever version wrote them.
pub fn create_unique_index(name: &str, event: &EventType, columns: &[String]) -> String {
    format!(
        "CREATE UNIQUE INDEX {} ON events ({}) WHERE {}",
        quoted(name),
        unique_key("data", columns).join(", "),
        of_type(event)
    )
}

pub fn drop_index(name: &str) -> String {
    format!("DROP INDEX {}", quoted(name))
}

/// The id and position of the event already holding this `UNIQUE` key in the payload
/// `$1::jsonb`.
pub fn unique_holder(event: &EventType, columns: &[String]) -> String {
    let matches: Vec<String> = unique_key("data", columns)
        .into_iter()
        .zip(unique_key("$1::jsonb", columns))
        .map(|(stored, new)| format!("{stored} = {new}"))
        .collect();
    format!(
        "SELECT id, position FROM events WHERE {} AND {} LIMIT 1",
        of_type(event),
        matches.join(" AND ")
    )
}

fn unique_key(data: &str, columns: &[String]) -> Vec<String> {
    columns
        .iter()
        .map(|column| format!("({data}->>{})", literal(column)))
        .collect()
}

/// The stored events of a type. Versions before its first belong to a dropped type that had
/// the same name.
fn of_type(event: &EventType) -> String {
    format!(
        "event = {} AND version >= {}",
        literal(&event.name),
        event.first().number
    )
}

fn type_name(ty: Type) -> &'static str {
    match ty {
        Type::Text => "text",
        Type::Int => "int4",
        Type::BigInt => "int8",
        Type::Double => "float8",
        Type::Boolean => "bool",
        Type::Timestamptz => "timestamptz",
        Type::Interval => "interval",
        Type::Jsonb => "jsonb",
        Type::Array(Scalar::Text) => "text[]",
        Type::Array(Scalar::Int) => "int4[]",
        Type::Array(Scalar::BigInt) => "int8[]",
        Type::Array(Scalar::Double) => "float8[]",
        Type::Array(Scalar::Boolean) => "bool[]",
    }
}

/// A string constant. The dialect refuses NUL, and with `standard_conforming_strings` a
/// quote is the only special character.
fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// An identifier.
fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
