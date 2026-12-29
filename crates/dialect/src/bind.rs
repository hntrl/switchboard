//! Resolves names against the catalog and types every expression.

use std::collections::BTreeMap;

use serde_json::{Map, Value as Json};

use crate::ast::{self, BinaryOp, Function, InsertValue, Literal, SelectItem, Source};
use crate::bound::{
    Expr, ExprKind, Insert, OrderBy, Output, PAYLOAD, Read, Relation, Row, SYSTEM_COLUMNS, Select,
    Subscription, View,
};
use crate::catalog::{Catalog, Column, Version, writable};
use crate::diagnostic::{Diagnostic, Location, Result};
use crate::print::{event_name, ident};
use crate::types::{Const, Type};

/// The columns an expression can use.
pub(crate) struct Scope {
    alias: Option<String>,
    columns: Vec<ScopeColumn>,
}

struct ScopeColumn {
    name: String,
    /// What the bound expression refers to: the name, except for the payload.
    key: String,
    ty: Type,
}

impl Scope {
    /// Only the declared columns, for `CHECK` and `UPCAST`.
    pub fn declared(columns: &[Column]) -> Self {
        Self {
            alias: None,
            columns: columns
                .iter()
                .map(|column| ScopeColumn {
                    name: column.name.clone(),
                    key: column.name.clone(),
                    ty: column.ty,
                })
                .collect(),
        }
    }

    pub fn condition(&self, expr: &ast::Expr) -> Result<Expr> {
        let bound = self.expr(expr)?;
        boolean(bound, expr.at)
    }

    fn column(&self, qualifier: Option<&ast::Name>, name: &ast::Name) -> Result<Expr> {
        if let Some(qualifier) = qualifier
            && self.alias.as_ref() != Some(&qualifier.value)
        {
            return Err(Diagnostic::new(
                format!("`{qualifier}` isn't an alias here"),
                qualifier.at,
            )
            .hint(format!(
                "write `{name}` alone; to read inside JSONB, use `->>`"
            )));
        }
        self.columns
            .iter()
            .find(|column| column.name == name.value)
            .map(|column| Expr::column(&column.key, column.ty))
            .ok_or_else(|| {
                Diagnostic::new(format!("there's no column `{name}`"), name.at).did_you_mean(
                    &name.value,
                    self.columns.iter().map(|column| column.name.as_str()),
                    ident,
                )
            })
    }

    fn expr(&self, expr: &ast::Expr) -> Result<Expr> {
        let at = expr.at;
        Ok(match &*expr.kind {
            ast::ExprKind::Column { qualifier, name } => self.column(qualifier.as_ref(), name)?,
            ast::ExprKind::Literal(value) => literal(value),
            ast::ExprKind::Not(inner) => {
                Expr::new(ExprKind::Not(self.condition(inner)?), Type::Boolean)
            }
            ast::ExprKind::Negate(inner) => {
                let bound = self.expr(inner)?;
                if !bound.ty.is_number() {
                    return Err(Diagnostic::new(format!("`-` can't take {}", bound.ty), at));
                }
                let ty = bound.ty;
                Expr::new(ExprKind::Negate(bound), ty)
            }
            ast::ExprKind::Binary { op, left, right } => self.binary(*op, left, right, at)?,
            ast::ExprKind::IsNull { expr, negated } => Expr::new(
                ExprKind::IsNull {
                    expr: self.expr(expr)?,
                    negated: *negated,
                },
                Type::Boolean,
            ),
            ast::ExprKind::In {
                expr,
                list,
                negated,
            } => {
                let mut items = vec![(self.expr(expr)?, expr.at)];
                for item in list {
                    not_null_literal(item)?;
                    items.push((self.expr(item)?, item.at));
                }
                let mut items = unify(items)?;
                let expr = items.remove(0);
                comparable(expr.ty, BinaryOp::Eq, at)?;
                Expr::new(
                    ExprKind::In {
                        expr,
                        list: items,
                        negated: *negated,
                    },
                    Type::Boolean,
                )
            }
            ast::ExprKind::EqAny { expr, array } => {
                let array_at = array.at;
                let (expr, array) = (self.expr(expr)?, self.expr(array)?);
                let Type::Array(item) = array.ty else {
                    return Err(Diagnostic::new(
                        format!("`ANY` needs an array, got {}", array.ty),
                        array_at,
                    ));
                };
                let item = Type::from(item);
                // The array keeps its type, so only the left side can convert.
                let expr = coerce(expr, item, at)?;
                Expr::new(ExprKind::EqAny { expr, array }, Type::Boolean)
            }
            ast::ExprKind::Case {
                operand,
                branches,
                otherwise,
            } => self.case(operand.as_ref(), branches, otherwise.as_ref())?,
            ast::ExprKind::Cast { expr, ty } => cast(self.expr(expr)?, *ty, at)?,
            ast::ExprKind::Call {
                function: Function::Coalesce,
                args,
            } => {
                let args = args
                    .iter()
                    .map(|arg| Ok((self.expr(arg)?, arg.at)))
                    .collect::<Result<_>>()?;
                let args = unify(args)?;
                let ty = args[0].ty;
                Expr::new(ExprKind::Coalesce(args), ty)
            }
        })
    }

