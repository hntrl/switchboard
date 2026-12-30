//! Compiles bound statements to Postgres SQL. User SQL never reaches Postgres as written:
//! everything here is built from `switchboard_dialect::bound`, and [`literal`] and
//! [`quoted`] are the only ways text gets in.
//!
//! The SQL runs against the store's tables and expects a session with `TimeZone` UTC,
//! `DateStyle` ISO and `IntervalStyle` postgres.

mod delivery;
mod expr;
mod fold;
mod projection;

use switchboard_dialect::ast::BinaryOp;
use switchboard_dialect::bound::{Expr, ExprKind, PAYLOAD, Read, Relation, Select};
use switchboard_dialect::catalog::{EventType, Version};
use switchboard_dialect::types::{Const, Scalar, Type};

pub use delivery::{deliver, reads_event, reroute, route};
use expr::{expr, sort_key};
pub use fold::create_aggregate;
pub use projection::{Live, Plan, Projections, SWEEP, TABLES, plan};

/// The system columns of the `events` table, under the names the dialect gives them.
const SYSTEM: &str = "position AS _position, event AS _event, version AS _version, id AS _id, \
                      occurred_at AS _occurred_at, recorded_at AS _recorded_at, \
                      appended_by AS _appended_by, in_response_to AS _in_response_to, \
                      data AS _data";

/// The same columns, passed through a subquery.
const SYSTEM_NAMES: &str = "_position, _event, _version, _id, _occurred_at, _recorded_at, \
                            _appended_by, _in_response_to, _data";

/// What the SQL expects besides the tables.
///
/// `upcast_works` works one column of an upcast event out, and fails with an error that names
/// the event if that does. `upcast_is_null` fails. Its `at` keeps Postgres from calling it
/// while planning.
pub const FUNCTIONS: &str = "
CREATE OR REPLACE FUNCTION upcast_works(
  event text, version int, latest int, at bigint, upcast text, name text
) RETURNS boolean LANGUAGE plpgsql STABLE AS $$
BEGIN
  EXECUTE format('SELECT %I FROM (%s) AS e WHERE e._position = $1', name, upcast) USING at;
  RETURN TRUE;
EXCEPTION WHEN data_exception OR program_limit_exceeded OR not_null_violation THEN
  RAISE USING ERRCODE = SQLSTATE, MESSAGE = format(
    '`%s` version %s can''t be upcast to version %s at the event %s: %s',
    event, version, latest, at, SQLERRM);
END $$;
CREATE OR REPLACE FUNCTION upcast_is_null(at bigint, name text)
RETURNS text LANGUAGE plpgsql IMMUTABLE PARALLEL SAFE AS $$
BEGIN
  RAISE not_null_violation USING MESSAGE = format('`%s` is NOT NULL, and would be NULL', name);
END $$;
";

/// What a query's relations read.
#[derive(Debug, Clone, Default)]
pub struct Reads {
    /// A condition on the events, as rows of `e`.
    only: Option<String>,
    /// How to read each projection. One that isn't here is worked out from its own query.
    projections: Projections,
    /// Whether an upcast that fails says on which event. That takes much longer, so it's for
    /// running a statement again after it failed.
    explains: bool,
}

impl Reads {
    /// Events up to `until`, if it's set, and each projection as it says.
    pub fn new(until: Option<i64>, projections: Projections) -> Self {
        let only = until.map(|until| format!("e._position <= {until}::int8"));
        Self {
            only,
            projections,
            explains: false,
        }
    }

    #[must_use]
    pub fn explained(self) -> Self {
        Self {
            explains: true,
            ..self
        }
    }

    fn only(condition: &str) -> Self {
        Self {
            only: Some(condition.to_owned()),
            ..Self::default()
        }
    }
}

