//! A comma in FROM is a union. This catches the ones written as a join, and says how to write
//! that.

use crate::ast::{BinaryOp, Expr, ExprKind, Join, Name, Select, SelectItem, Source};
use crate::diagnostic::{Diagnostic, Result};

/// Fails if `select` treats the sources of its union as the sides of a join: one before the
/// last has an alias, or a column is written as one source's. `aliases` has what follows each
/// source, and the last one's is the alias of the union.
pub fn refuse_join(select: &Select, aliases: &[Option<Name>], can_join: bool) -> Result<()> {
    let Some((union, others)) = aliases
        .split_last()
        .filter(|(_, others)| !others.is_empty())
    else {
        return Ok(());
    };
    let side = |qualifier: &Name| {
        let of = |n: &usize| match &aliases[*n] {
            Some(alias) => alias == qualifier,
            None => {
                let name = name(&select.from[*n]);
                name == qualifier.value || last(name) == qualifier.value
            }
        };
        (0..aliases.len()).find(of)
    };
    let mut select = select.clone();
    let mut used = None;
    qualifiers(&mut select, &mut |qualifier| {
        if used.is_none() && Some(&*qualifier) != union.as_ref() && side(qualifier).is_some() {
            used = qualifier.at;
        }
    });
    let Some(at) = others
        .iter()
        .flatten()
        .map(|alias| alias.at)
        .next()
        .or(used.map(Some))
    else {
        return Ok(());
    };
    let problem = Diagnostic::new("a comma in FROM is a union here, not a join", at);
    if !can_join {
        return Err(problem.hint(
            "a subscription can't join, but a projection can; to get the events of both, leave \
             out the aliases",
        ));
    }
    let ([left, right], None) = (&select.from[..], &select.join) else {
        return Err(problem.hint(
            "a query has one `JOIN … ON`: join two of them in a projection, and join that with \
             the next",
        ));
    };
    let mut names = [0, 1].map(|n| match &aliases[n] {
        Some(alias) => alias.value.clone(),
        None => last(name(&select.from[n])).to_owned(),
    });
    if names[0] == names[1] {
        names = ["l".to_owned(), "r".to_owned()];
    }
    let [left_alias, right_alias] = names.each_ref().map(|name| Name::from(name.as_str()));
    let (left, right) = (left.clone(), right.clone());
    qualifiers(&mut select, &mut |qualifier| {
        if let Some(n) = side(qualifier) {
            qualifier.value.clone_from(&names[n]);
        }
    });
    let (on, filter): (Vec<Expr>, Vec<Expr>) = conditions(select.filter.take())
        .into_iter()
        .partition(|condition| is_between(condition, &names));
    let Some(on) = all(on) else {
        return Err(problem.hint(format!(
            "to join them, write `FROM {left} AS {left_alias} JOIN {right} AS {right_alias} \
             ON {left_alias}.<column> = {right_alias}.<column>`"
        )));
    };
    let joined = Select {
        from: vec![left],
        alias: Some(left_alias),
        join: Some(Join {
            is_left: false,
            source: right,
            alias: Some(right_alias),
            on,
        }),
        filter: all(filter),
        ..select
    };
    let star = match joined.items.contains(&SelectItem::Wildcard) {
        true => ", with the columns you need for `*`",
        false => "",
    };
    Err(problem.hint(format!("to join them, write `{joined}`{star}")))
}

fn name(source: &Source) -> &str {
    match source {
        Source::Log => "log",
        Source::Event { name, .. } | Source::Prefix(name) => &name.value,
        Source::Cron(_) => "cron",
    }
}

fn last(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// Visits what's before the dot of every column in `select`.
fn qualifiers(select: &mut Select, visit: &mut dyn FnMut(&mut Name)) {
    fn inside(expr: &mut Expr, visit: &mut dyn FnMut(&mut Name)) {
        if let ExprKind::Column {
            qualifier: Some(qualifier),
            ..
        } = &mut *expr.kind
        {
            visit(qualifier);
        }
        for child in expr.children_mut() {
            inside(child, visit);
        }
    }
    let items = select.items.iter_mut().filter_map(|item| match item {
        SelectItem::Wildcard => None,
        SelectItem::Expr { expr, .. } => Some(expr),
    });
    let others = select.join.iter_mut().map(|join| &mut join.on);
    let others = others.chain(&mut select.filter).chain(&mut select.group_by);
    let order_by = select.order_by.iter_mut().map(|order| &mut order.expr);
    let others = others.chain(&mut select.having).chain(order_by);
    for expr in items.chain(others) {
        inside(expr, visit);
    }
}

/// The parts of `filter` that AND joins.
fn conditions(filter: Option<Expr>) -> Vec<Expr> {
    let mut found = Vec::new();
    let mut waiting: Vec<Expr> = filter.into_iter().collect();
    while let Some(expr) = waiting.pop() {
        match *expr.kind {
            ExprKind::Binary {
                op: BinaryOp::And,
                left,
                right,
            } => waiting.extend([right, left]),
            _ => found.push(expr),
        }
    }
    found
}

fn all(conditions: Vec<Expr>) -> Option<Expr> {
    conditions.into_iter().reduce(|left, right| {
        let op = BinaryOp::And;
        ExprKind::Binary { op, left, right }.into()
    })
}

/// Whether `condition` is an `=` between a column of each of `names`.
fn is_between(condition: &Expr, names: &[String; 2]) -> bool {
    let of = |side: &Expr| match &*side.kind {
        ExprKind::Column {
            qualifier: Some(qualifier),
            ..
        } => names.iter().position(|name| *name == qualifier.value),
        _ => None,
    };
    match &*condition.kind {
        ExprKind::Binary {
            op: BinaryOp::Eq,
            left,
            right,
        } => matches!((of(left), of(right)), (Some(l), Some(r)) if l != r),
        _ => false,
    }
}