    fn binary(
        &self,
        op: BinaryOp,
        left: &ast::Expr,
        right: &ast::Expr,
        at: Option<Location>,
    ) -> Result<Expr> {
        use BinaryOp::*;
        let new = |left, right, ty| Expr::new(ExprKind::Binary { op, left, right }, ty);
        Ok(match op {
            And | Or => new(self.condition(left)?, self.condition(right)?, Type::Boolean),
            Eq | NotEq | Lt | LtEq | Gt | GtEq => {
                not_null_literal(left)?;
                not_null_literal(right)?;
                let sides = vec![(self.expr(left)?, left.at), (self.expr(right)?, right.at)];
                let [left, right] = pair(unify(sides)?);
                comparable(left.ty, op, at)?;
                new(left, right, Type::Boolean)
            }
            Add | Subtract | Multiply | Divide | Modulo => {
                let sides = vec![(self.expr(left)?, left.at), (self.expr(right)?, right.at)];
                for (side, at) in &sides {
                    if !side.ty.is_number() {
                        return Err(Diagnostic::new(
                            format!("`{}` needs numbers, got {}", op.sql(), side.ty),
                            *at,
                        ));
                    }
                }
                let [left, right] = pair(unify(sides)?);
                if op == Modulo && !left.ty.is_integer() {
                    return Err(Diagnostic::new("`%` needs whole numbers", at));
                }
                let ty = left.ty;
                new(left, right, ty)
            }
            JsonGet | JsonGetText => {
                let value = self.expr(left)?;
                if value.ty != Type::Jsonb {
                    return Err(Diagnostic::new(
                        format!("`{}` reads JSONB, got {}", op.sql(), value.ty),
                        left.at,
                    ));
                }
                let key = match &*right.kind {
                    ast::ExprKind::Literal(Literal::String(_)) => self.expr(right)?,
                    ast::ExprKind::Literal(Literal::Int(index))
                        if i32::try_from(*index).is_ok() =>
                    {
                        self.expr(right)?
                    }
                    ast::ExprKind::Cast { .. } => {
                        return Err(Diagnostic::new(
                            format!("`{}` needs a string or a number after it", op.sql()),
                            right.at,
                        )
                        .hint("`::` binds first: write `(data->>'key')::INT`"));
                    }
                    _ => {
                        return Err(Diagnostic::new(
                            format!(
                                "`{}` needs a string (a key) or a number (an index) after it",
                                op.sql()
                            ),
                            right.at,
                        ));
                    }
                };
                let ty = if op == JsonGet {
                    Type::Jsonb
                } else {
                    Type::Text
                };
                new(value, key, ty)
            }
        })
    }

    fn case(
        &self,
        operand: Option<&ast::Expr>,
        branches: &[(ast::Expr, ast::Expr)],
        otherwise: Option<&ast::Expr>,
    ) -> Result<Expr> {
        let mut conditions = Vec::new();
        let mut results = Vec::new();
        for (when, then) in branches {
            conditions.push(match operand {
                Some(operand) => self.binary(BinaryOp::Eq, operand, when, when.at)?,
                None => self.condition(when)?,
            });
            results.push((self.expr(then)?, then.at));
        }
        results.push(match otherwise {
            Some(otherwise) => (self.expr(otherwise)?, otherwise.at),
            None => (literal(&Literal::Null), None),
        });
        let mut results = unify(results)?;
        let otherwise = results.pop().expect("the ELSE pushed above");
        let ty = otherwise.ty;
        Ok(Expr::new(
            ExprKind::Case {
                branches: conditions.into_iter().zip(results).collect(),
                otherwise,
            },
            ty,
        ))
    }
}