/// Each output comes back as one `jsonb` column, in order. At most `max_rows` rows.
pub fn select(select: &Select, reads: &Reads, max_rows: u64) -> String {
    let filter = match &select.filter {
        Some(filter) => format!(" WHERE {}", condition(filter, &select.relation)),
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
    let offset = match select.offset {
        0 => String::new(),
        offset => format!(" OFFSET {}", offset.min(i64::MAX.unsigned_abs())),
    };
    format!(
        "SELECT {} FROM ({}) AS e{filter} ORDER BY {} LIMIT {limit}{offset}",
        outputs(select),
        relation(&select.relation, reads),
        order_by.join(", "),
    )
}

/// `filter` on the rows of `relation`. Postgres picks the order of conditions, so this one can
/// come before the one on the events' type. It mustn't fail on events of another.
fn condition(filter: &Expr, relation: &Relation) -> String {
    if let ExprKind::Binary { op, left, right } = &*filter.kind {
        let is_constant = |side: &Expr| match &*side.kind {
            ExprKind::Cast(inner) => matches!(&*inner.kind, ExprKind::Const(_)),
            kind => matches!(kind, ExprKind::Const(_)),
        };
        if *op == BinaryOp::And {
            let (left, right) = (condition(left, relation), condition(right, relation));
            return format!("({left} AND {right})");
        }
        // This can't fail, and an index can find it.
        if matches!(&*left.kind, ExprKind::Column(_)) && is_constant(right) {
            return expr(filter);
        }
    }
    let known: Vec<String> = match relation {
        Relation::Join(join) => {
            let right = belongs(&join.right.relation, "r.");
            let right = right.map(|it| format!("(e.{} IS NULL OR {it})", quoted("r._event")));
            let left = belongs(&join.left.relation, "l.");
            left.into_iter().chain(right).collect()
        }
        relation => belongs(relation, "").into_iter().collect(),
    };
    if known.is_empty() {
        return expr(filter);
    }
    format!(
        "CASE WHEN {} THEN {} END",
        known.join(" AND "),
        expr(filter)
    )
}

/// Whether a row `e` is an event that `relation` reads, if it reads only some.
fn belongs(relation: &Relation, prefix: &str) -> Option<String> {
    let Relation::Events { reads, .. } = relation else {
        return None;
    };
    let types = reads.iter().map(|read| {
        format!(
            "e.{} = {} AND e.{} <= {}",
            quoted(&format!("{prefix}_event")),
            literal(&read.event.name),
            quoted(&format!("{prefix}_version")),
            read.version
        )
    });
    let types: Vec<String> = types.collect();
    Some(format!("({})", types.join(" OR ")))
}

fn outputs(select: &Select) -> String {
    let outputs: Vec<String> = select.outputs.iter().map(|o| output(&o.expr)).collect();
    outputs.join(", ")
}

/// An output value as JSON, spelled the way `Const::to_json` spells it in `data`.
fn output(value: &Expr) -> String {
    to_json(&expr(value), value.ty)
}

fn to_json(sql: &str, ty: Type) -> String {
    match ty {
        Type::Timestamptz | Type::Interval => format!("to_jsonb({})", to_text(sql, ty)),
        _ => format!("to_jsonb({sql})"),
    }
}

/// `sql` as text. An interval is equal to others that Postgres prints in other ways, so this
/// makes every 24 hours a day.
fn to_text(sql: &str, ty: Type) -> String {
    match ty {
        Type::Interval => format!("justify_hours({sql})::text"),
        _ => format!("({sql})::text"),
    }
}

/// `columns` of `e` as one JSON object, without the ones that are NULL. [`read`] reads one.
fn record<'a>(columns: impl Iterator<Item = (&'a String, &'a Expr)>) -> String {
    let columns = columns.map(|(name, value)| format!("({}, {})", literal(name), output(value)));
    let columns: Vec<String> = columns.collect();
    if columns.is_empty() {
        return "'{}'::jsonb".to_owned();
    }
    format!(
        "(SELECT coalesce(jsonb_object_agg(k, v) FILTER (WHERE v IS NOT NULL), '{{}}') \
         FROM (VALUES {}) AS o(k, v))",
        columns.join(", ")
    )
}

fn relation(relation: &Relation, reads: &Reads) -> String {
    let all = match relation {
        Relation::Log => format!("SELECT {SYSTEM} FROM events"),
        Relation::Events {
            reads: types,
            columns,
        } => {
            let types = types.iter();
            let types = types.map(|read| events(read, columns, reads.explains));
            types.collect::<Vec<_>>().join(" UNION ALL ")
        }
        Relation::View { view, rows } => return delivery::view(*view, rows),
        Relation::Fold(fold) => {
            return fold::groups(fold, &self::relation(&fold.relation, reads));
        }
        Relation::Join(join) => return projection::join(join, reads),
        Relation::Projection(projection) => {
            return match reads.projections.get(&projection.name) {
                Some(live) => live.rows(),
                None => projection::rows(&projection.query, reads),
            };
        }
    };
    match &reads.only {
        // OFFSET keeps other conditions out, or they could fail on an event it leaves out.
        Some(only) => format!("SELECT * FROM ({all}) AS e WHERE {only} OFFSET 0"),
        None => all,
    }
}

/// The place of a row `e` of `relation` among its rows.
fn order(relation: &Relation) -> &'static str {
    if relation.is_events() {
        "ARRAY[e._position]"
    } else {
        "e._order"
    }
}

/// The positions that a row `e` of `relation` comes from.
fn sources(relation: &Relation) -> &'static str {
    if relation.is_events() {
        "ARRAY[e._position]"
    } else {
        "e._sources"
    }
}

