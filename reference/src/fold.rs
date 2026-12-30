//! Projections, groups and joins, worked out from the start every time.

use std::cmp::Ordering;

use serde_json::Value;
use switchboard_dialect::ast::Builtin;
use switchboard_dialect::bound::{
    Aggregate, Expr, Fold, Folder, Join, ORDER, Projection, Relation, SOURCES, Select, Side,
    WINDOWSTART,
};
use switchboard_dialect::catalog;
use switchboard_dialect::types::{Const, Type};

use crate::eval::{compare, eval, holds, integer};
use crate::{Log, Result, Row, blanks};

impl Log {
    /// The rows of `projection` as of the position `until`.
    pub(crate) fn projection(&self, projection: &Projection, until: usize) -> Result<Vec<Row>> {
        let query = &projection.query;
        let mut rows = Vec::new();
        for row in self.relation(&query.relation, until)? {
            let kept = passes(query.filter.as_ref(), &row)?;
            let mut outputs = outputs(query, &row)?;
            outputs.insert(ORDER.to_owned(), place(&row));
            outputs.insert(SOURCES.to_owned(), sources(&row));
            if kept {
                rows.push(outputs);
            }
        }
        Ok(rows)
    }

    pub(crate) fn groups(&self, fold: &Fold, until: usize) -> Result<Vec<Row>> {
        let mut rows = self.relation(&fold.relation, until)?;
        rows.sort_by(|left, right| compare(&place(left), &place(right)));
        let mut groups: Vec<(Vec<Const>, Vec<Row>)> = Vec::new();
        for row in rows {
            let kept = passes(fold.filter.as_ref(), &row)?;
            let key = all(fold.keys.iter(), &row)?;
            for aggregate in &fold.aggregates {
                all(aggregate.args.iter().map(|(_, arg)| arg), &row)?;
            }
            if !kept {
                continue;
            }
            match groups.iter_mut().find(|(held, _)| same(held, &key)) {
                Some((_, rows)) => rows.push(row),
                None => groups.push((key, vec![row])),
            }
        }
        if fold.keys.is_empty() && groups.is_empty() && fold.session.is_none() {
            groups.push((Vec::new(), Vec::new()));
        }
        if let Some(gap) = fold.session {
            let split = groups.into_iter().flat_map(|(key, rows)| {
                let sessions = sessions(rows, i64::from(gap));
                sessions.into_iter().map(move |rows| (key.clone(), rows))
            });
            groups = split.collect();
        }
        groups
            .iter()
            .map(|(key, rows)| {
                let mut group = Row::new();
                for (n, key) in key.iter().enumerate() {
                    group.insert(format!("k{n}"), key.clone());
                }
                for (n, aggregate) in fold.aggregates.iter().enumerate() {
                    group.insert(format!("a{n}"), self::fold(aggregate, rows)?);
                }
                if fold.session.is_some() {
                    let start = rows.iter().map(happened).min_by(compare);
                    group.insert(WINDOWSTART.to_owned(), start.expect("not empty"));
                }
                let first = rows.first().map(place);
                let nothing = vec![Const::Int(0); fold.relation.width()];
                let first = first.unwrap_or(Const::Array(nothing));
                group.insert(ORDER.to_owned(), first);
                let from = rows.iter().flat_map(|row| positions(&sources(row)));
                let mut from: Vec<Const> = from.collect();
                from.sort_by(compare);
                from.dedup();
                group.insert(SOURCES.to_owned(), Const::Array(from));
                Ok(group)
            })
            .collect()
    }

    pub(crate) fn join(&self, join: &Join, until: usize) -> Result<Vec<Row>> {
        let left = self.relation(&join.left.relation, until)?;
        let right = self.relation(&join.right.relation, until)?;
        let lefts = left
            .iter()
            .map(|row| all(join.on.iter().map(|on| &on.0), row));
        let lefts = lefts.collect::<Result<Vec<_>>>()?;
        let rights = right
            .iter()
            .map(|row| all(join.on.iter().map(|on| &on.1), row));
        let rights = rights.collect::<Result<Vec<_>>>()?;
        let mut rows = Vec::new();
        for (left, on) in left.iter().zip(lefts) {
            let matching = right.iter().zip(&rights).filter(|(_, other)| {
                !on.contains(&Const::Null) && !other.contains(&Const::Null) && same(&on, other)
            });
            let mut matching: Vec<Option<&Row>> = matching.map(|(row, _)| Some(row)).collect();
            if matching.is_empty() && join.is_left {
                matching.push(None);
            }
            rows.extend(matching.into_iter().map(|right| both(join, left, right)));
        }
        Ok(rows)
    }
}

