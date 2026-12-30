//! Groups and what's folded in them. An aggregate is written twice: over all of a group's
//! rows at once, for a `SELECT`, and as the step from one state to the next, for a projection.

use switchboard_dialect::ast::Builtin;
use switchboard_dialect::bound::{Aggregate, Expr, Fold, Folder};
use switchboard_dialect::catalog;
use switchboard_dialect::types::{Const, Type};

use crate::expr::{constant, expr};
use crate::{condition, literal, order, quoted, read, record, to_json, type_name};

/// `fold`'s input rows: its keys, `x0` and on for what each aggregate takes, `_at` for when
/// the event happened, and `_sources` if they aren't events.
pub fn input(fold: &Fold, from: &str) -> String {
    let keys = fold.keys.iter().enumerate();
    let keys = keys.map(|(n, key)| format!(", {} AS k{n}", expr(key)));
    let args = fold.aggregates.iter().enumerate();
    let args = args.filter_map(|(n, aggregate)| {
        let arg = match &aggregate.function {
            Folder::Defined(_) => record(aggregate.args.iter().map(|(name, arg)| (name, arg))),
            Folder::Builtin(_) => expr(&aggregate.args.first()?.1),
        };
        Some(format!(", {arg} AS x{n}"))
    });
    let at = match fold.session {
        Some(_) => ", coalesce(e._occurred_at, e._recorded_at) AS _at",
        None => "",
    };
    let from_events = match fold.relation.is_events() {
        true => "",
        false => ", e._sources",
    };
    let filter = fold.filter.as_ref();
    let filter = filter.map_or(String::new(), |filter| {
        format!(" WHERE {}", condition(filter, &fold.relation))
    });
    format!(
        "SELECT {} AS _order{}{}{at}{from_events} FROM ({from}) AS e{filter}",
        order(&fold.relation),
        keys.collect::<String>(),
        args.collect::<String>()
    )
}

/// Every group of `fold`, whole. `_sources` are the positions in it, and a session ends at
/// `_until`.
pub fn groups(fold: &Fold, from: &str) -> String {
    let mut keys: Vec<String> = (0..fold.keys.len()).map(|n| format!("i.k{n}")).collect();
    let columns = keys.iter().map(|key| format!(", {key}"));
    let mut columns: String = columns.collect();
    let mut rows = input(fold, from);
    for (n, aggregate) in fold.aggregates.iter().enumerate() {
        columns += &format!(", {} AS a{n}", whole(aggregate, &format!("i.x{n}")));
    }
    if let Some(gap) = fold.session {
        let partition = if keys.is_empty() {
            String::new()
        } else {
            format!("PARTITION BY {} ", keys.join(", "))
        };
        let window = format!("({partition}ORDER BY i._at, i._order)");
        rows = format!(
            "SELECT i.*, sum(i.starts) OVER {window} AS _session FROM (\
             SELECT i.*, CASE WHEN i._at - lag(i._at) OVER {window} <= {} THEN 0 ELSE 1 END \
             AS starts FROM ({rows}) AS i) AS i",
            seconds(gap)
        );
        keys.push("i._session".to_owned());
        columns += ", min(i._at) AS windowstart, max(i._at) AS _until";
    }
    let by = if keys.is_empty() {
        String::new()
    } else {
        format!(" GROUP BY {}", keys.join(", "))
    };
    let sources = if fold.relation.is_events() {
        "coalesce(array_agg(i._order[1] ORDER BY i._order), '{}')"
    } else {
        // Two rows can come from the same event.
        "ARRAY(SELECT DISTINCT position::int8 \
         FROM jsonb_path_query(jsonb_agg(i._sources), '$[*][*]') AS position ORDER BY 1)"
    };
    let nothing = vec!["0::int8"; fold.relation.width()].join(", ");
    format!(
        "SELECT coalesce(min(i._order), ARRAY[{nothing}]) AS _order, {sources} AS _sources{columns} \
         FROM ({rows}) AS i{by}"
    )
}

pub fn seconds(gap: u32) -> String {
    format!("interval '{gap} seconds'")
}

/// `aggregate` over all the rows of a group, where `x` is what it takes from one.
fn whole(aggregate: &Aggregate, x: &str) -> String {
    let builtin = match &aggregate.function {
        Folder::Defined(defined) => {
            return format!("{}({x} ORDER BY i._order)", function(defined.id));
        }
        Folder::Builtin(builtin) => *builtin,
    };
    let Some((_, arg)) = aggregate.args.first() else {
        return "count(*)".to_owned();
    };
    let sorted = sorted(arg, x);
    match builtin {
        Builtin::Count => format!("count({x})"),
        Builtin::Sum if aggregate.ty == Type::BigInt => format!("sum({x})::int8"),
        // Adding doubles in another order can give another sum.
        Builtin::Sum => format!("sum({x} ORDER BY i._order)"),
        Builtin::Min if arg.ty == Type::Boolean => format!("bool_and({x})"),
        Builtin::Max if arg.ty == Type::Boolean => format!("bool_or({x})"),
        Builtin::Min => format!("min({sorted})"),
        Builtin::Max => format!("max({sorted})"),
        Builtin::LatestByPosition => format!("latest_by_position({x} ORDER BY i._order)"),
        Builtin::CollectList if aggregate.ty == Type::Jsonb => format!(
            "coalesce(jsonb_agg({x} ORDER BY i._order) FILTER (WHERE {x} IS NOT NULL), '[]')"
        ),
        Builtin::CollectList => format!(
            "coalesce(array_agg({x} ORDER BY i._order) FILTER (WHERE {x} IS NOT NULL), '{{}}')"
        ),
        Builtin::CollectSet => format!(
            "coalesce(array_agg(DISTINCT {sorted} ORDER BY {sorted}) \
             FILTER (WHERE {x} IS NOT NULL), '{{}}')"
        ),
    }
}