/// An event type read at one version: a branch for each version it was written with, each
/// upcast step by step. Postgres works out only the columns that a query uses, so an upcast
/// fails only for those.
fn events(read: &Read, columns: &[String], explains: bool) -> String {
    let event = &*read.event;
    let branches: Vec<String> = event
        .versions
        .iter()
        .enumerate()
        .take_while(|(_, written)| written.number <= read.version)
        .map(|(n, written)| {
            let steps = event.versions[n..].windows(2);
            let steps = steps.take_while(|step| step[1].number <= read.version);
            let is_it = format!(
                "_event = {} AND _version = {}",
                literal(&event.name),
                written.number
            );
            let from = steps.fold(stored(event, written), |from, step| {
                upcast(&from, &is_it, &step[0], &step[1])
            });
            if !explains || written.number == read.version {
                let columns = columns.iter().map(|c| format!(", {}", quoted(c)));
                let columns: String = columns.collect();
                return format!("SELECT {SYSTEM_NAMES}{columns} FROM ({from}) AS e");
            }
            let columns = columns.iter().map(|column| {
                format!(
                    ", CASE WHEN upcast_works(_event, _version, {}, _position, _upcast, {}) \
                     THEN {name} END AS {name}",
                    read.version,
                    literal(column),
                    name = quoted(column)
                )
            });
            let columns: String = columns.collect();
            format!(
                "SELECT {SYSTEM_NAMES}{columns} FROM (SELECT *, {}::text AS _upcast \
                 FROM ({from}) AS e) AS e",
                literal(&from)
            )
        })
        .collect();
    branches.join(" UNION ALL ")
}

/// The events written at `version`, with their columns typed.
fn stored(event: &EventType, version: &Version) -> String {
    let is_it = format!(
        "event = {} AND version = {}",
        literal(&event.name),
        version.number
    );
    let columns = version.columns.iter().map(|column| {
        let value = read("data", &column.name, column.ty);
        // Postgres picks the order of conditions, so one on a column can come before the
        // WHERE. It mustn't fail on another type's payload.
        let value = match column.ty {
            Type::Text | Type::Jsonb => value,
            _ => format!("CASE WHEN {is_it} THEN {value} END"),
        };
        format!(", {value} AS {}", quoted(&column.name))
    });
    let columns: String = columns.collect();
    format!("SELECT {SYSTEM}{columns} FROM events WHERE {is_it}")
}

/// The events of `from`, which are at version `before`, as `version`. As in [`stored`], an
/// upcast mustn't fail on an event of another type or version, so `is_it` says which are these.
fn upcast(from: &str, is_it: &str, before: &Version, version: &Version) -> String {
    let columns = version.columns.iter().zip(&version.upcast);
    let columns = columns.map(|(column, bound)| {
        let name = quoted(&column.name);
        let mut value = expr(bound);
        let is_known = match &*bound.kind {
            ExprKind::Column(key) => before.column(key).is_some_and(|column| column.not_null),
            ExprKind::Const(value) => *value != Const::Null,
            _ => false,
        };
        let checks = column.not_null && !is_known;
        if checks {
            value = format!(
                "coalesce({value}, upcast_is_null(_position, {})::{})",
                literal(&column.name),
                type_name(column.ty)
            );
        }
        if checks || !matches!(&*bound.kind, ExprKind::Column(_) | ExprKind::Const(_)) {
            value = format!("CASE WHEN {is_it} THEN {value} END");
        }
        format!(", {value} AS {name}")
    });
    let columns: String = columns.collect();
    format!("SELECT {SYSTEM_NAMES}{columns} FROM ({from}) AS e")
}

/// The `ty` that the JSON object `data` holds under `key`.
fn read(data: &str, key: &str, ty: Type) -> String {
    let key = literal(key);
    match ty {
        Type::Text => format!("{data}->>{key}"),
        Type::Jsonb => format!("{data}->{key}"),
        Type::Array(item) => format!(
            "CASE WHEN {data} ? {key} THEN ARRAY(SELECT item::{} \
             FROM jsonb_array_elements_text({data}->{key}) WITH ORDINALITY AS items(item, n) \
             ORDER BY n) END",
            type_name(item.into())
        ),
        ty => format!("({data}->>{key})::{}", type_name(ty)),
    }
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
    let columns = version.columns.iter().map(|column| {
        let value = read("data", &column.name, column.ty);
        format!(", {value} AS {}", quoted(&column.name))
    });
    let columns: String = columns.collect();
    Some(format!(
        "SELECT ARRAY[{}] FROM (SELECT data AS {PAYLOAD}{columns} FROM (SELECT $1::jsonb AS data) \
         AS payload) AS e",
        checks.join(", ")
    ))
}

/// Plans a read of `event` at its latest version, which fails if an upcast has a constant that
/// does, such as `1 / 0`. It reads no events.
pub fn plan_upcast(event: &EventType) -> String {
    let latest = event.latest();
    let columns: Vec<String> = latest.columns.iter().map(|c| c.name.clone()).collect();
    let read = Read {
        event: event.clone().into(),
        version: latest.number,
    };
    format!("EXPLAIN {}", events(&read, &columns, false))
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