/// Fails if a constant in `relation` does, and gives a row of NULLs.
pub(crate) fn blank(relation: &Relation) -> Result<Row> {
    let null = |keys: Vec<String>| keys.into_iter().map(|key| (key, Const::Null)).collect();
    let mut keys = vec![ORDER.to_owned(), SOURCES.to_owned()];
    match relation {
        Relation::Projection(projection) => {
            for row in blanks(&projection.query.relation)? {
                passes(projection.query.filter.as_ref(), &row)?;
                outputs(&projection.query, &row)?;
            }
            keys.extend(projection.columns.iter().map(|(name, _)| name.clone()));
        }
        Relation::Fold(fold) => {
            for row in blanks(&fold.relation)? {
                passes(fold.filter.as_ref(), &row)?;
                all(fold.keys.iter(), &row)?;
                for aggregate in &fold.aggregates {
                    all(aggregate.args.iter().map(|(_, arg)| arg), &row)?;
                }
            }
            keys.extend((0..fold.keys.len()).map(|n| format!("k{n}")));
            keys.extend((0..fold.aggregates.len()).map(|n| format!("a{n}")));
            keys.push(WINDOWSTART.to_owned());
        }
        Relation::Join(join) => {
            blanks(&join.left.relation)?;
            blanks(&join.right.relation)?;
            for (prefix, side) in [("l", &join.left), ("r", &join.right)] {
                keys.extend(
                    side.columns
                        .iter()
                        .map(|(key, _)| format!("{prefix}.{key}")),
                );
            }
        }
        _ => unreachable!("blanks has the others"),
    }
    Ok(null(keys))
}

fn passes(filter: Option<&Expr>, row: &Row) -> Result<bool> {
    Ok(match filter {
        Some(filter) => holds(filter, row)? == Some(true),
        None => true,
    })
}

fn outputs(query: &Select, row: &Row) -> Result<Row> {
    let outputs = query.outputs.iter();
    outputs
        .map(|output| Ok((output.name.clone(), eval(&output.expr, row)?)))
        .collect()
}

fn all<'a>(exprs: impl Iterator<Item = &'a Expr>, row: &Row) -> Result<Vec<Const>> {
    exprs.map(|expr| eval(expr, row)).collect()
}

/// Whether two keys name the same group, where a NULL is like another.
fn same(left: &[Const], right: &[Const]) -> bool {
    left.iter().zip(right).all(|pair| match pair {
        (Const::Null, Const::Null) => true,
        (Const::Null, _) | (_, Const::Null) => false,
        (left, right) => compare(left, right).is_eq(),
    })
}

fn place(row: &Row) -> Const {
    match row.get(ORDER) {
        Some(place) => place.clone(),
        None => Const::Array(vec![row["_position"].clone()]),
    }
}

fn sources(row: &Row) -> Const {
    match row.get(SOURCES) {
        Some(sources) => sources.clone(),
        None => Const::Array(vec![row["_position"].clone()]),
    }
}

fn positions(sources: &Const) -> Vec<Const> {
    match sources {
        Const::Array(positions) => positions.clone(),
        other => unreachable!("sources are positions, got {other:?}"),
    }
}

/// When the event happened, or was recorded if it doesn't say.
fn happened(row: &Row) -> Const {
    match &row["_occurred_at"] {
        Const::Null => row["_recorded_at"].clone(),
        at => at.clone(),
    }
}