/// `aggregate`'s state after one more row, in which it takes `x`. The state before is `a<n>`
/// in the JSON `p.state`; a group's first row has none.
pub fn step(aggregate: &Aggregate, n: usize) -> String {
    let x = format!("i.x{n}");
    let ty = type_name(aggregate.ty);
    let before = read("p.state", &format!("a{n}"), aggregate.ty);
    let before = |first: &str| format!("(CASE WHEN p.ord IS NULL THEN {first} ELSE {before} END)");
    let null = format!("NULL::{ty}");
    let builtin = match &aggregate.function {
        Folder::Defined(defined) => {
            let init = constant(&defined.init, defined.state);
            return format!("{}({}, {x})", step_function(defined.id), before(&init));
        }
        Folder::Builtin(builtin) => *builtin,
    };
    let Some((_, arg)) = aggregate.args.first() else {
        return format!("({} + 1)", before("0::int8"));
    };
    match builtin {
        Builtin::Count => format!("({} + ({x} IS NOT NULL)::int4)", before("0::int8")),
        Builtin::Sum => format!("coalesce({0} + {x}, {0}, {x})", before(&null)),
        Builtin::Min => format!("least({}, {})", before(&null), sorted(arg, &x)),
        Builtin::Max => format!("greatest({}, {})", before(&null), sorted(arg, &x)),
        Builtin::LatestByPosition => format!("coalesce({x}, {})", before(&null)),
        Builtin::CollectList if aggregate.ty == Type::Jsonb => format!(
            "({} || CASE WHEN {x} IS NULL THEN '[]' ELSE jsonb_build_array({x}) END)",
            before("'[]'::jsonb")
        ),
        Builtin::CollectList => format!(
            "({} || CASE WHEN {x} IS NULL THEN '{{}}' ELSE ARRAY[{x}] END)",
            before(&format!("'{{}}'::{ty}"))
        ),
        Builtin::CollectSet => format!(
            "ARRAY(SELECT DISTINCT {item} FROM unnest({} || {x}) AS item \
             WHERE item IS NOT NULL ORDER BY {item})",
            before(&format!("'{{}}'::{ty}")),
            item = sorted(arg, "item")
        ),
    }
}

/// `sql`, a value of `arg`'s type, with text ordered by its bytes.
fn sorted(arg: &Expr, sql: &str) -> String {
    if arg.ty == Type::Text {
        format!("{sql} COLLATE \"C\"")
    } else {
        sql.to_owned()
    }
}

/// The aggregates' states as JSON, from the columns of `e`.
pub fn states(fold: &Fold) -> String {
    let states = fold.aggregates.iter().enumerate();
    let states = states.map(|(n, aggregate)| {
        let name = format!("a{n}");
        let state = Expr::column(name.as_str(), aggregate.ty);
        (name, state)
    });
    let states: Vec<_> = states.collect();
    record(states.iter().map(|(name, state)| (name, state)))
}

fn function(id: usize) -> String {
    quoted(&format!("aggregate_{id}"))
}

fn step_function(id: usize) -> String {
    quoted(&format!("aggregate_{id}_step"))
}

/// The functions behind a `CREATE AGGREGATE`: its step, and Postgres's aggregate over that.
/// Both take the columns it reads as one JSON object.
pub fn create_aggregate(aggregate: &catalog::Aggregate) -> String {
    let state = type_name(aggregate.state);
    let columns = aggregate.columns.iter();
    let columns = columns.map(|(name, ty)| {
        format!(
            ", {} AS {}",
            read("$2", name, *ty),
            quoted(&format!("e.{name}"))
        )
    });
    let init = match text(&aggregate.init) {
        Some(init) => format!(", INITCOND = {}", literal(&init)),
        None => String::new(),
    };
    format!(
        "CREATE FUNCTION {step}({state}, jsonb) RETURNS {state} LANGUAGE sql IMMUTABLE \
         RETURN (SELECT {} FROM (SELECT $1 AS state{}) AS e); \
         CREATE AGGREGATE {}(jsonb) (SFUNC = {step}, STYPE = {state}{init})",
        expr(&aggregate.step),
        columns.collect::<String>(),
        function(aggregate.id),
        step = step_function(aggregate.id)
    )
}

/// `value` as Postgres reads it from text.
fn text(value: &Const) -> Option<String> {
    let Const::Array(items) = value else {
        return Some(match value.to_json()? {
            serde_json::Value::String(text) if !matches!(value, Const::Json(_)) => text,
            other => other.to_string(),
        });
    };
    let items = items.iter().filter_map(text);
    let items = items.map(|item| {
        let item = item.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{item}\"")
    });
    Some(format!("{{{}}}", items.collect::<Vec<_>>().join(",")))
}

/// A hash of values that are compared together, short enough for an index whatever they are.
pub fn hash(values: impl Iterator<Item = (String, Type)>) -> String {
    let values = values.map(|(sql, ty)| to_json(&sql, ty));
    let values: Vec<String> = values.collect();
    format!(
        "sha256(convert_to(jsonb_build_array({})::text, 'UTF8'))",
        values.join(", ")
    )
}