pub fn select(catalog: &Catalog, select: &ast::Select) -> Result<Select> {
    scoped(catalog, select).map(|(select, _)| select)
}

/// Binds a subscription's query, with the columns of its key. As in ORDER BY, a name is an
/// output first, then a column.
pub fn subscription(
    catalog: &Catalog,
    query: &ast::Select,
    partition_by: &[ast::Name],
) -> Result<Subscription> {
    let (query, scope) = scoped(catalog, query)?;
    if let Relation::View { view, .. } = query.relation {
        return Err(Diagnostic::new(
            format!(
                "a subscription reads events, and `{}` is a view",
                view.name()
            ),
            None,
        ));
    }
    let key = partition_by.iter().map(|name| {
        let expr = match query.outputs.iter().find(|o| o.name == name.value) {
            Some(output) => output.expr.clone(),
            None => scope.column(None, name)?,
        };
        if !expr.ty.is_ordered() {
            return Err(Diagnostic::new(
                format!("PARTITION BY can't use `{name}`: it's {}", expr.ty),
                name.at,
            ));
        }
        Ok(expr)
    });
    let key = key.collect::<Result<_>>()?;
    Ok(Subscription { query, key })
}

fn scoped(catalog: &Catalog, select: &ast::Select) -> Result<(Select, Scope)> {
    let (relation, mut scope) = from(catalog, &select.from)?;
    if let Some(alias) = &select.alias {
        scope.alias = Some(alias.value.clone());
    }
    let outputs = outputs(&scope, &select.items)?;
    let filter = select
        .filter
        .as_ref()
        .map(|filter| scope.condition(filter))
        .transpose()?;
    let mut order_by = select
        .order_by
        .iter()
        .map(|order| {
            let expr = order_key(&scope, &outputs, &order.expr)?;
            if !expr.ty.is_ordered() {
                return Err(Diagnostic::new(
                    format!("{} has no order", expr.ty),
                    order.expr.at,
                ));
            }
            Ok(OrderBy {
                expr,
                descending: order.descending,
                nulls_first: order.nulls_first.unwrap_or(order.descending),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let key: &[(&str, Type)] = match relation {
        Relation::View { view, .. } => view.key(),
        Relation::Log | Relation::Events { .. } => &SYSTEM_COLUMNS[..1],
    };
    order_by.extend(key.iter().map(|(name, ty)| OrderBy {
        expr: Expr::column(*name, *ty),
        descending: false,
        nulls_first: false,
    }));
    let select = Select {
        relation,
        outputs,
        filter,
        order_by,
        limit: select.limit,
    };
    Ok((select, scope))
}

/// As in Postgres, a bare name in ORDER BY is an output first, then a column.
fn order_key(scope: &Scope, outputs: &[Output], expr: &ast::Expr) -> Result<Expr> {
    match &*expr.kind {
        ast::ExprKind::Column {
            qualifier: None,
            name,
        } => match outputs.iter().find(|output| output.name == name.value) {
            Some(output) => Ok(output.expr.clone()),
            None => scope.expr(expr),
        },
        ast::ExprKind::Literal(_) => Err(Diagnostic::new(
            "ORDER BY needs a column, not a constant",
            expr.at,
        )),
        _ => scope.expr(expr),
    }
}

fn outputs(scope: &Scope, items: &[SelectItem]) -> Result<Vec<Output>> {
    let mut outputs: Vec<Output> = Vec::new();
    let mut push = |output: Output, at| {
        if outputs.iter().any(|other| other.name == output.name) {
            return Err(Diagnostic::new(
                format!("two outputs are named `{}`", ident(&output.name)),
                at,
            )
            .hint("name one of them with AS"));
        }
        outputs.push(output);
        Ok(())
    };
    for item in items {
        match item {
            SelectItem::Wildcard => {
                for column in &scope.columns {
                    let output = Output {
                        name: column.name.clone(),
                        expr: Expr::column(&column.key, column.ty),
                    };
                    push(output, None)?;
                }
            }
            SelectItem::Expr { expr, alias } => {
                let output = Output {
                    name: output_name(expr, alias.as_ref())?,
                    expr: scope.expr(expr)?,
                };
                push(output, expr.at)?;
            }
        }
    }
    Ok(outputs)
}

fn output_name(expr: &ast::Expr, alias: Option<&ast::Name>) -> Result<String> {
    match (alias, &*expr.kind) {
        (Some(alias), _) => Ok(alias.value.clone()),
        (None, ast::ExprKind::Column { name, .. }) => Ok(name.value.clone()),
        (None, _) => Err(Diagnostic::new("this output needs a name", expr.at)
            .hint(format!("write `{expr} AS <name>`"))),
    }
}

fn from(catalog: &Catalog, sources: &[Source]) -> Result<(Relation, Scope)> {
    let system = SYSTEM_COLUMNS.iter().map(|(name, ty)| ScopeColumn {
        name: (*name).to_owned(),
        key: (*name).to_owned(),
        ty: *ty,
    });
    let payload = ScopeColumn {
        name: "data".to_owned(),
        key: PAYLOAD.to_owned(),
        ty: Type::Jsonb,
    };
    if sources.contains(&Source::Log) {
        if sources.len() > 1 {
            return Err(Diagnostic::new(
                "`log` is already every event: read it alone",
                None,
            ));
        }
        let scope = Scope {
            alias: None,
            columns: system.chain([payload]).collect(),
        };
        return Ok((Relation::Log, scope));
    }
    if let [
        Source::Event {
            name,
            version: None,
        },
    ] = sources
        && let Some(view) = View::ALL.into_iter().find(|v| v.name() == name.value)
    {
        let columns = view.columns().iter().map(|(name, ty)| ScopeColumn {
            name: (*name).to_owned(),
            key: (*name).to_owned(),
            ty: *ty,
        });
        let scope = Scope {
            alias: None,
            columns: columns.collect(),
        };
        let rows = catalog.rows(view);
        return Ok((Relation::View { view, rows }, scope));
    }
    let mut reads: BTreeMap<String, Read> = BTreeMap::new();
    for source in sources {
        let (events, version) = match source {
            Source::Log => unreachable!("handled above"),
            Source::Event { name, version } => (vec![(catalog.event(name)?, name.at)], *version),
            Source::Prefix(name) => (
                catalog
                    .under(name)?
                    .into_iter()
                    .map(|e| (e, name.at))
                    .collect(),
                None,
            ),
        };
        for (event, at) in events {
            let latest = event.latest().number;
            let version = version.unwrap_or(latest);
            if event.version(version).is_none() {
                return Err(Diagnostic::new(
                    format!("`{}` has no version {version}", event_name(&event.name)),
                    at,
                )
                .hint(format!(
                    "its versions are {} to {latest}",
                    event.first().number
                )));
            }
            let read = Read {
                event: event.clone(),
                version,
            };
            if let Some(other) = reads.insert(event.name.clone(), read)
                && other.version != version
            {
                return Err(Diagnostic::new(
                    format!("`{}` is read at two versions", event_name(&event.name)),
                    at,
                ));
            }
        }
    }
    let reads: Vec<Read> = reads.into_values().collect();
    let shared = shared_columns(&reads);
    let is_union = !matches!(sources, [Source::Event { .. }]);
    let declared = shared
        .iter()
        // On a union, `data` is the payload.
        .filter(|(name, _)| !(is_union && name == "data"))
        .map(|(name, ty)| ScopeColumn {
            name: name.clone(),
            key: name.clone(),
            ty: *ty,
        });
    let mut columns: Vec<ScopeColumn> = system.chain(declared).collect();
    if is_union {
        columns.push(payload);
    }
    let relation = Relation::Events {
        reads,
        columns: shared.into_iter().map(|(name, _)| name).collect(),
    };
    Ok((
        relation,
        Scope {
            alias: None,
            columns,
        },
    ))
}

/// The columns every read has with the same type, in the first one's order.
fn shared_columns(reads: &[Read]) -> Vec<(String, Type)> {
    let versions: Vec<&Version> = reads
        .iter()
        .map(|read| read.event.version(read.version).expect("checked in from()"))
        .collect();
    versions[0]
        .columns
        .iter()
        .filter(|column| {
            versions
                .iter()
                .all(|v| v.column(&column.name).is_some_and(|c| c.ty == column.ty))
        })
        .map(|column| (column.name.clone(), column.ty))
        .collect()
}

/// Binds `UPCAST FROM <old> AS SELECT …` to an expression per column of `new`. An item named
/// in the SELECT wins over `*`, and `*` skips columns `new` doesn't have.
pub(crate) fn upcast(upcast: &ast::Upcast, old: &Version, new: &Version) -> Result<Vec<Expr>> {
    let scope = Scope::declared(&old.columns);
    let mut named: BTreeMap<String, (Expr, Option<Location>)> = BTreeMap::new();
    let mut wildcard = false;
    for item in &upcast.items {
        match item {
            SelectItem::Wildcard => wildcard = true,
            SelectItem::Expr { expr, alias } => {
                let name = output_name(expr, alias.as_ref())?;
                if new.column(&name).is_none() {
                    return Err(Diagnostic::new(
                        format!("version {} has no column `{}`", new.number, ident(&name)),
                        expr.at,
                    ));
                }
                let bound = scope.expr(expr)?;
                if named.insert(name.clone(), (bound, expr.at)).is_some() {
                    return Err(Diagnostic::new(
                        format!("the UPCAST sets `{}` twice", ident(&name)),
                        expr.at,
                    ));
                }
            }
        }
    }
    new.columns
        .iter()
        .map(|column| {
            if let Some((expr, at)) = named.remove(&column.name) {
                return coerce(expr, column.ty, at);
            }
            match old.column(&column.name) {
                Some(before) if wildcard => {
                    if before.ty != column.ty && !before.ty.widens_to(column.ty) {
                        return Err(Diagnostic::new(
                            format!(
                                "`*` can't carry `{}` from {} to {}",
                                ident(&column.name),
                                before.ty,
                                column.ty
                            ),
                            None,
                        )
                        .hint(format!("add `<expression> AS {}`", ident(&column.name))));
                    }
                    coerce(Expr::column(&column.name, before.ty), column.ty, None)
                }
                _ if column.not_null => Err(Diagnostic::new(
                    format!(
                        "the UPCAST doesn't set `{}`, which is NOT NULL",
                        ident(&column.name)
                    ),
                    None,
                )),
                _ => Ok(Expr::null(column.ty)),
            }
        })
        .collect()
}

pub fn insert(catalog: &Catalog, insert: &ast::Insert) -> Result<Insert> {
    writable(&insert.event)?;
    let event = catalog.event(&insert.event)?;
    let version = event.latest();
    enum Target<'a> {
        Id,
        OccurredAt,
        Declared(&'a Column),
    }
    let mut targets = Vec::new();
    for (n, name) in insert.columns.iter().enumerate() {
        if insert.columns[..n].contains(name) {
            return Err(Diagnostic::new(
                format!("`{name}` is listed twice"),
                name.at,
            ));
        }
        targets.push(match name.value.as_str() {
            "_id" => Target::Id,
            "_occurred_at" => Target::OccurredAt,
            "_in_response_to" => {
                return Err(
                    Diagnostic::new("`_in_response_to` isn't set as a column", name.at).hint(
                        format!(
                            "INSERT INTO {} IN RESPONSE TO ('<id>') (…) VALUES (…)",
                            event_name(&event.name)
                        ),
                    ),
                );
            }
            system if system.starts_with('_') => {
                return Err(Diagnostic::new(
                    format!("the layer sets `{name}`; a writer can set `_id` and `_occurred_at`"),
                    name.at,
                ));
            }
            declared => Target::Declared(version.column(declared).ok_or_else(|| {
                Diagnostic::new(
                    format!("`{}` has no column `{name}`", event_name(&event.name)),
                    name.at,
                )
                .did_you_mean(
                    declared,
                    version.columns.iter().map(|c| c.name.as_str()),
                    ident,
                )
            })?),
        });
    }
    for column in version.columns.iter().filter(|column| column.not_null) {
        if !insert.columns.iter().any(|name| name.value == column.name) {
            return Err(missing(&column.name, insert.event.at));
        }
    }
    let rows = insert
        .rows
        .iter()
        .map(|values| {
            let mut row = Row::default();
            for ((target, name), value) in targets.iter().zip(&insert.columns).zip(values) {
                let ty = match target {
                    Target::Id => Type::Text,
                    Target::OccurredAt => Type::Timestamptz,
                    Target::Declared(column) => column.ty,
                };
                let value = constant(value, ty).map_err(|problem| {
                    Diagnostic::new(format!("`{name}` is {ty}: {problem}"), name.at)
                })?;
                match (target, value) {
                    (Target::Id, Const::Text(id)) if id.is_empty() => {
                        return Err(Diagnostic::new("`_id` can't be empty", name.at));
                    }
                    (Target::Id, Const::Text(id)) => row.id = Some(id),
                    (Target::OccurredAt, Const::Timestamptz(at)) => row.occurred_at = Some(at),
                    (Target::Declared(column), value) => match value.to_json() {
                        Some(value) => {
                            row.data.insert(column.name.clone(), value);
                        }
                        None if column.not_null => return Err(missing(&column.name, name.at)),
                        None => {}
                    },
                    // NULL: the layer generates `_id`, and `_occurred_at` stays unknown.
                    (Target::Id | Target::OccurredAt, _) => {}
                }
            }
            Ok(row)
        })
        .collect::<Result<_>>()?;
    Ok(Insert {
        event: event.clone(),
        in_response_to: insert.in_response_to.clone(),
        rows,
    })
}

/// The payload of an event that arrived as JSON, to store under `version`. Each declared
/// column takes its type's spelling. A field with no column stays as it came, so reading the
/// payload from `log` shows everything that arrived.
pub fn payload(version: &Version, mut data: Map<String, Json>) -> Result<Map<String, Json>> {
    let mut row = Map::new();
    for column in &version.columns {
        let Some(value) = data.remove(&column.name) else {
            continue;
        };
        let value = Const::from_json(value, column.ty).map_err(|problem| {
            Diagnostic::new(
                format!("`{}` is {}: {problem}", ident(&column.name), column.ty),
                None,
            )
        })?;
        if let Some(value) = value.to_json() {
            row.insert(column.name.clone(), value);
        }
    }
    row.extend(data);
    Ok(row)
}

fn missing(column: &str, at: Option<Location>) -> Diagnostic {
    Diagnostic::new(format!("`{}` is NOT NULL", ident(column)), at)
}

/// A `VALUES` literal as a `ty`.
pub(crate) fn constant(value: &InsertValue, ty: Type) -> std::result::Result<Const, String> {
    let literal = match (value, ty) {
        (InsertValue::Array(items), Type::Array(item)) => {
            let items = items
                .iter()
                .map(|literal| match scalar(literal, item.into())? {
                    Const::Null => Err("arrays can't hold NULL".to_owned()),
                    value => Ok(value),
                })
                .collect::<std::result::Result<_, _>>()?;
            return Ok(Const::Array(items));
        }
        (InsertValue::Array(_), _) => return Err("got an array".to_owned()),
        (InsertValue::Literal(literal), _) => literal,
    };
    scalar(literal, ty)
}

fn scalar(literal: &Literal, ty: Type) -> std::result::Result<Const, String> {
    match (literal, ty) {
        (Literal::Null, _) => Ok(Const::Null),
        (Literal::Bool(value), Type::Boolean) => Ok(Const::Bool(*value)),
        (Literal::Int(value), Type::BigInt) => Ok(Const::Int(*value)),
        (Literal::Int(value), Type::Int) => i32::try_from(*value)
            .map(|_| Const::Int(*value))
            .map_err(|_| format!("{value} doesn't fit")),
        #[expect(clippy::cast_precision_loss, reason = "what DOUBLE PRECISION means")]
        (Literal::Int(value), Type::Double) => Ok(Const::Double(*value as f64)),
        (Literal::Float(value), Type::Double) => Ok(Const::Double(*value)),
        (Literal::String(text), Type::Array(_)) => Err(format!("got '{text}'; write ARRAY[…]")),
        (Literal::String(text), _) => Const::from_text(text, ty),
        _ => Err(format!("got {literal}")),
    }
}

fn literal(literal: &Literal) -> Expr {
    let (value, ty) = match literal {
        // Untyped until something beside it has a type.
        Literal::Null => (Const::Null, Type::Text),
        Literal::Bool(value) => (Const::Bool(*value), Type::Boolean),
        Literal::Int(value) if i32::try_from(*value).is_ok() => (Const::Int(*value), Type::Int),
        Literal::Int(value) => (Const::Int(*value), Type::BigInt),
        Literal::Float(value) => (Const::Double(*value), Type::Double),
        Literal::String(value) => (Const::Text(value.clone()), Type::Text),
    };
    Expr::new(ExprKind::Const(value), ty)
}

fn is_untyped(expr: &Expr) -> bool {
    matches!(
        &*expr.kind,
        ExprKind::Const(Const::Null | Const::Text(_)) if expr.ty == Type::Text
    )
}

fn not_null_literal(expr: &ast::Expr) -> Result<()> {
    match &*expr.kind {
        ast::ExprKind::Literal(Literal::Null) => Err(Diagnostic::new(
            "comparing with NULL is never true",
            expr.at,
        )
        .hint("use `IS NULL` or `IS NOT NULL`")),
        _ => Ok(()),
    }
}

/// Converts `exprs` to one type: the first that isn't a bare string or NULL, widened to hold
/// the others. Text beside another type is the side to cast, so the other type wins.
fn unify(exprs: Vec<(Expr, Option<Location>)>) -> Result<Vec<Expr>> {
    let mut common: Option<Type> = None;
    for (expr, _) in exprs.iter().filter(|(expr, _)| !is_untyped(expr)) {
        common = match common {
            Some(ty) if ty != Type::Text && !ty.widens_to(expr.ty) => Some(ty),
            _ => Some(expr.ty),
        };
    }
    let common = common.unwrap_or(Type::Text);
    exprs
        .into_iter()
        .map(|(expr, at)| coerce(expr, common, at))
        .collect()
}

/// `expr` as a `ty`, where that loses nothing: a string literal is read as the type, and
/// numbers widen.
fn coerce(expr: Expr, ty: Type, at: Option<Location>) -> Result<Expr> {
    if expr.ty == ty {
        return Ok(expr);
    }
    if is_untyped(&expr) {
        let ExprKind::Const(value) = *expr.kind else {
            unreachable!("untyped expressions are constants");
        };
        let value = match value {
            Const::Text(text) => {
                Const::from_text(&text, ty).map_err(|problem| Diagnostic::new(problem, at))?
            }
            other => other,
        };
        return Ok(Expr::new(ExprKind::Const(value), ty));
    }
    if expr.ty.widens_to(ty) {
        return Ok(Expr::new(ExprKind::Cast(expr), ty));
    }
    let problem = Diagnostic::new(format!("expected {ty}, got {}", expr.ty), at);
    Err(match (expr.ty, ty) {
        (Type::Jsonb, _) | (_, Type::Jsonb) => {
            problem.hint("read JSONB as text with `->>`, then cast it: `(data->>'key')::INT`")
        }
        _ if expr.ty.casts_to(ty) => problem.hint(format!("cast it: `(…)::{ty}`")),
        _ => problem,
    })
}

fn cast(expr: Expr, ty: Type, at: Option<Location>) -> Result<Expr> {
    if expr.ty == ty || is_untyped(&expr) && !(ty.is_number() || ty == Type::Boolean) {
        return coerce(expr, ty, at);
    }
    if !expr.ty.casts_to(ty) {
        return Err(Diagnostic::new(
            format!("can't cast {} to {ty}", expr.ty),
            at,
        ));
    }
    Ok(Expr::new(ExprKind::Cast(expr), ty))
}

fn boolean(expr: Expr, at: Option<Location>) -> Result<Expr> {
    if expr.ty == Type::Boolean || *expr.kind == ExprKind::Const(Const::Null) {
        return coerce(expr, Type::Boolean, at);
    }
    Err(Diagnostic::new(
        format!("expected a condition, got {}", expr.ty),
        at,
    ))
}

fn comparable(ty: Type, op: BinaryOp, at: Option<Location>) -> Result<()> {
    let is_equality = matches!(op, BinaryOp::Eq | BinaryOp::NotEq);
    match ty {
        Type::Array(_) => {
            Err(Diagnostic::new("arrays can't be compared", at).hint("use `x = ANY(array)`"))
        }
        Type::Jsonb if !is_equality => Err(Diagnostic::new(
            format!("`{}` can't compare JSONB", op.sql()),
            at,
        )
        .hint("read it as text with `->>`, then cast it: `(data->>'key')::INT`")),
        _ => Ok(()),
    }
}

fn pair(mut exprs: Vec<Expr>) -> [Expr; 2] {
    let right = exprs.pop().expect("two expressions");
    let left = exprs.pop().expect("two expressions");
    [left, right]
}