fn sessions(mut rows: Vec<Row>, gap: i64) -> Vec<Vec<Row>> {
    rows.sort_by(|left, right| compare(&happened(left), &happened(right)));
    let mut sessions: Vec<Vec<Row>> = Vec::new();
    for row in rows {
        let last = sessions.last_mut();
        let last = last.filter(|session| {
            let before = session.last().map(happened);
            match (before, happened(&row)) {
                (Some(Const::Timestamptz(before)), Const::Timestamptz(at)) => {
                    at.as_microsecond() - before.as_microsecond() <= gap * 1_000_000
                }
                _ => unreachable!("every event has a time"),
            }
        });
        match last {
            Some(session) => session.push(row),
            None => sessions.push(vec![row]),
        }
    }
    for session in &mut sessions {
        session.sort_by(|left, right| compare(&place(left), &place(right)));
    }
    sessions
}

fn both(join: &Join, left: &Row, right: Option<&Row>) -> Row {
    let mut row = Row::new();
    let mut add = |prefix: &str, side: &Side, from: Option<&Row>| {
        for (key, _) in &side.columns {
            let value = from.map_or(Const::Null, |from| from[key].clone());
            row.insert(format!("{prefix}.{key}"), value);
        }
    };
    add("l", &join.left, Some(left));
    add("r", &join.right, right);
    let none = vec![Const::Int(0); join.right.relation.width()];
    let mut order = positions(&place(left));
    order.extend(right.map_or(none, |right| positions(&place(right))));
    let mut from = positions(&sources(left));
    from.extend(right.map_or(Vec::new(), |right| positions(&sources(right))));
    from.sort_by(compare);
    from.dedup();
    row.insert(ORDER.to_owned(), Const::Array(order));
    row.insert(SOURCES.to_owned(), Const::Array(from));
    row
}

/// `aggregate` over `rows`, in their order.
fn fold(aggregate: &Aggregate, rows: &[Row]) -> Result<Const> {
    let builtin = match &aggregate.function {
        Folder::Builtin(builtin) => *builtin,
        Folder::Defined(defined) => return stepped(defined, aggregate, rows),
    };
    let count = |n: usize| Const::Int(n.try_into().expect("a short log"));
    let Some((_, arg)) = aggregate.args.first() else {
        return Ok(count(rows.len()));
    };
    let values = rows.iter().map(|row| eval(arg, row));
    let mut values = values.collect::<Result<Vec<_>>>()?;
    values.retain(|value| *value != Const::Null);
    Ok(match builtin {
        Builtin::Count => count(values.len()),
        Builtin::Sum => {
            let mut sum = Const::Null;
            for value in values {
                sum = match (sum, value) {
                    (Const::Null, first) => first,
                    // A projection adds them one at a time, and stops where that fails.
                    (Const::Int(sum), Const::Int(value)) => {
                        integer(sum.checked_add(value), Type::BigInt)?
                    }
                    (Const::Double(sum), Const::Double(value)) => Const::Double(sum + value),
                    _ => unreachable!("the binder checked these are numbers"),
                };
            }
            sum
        }
        Builtin::Min => values.into_iter().min_by(compare).unwrap_or(Const::Null),
        Builtin::Max => values.into_iter().max_by(compare).unwrap_or(Const::Null),
        Builtin::LatestByPosition => values.pop().unwrap_or(Const::Null),
        Builtin::CollectList if aggregate.ty == Type::Jsonb => {
            let values = values.iter().map(|v| v.to_json().unwrap_or_default());
            Const::Json(Value::Array(values.collect()))
        }
        Builtin::CollectList => Const::Array(values),
        Builtin::CollectSet => {
            values.sort_by(compare);
            values.dedup_by(|left, right| compare(left, right) == Ordering::Equal);
            Const::Array(values)
        }
    })
}

fn stepped(defined: &catalog::Aggregate, aggregate: &Aggregate, rows: &[Row]) -> Result<Const> {
    let mut state = defined.init.clone();
    for row in rows {
        let args = aggregate.args.iter();
        let args = args.map(|(name, arg)| Ok((format!("e.{name}"), eval(arg, row)?)));
        let mut scope = args.collect::<Result<Row>>()?;
        scope.insert("state".to_owned(), state);
        state = eval(&defined.step, &scope)?;
    }
    Ok(state)
}
