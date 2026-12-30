//! Resolves names against the catalog and types every expression.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Map, Value as Json};

use crate::ast::{self, BinaryOp, Builtin, Function, InsertValue, Literal, SelectItem, Source};
use crate::bound::{
    self, Expr, ExprKind, Fold, Folder, Insert, Join, OrderBy, Output, PAYLOAD, Read, Relation,
    Row, SOURCES, SYSTEM_COLUMNS, Select, Side, Subscription, View, WINDOWSTART,
};
use crate::catalog::{Aggregate, Catalog, Column, Version, writable};
use crate::diagnostic::{Diagnostic, Location, Result};
use crate::lower::no_function;
use crate::print::{event_name, ident};
use crate::types::{Const, Scalar, Type};

/// The columns an expression can use.
pub(crate) struct Scope {
    columns: Vec<ScopeColumn>,
    /// Set where there's a `GROUP BY`, or an aggregate without one. `columns` is empty then.
    group: Option<Box<Group>>,
}

#[derive(Clone)]
struct ScopeColumn {
    /// The source's alias, or its name if it's a projection.
    qualifier: Option<String>,
    name: String,
    /// What the bound expression refers to: the name, except for the payload and in a join.
    key: String,
    ty: Type,
}

impl ScopeColumn {
    fn new(name: &str, ty: Type) -> Self {
        Self {
            qualifier: None,
            name: name.to_owned(),
            key: name.to_owned(),
            ty,
        }
    }
}

struct Group {
    /// The rows that are grouped.
    input: Scope,
    keys: Vec<Expr>,
    is_session: bool,
    reads_events: bool,
    defined: BTreeMap<String, Arc<Aggregate>>,
    /// The aggregates bound so far.
    aggregates: RefCell<Vec<bound::Aggregate>>,
}

impl Scope {
    fn new(columns: Vec<ScopeColumn>) -> Self {
        Self {
            columns,
            group: None,
        }
    }

    /// Only the declared columns, for `CHECK` and `UPCAST`.
    pub fn declared(columns: &[Column]) -> Self {
        let columns = columns.iter();
        Self::new(columns.map(|c| ScopeColumn::new(&c.name, c.ty)).collect())
    }

    pub fn condition(&self, expr: &ast::Expr) -> Result<Expr> {
        let bound = self.expr(expr)?;
        boolean(bound, expr.at)
    }

    fn column(&self, qualifier: Option<&ast::Name>, name: &ast::Name) -> Result<Expr> {
        let is_from = |column: &ScopeColumn| {
            qualifier.is_none_or(|qualifier| column.qualifier.as_ref() == Some(&qualifier.value))
        };
        if let Some(qualifier) = qualifier
            && !self.columns.iter().any(is_from)
        {
            if qualifier.value.contains('.') {
                return Err(Diagnostic::new(
                    format!(
                        "`{}.{name}` has too many parts for a column",
                        qualifier.value
                    ),
                    qualifier.at,
                )
                .hint("write the column alone, or `alias.column`"));
            }
            return Err(Diagnostic::new(
                format!("`{qualifier}` isn't an alias here"),
                qualifier.at,
            )
            .hint(format!(
                "write `{name}` alone; to read inside JSONB, use `->>`"
            )));
        }
        let columns = self.columns.iter().filter(|column| is_from(column));
        let mut named = columns.clone().filter(|column| column.name == name.value);
        match (named.next(), named.next_back()) {
            // Where the state and the event both have a `state`, it's `e.state` that isn't
            // the state.
            (Some(_), Some(column)) if column.key == name.value => {
                Ok(Expr::column(&column.key, column.ty))
            }
            (Some(_), Some(_)) => Err(Diagnostic::new(
                format!("both sides of the JOIN have a column `{name}`"),
                name.at,
            )
            .hint("say which, with the side's alias before it")),
            (Some(column), None) => Ok(Expr::column(&column.key, column.ty)),
            (None, _) => Err(
                Diagnostic::new(format!("there's no column `{name}`"), name.at).did_you_mean(
                    &name.value,
                    columns.map(|column| column.name.as_str()),
                    ident,
                ),
            ),
        }
    }

    fn expr(&self, expr: &ast::Expr) -> Result<Expr> {
        let at = expr.at;
        if let Some(group) = &self.group
            && let Some(found) = group.expr(expr)?
        {
            return Ok(found);
        }
        Ok(match &*expr.kind {
            ast::ExprKind::Aggregate { name, .. } if Builtin::named(&name.value).is_some() => {
                return Err(Diagnostic::new(
                    format!("the aggregate `{}()` can't go here", name.value),
                    at,
                )
                .hint("aggregates go in SELECT, HAVING and ORDER BY, and not inside each other"));
            }
            ast::ExprKind::Aggregate { name, .. } => return Err(no_function(&name.value, at)),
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
            ast::ExprKind::Between {
                expr,
                low,
                high,
                negated,
            } => {
                let low = self.binary(BinaryOp::GtEq, expr, low, at)?;
                let high = self.binary(BinaryOp::LtEq, expr, high, at)?;
                let (op, left, right) = (BinaryOp::And, low, high);
                let within = Expr::new(ExprKind::Binary { op, left, right }, Type::Boolean);
                match negated {
                    true => Expr::new(ExprKind::Not(within), Type::Boolean),
                    false => within,
                }
            }
            ast::ExprKind::Like {
                expr,
                pattern,
                ignores_case,
                negated,
            } => {
                let of = coerce(self.expr(expr)?, Type::Text, expr.at)?;
                let bound = coerce(self.expr(pattern)?, Type::Text, pattern.at)?;
                if let ExprKind::Const(Const::Text(text)) = &*bound.kind
                    && text.bytes().rev().take_while(|b| *b == b'\\').count() % 2 == 1
                {
                    return Err(Diagnostic::new(
                        "a pattern can't end with a backslash: it escapes what comes next",
                        pattern.at,
                    )
                    .hint("write `\\\\` to match a backslash"));
                }
                Expr::new(
                    ExprKind::Like {
                        expr: of,
                        pattern: bound,
                        ignores_case: *ignores_case,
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
                function: Function::ToJsonb,
                args,
            } => Expr::new(ExprKind::ToJsonb(self.expr(&args[0])?), Type::Jsonb),
            ast::ExprKind::Call {
                function: Function::JsonbSet,
                args,
            } => {
                let ast::ExprKind::Literal(Literal::String(path)) = &*args[1].kind else {
                    return Err(Diagnostic::new("the path has to be a string", args[1].at)
                        .hint("write `'{status}'`, or `'{a,b}'` for `b` inside `a`"));
                };
                Expr::new(
                    ExprKind::JsonbSet {
                        target: coerce(self.expr(&args[0])?, Type::Jsonb, args[0].at)?,
                        path: json_path(path).map_err(|p| Diagnostic::new(p, args[1].at))?,
                        value: to_jsonb_hint(coerce(
                            self.expr(&args[2])?,
                            Type::Jsonb,
                            args[2].at,
                        ))?,
                    },
                    Type::Jsonb,
                )
            }
            ast::ExprKind::Call { function, args } => self.call(*function, args, at)?,
        })
    }

    fn call(&self, function: Function, args: &[ast::Expr], at: Option<Location>) -> Result<Expr> {
        let args = args.iter().map(|arg| Ok((self.expr(arg)?, arg.at)));
        let args = args.collect::<Result<Vec<_>>>()?;
        let of = |args: Vec<(Expr, _)>, types: &[Type]| -> Result<Vec<Expr>> {
            let args = args.into_iter().zip(types);
            args.map(|((arg, at), ty)| coerce(arg, *ty, at)).collect()
        };
        use Type::{Double, Int, Text};
        let (args, ty) = match function {
            Function::Coalesce | Function::Nullif | Function::Greatest | Function::Least => {
                let args = unify(args)?;
                let ty = args[0].ty;
                match function {
                    Function::Coalesce => {}
                    Function::Nullif => comparable(ty, BinaryOp::Eq, at)?,
                    _ => comparable(ty, BinaryOp::Gt, at)?,
                }
                (args, ty)
            }
            // As in Postgres, a whole number becomes a double here too.
            Function::Round => (of(args, &[Double])?, Double),
            Function::Lower | Function::Upper | Function::Trim => (of(args, &[Text])?, Text),
            Function::Length => (of(args, &[Text])?, Int),
            Function::Substring => (of(args, &[Text, Int, Int])?, Text),
            Function::JsonbSet | Function::ToJsonb => unreachable!("bound in expr()"),
        };
        Ok(Expr::new(ExprKind::Call { function, args }, ty))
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
            Concat => {
                let sides = [(self.expr(left)?, left.at), (self.expr(right)?, right.at)];
                if sides.iter().all(|(side, _)| side.ty != Type::Text) {
                    let got = format!("`||` joins text, got {}", sides[0].0.ty);
                    return Err(Diagnostic::new(got, at));
                }
                // As in Postgres, a value beside text is written out.
                let [left, right] = sides.map(|(side, at)| match side.ty {
                    ty if ty != Type::Text && ty.casts_to(Type::Text) => cast(side, Type::Text, at),
                    _ => coerce(side, Type::Text, at),
                });
                new(left?, right?, Type::Text)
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

impl Group {
    /// `expr` as a column of the fold, if it's one: an aggregate, what a `GROUP BY` names, or
    /// the window's start.
    fn expr(&self, expr: &ast::Expr) -> Result<Option<Expr>> {
        match &*expr.kind {
            ast::ExprKind::Literal(_) => return Ok(None),
            ast::ExprKind::Aggregate { name, arg } => {
                let bound = self.aggregate(name, arg.as_ref(), expr.at)?;
                let ty = bound.ty;
                let mut aggregates = self.aggregates.borrow_mut();
                let known = aggregates.iter().position(|other| *other == bound);
                let n = known.unwrap_or(aggregates.len());
                if known.is_none() {
                    aggregates.push(bound);
                }
                return Ok(Some(Expr::column(format!("a{n}"), ty)));
            }
            ast::ExprKind::Column {
                qualifier: None,
                name,
            } if self.is_session && name.value == WINDOWSTART => {
                return Ok(Some(Expr::column(WINDOWSTART, Type::Timestamptz)));
            }
            _ if !expr.aggregates().is_empty() => return Ok(None),
            _ => {}
        }
        let is_column = matches!(&*expr.kind, ast::ExprKind::Column { .. });
        let bound = match self.input.expr(expr) {
            Ok(bound) => bound,
            // The window's start may be deeper inside.
            Err(_) if self.is_session && !is_column => return Ok(None),
            Err(problem) => return Err(problem),
        };
        if let Some(n) = self.keys.iter().position(|key| *key == bound) {
            return Ok(Some(Expr::column(format!("k{n}"), bound.ty)));
        }
        if is_column {
            return Err(Diagnostic::new(
                format!("`{expr}` isn't in GROUP BY, so a group has many of it"),
                expr.at,
            )
            .hint(format!(
                "add it to GROUP BY, or fold it: `LATEST_BY_POSITION({expr})`"
            )));
        }
        Ok(None)
    }

    fn aggregate(
        &self,
        name: &ast::Name,
        arg: Option<&ast::Expr>,
        at: Option<Location>,
    ) -> Result<bound::Aggregate> {
        let builtin = Builtin::named(&name.value);
        let is_ordered = matches!(builtin, None | Some(Builtin::LatestByPosition));
        if let Some(builtin) = builtin {
            if is_ordered && !self.reads_events {
                return Err(not_positioned(name, at));
            }
            return builtin_aggregate(&self.input, builtin, arg, at);
        }
        let Some(defined) = self.defined.get(&name.value) else {
            let known = Builtin::ALL.iter().map(|aggregate| aggregate.name());
            return Err(no_function(&name.value, at).did_you_mean(
                &name.value,
                known.chain(self.defined.keys().map(String::as_str)),
                str::to_owned,
            ));
        };
        if !self.reads_events {
            return Err(not_positioned(name, at));
        }
        if arg.is_some() {
            return Err(Diagnostic::new(format!("`{name}` folds whole events"), at)
                .hint(format!("write `{name}(*)`")));
        }
        let columns = defined.columns.iter().map(|(column, ty)| {
            let expr = self.input.column(None, &column.as_str().into());
            match expr {
                Ok(expr) if expr.ty == *ty => Ok((column.clone(), expr)),
                Ok(expr) => Err(format!("`{}` is {}, not {ty}", ident(column), expr.ty)),
                Err(_) => Err(format!("there's no `{}`", ident(column))),
            }
        });
        let args = columns.collect::<Result<_, String>>().map_err(|problem| {
            Diagnostic::new(format!("`{name}` can't fold these events: {problem}"), at)
        })?;
        Ok(bound::Aggregate {
            function: Folder::Defined(defined.clone()),
            args,
            ty: defined.state,
        })
    }
}

fn not_positioned(name: &ast::Name, at: Option<Location>) -> Diagnostic {
    Diagnostic::new(
        format!("`{name}` folds events in `_position` order, and these rows have none"),
        at,
    )
    .hint("group the events themselves")
}

fn builtin_aggregate(
    input: &Scope,
    builtin: Builtin,
    arg: Option<&ast::Expr>,
    at: Option<Location>,
) -> Result<bound::Aggregate> {
    let name = builtin.name();
    let Some(arg) = arg else {
        if builtin == Builtin::Count {
            return Ok(bound::Aggregate {
                function: Folder::Builtin(builtin),
                args: Vec::new(),
                ty: Type::BigInt,
            });
        }
        return Err(Diagnostic::new(format!("`{name}` needs a column"), at));
    };
    let mut bound = input.expr(arg)?;
    let refused = |needs: &str| {
        Err(Diagnostic::new(
            format!("`{name}` needs {needs}, got {}", bound.ty),
            arg.at,
        ))
    };
    let ty = match builtin {
        Builtin::Count => Type::BigInt,
        Builtin::Sum if bound.ty.is_integer() => {
            bound = coerce(bound, Type::BigInt, arg.at)?;
            Type::BigInt
        }
        Builtin::Sum if bound.ty == Type::Double => Type::Double,
        Builtin::Sum => return refused("numbers"),
        Builtin::Min | Builtin::Max if !bound.ty.is_ordered() => {
            return refused("values with an order");
        }
        Builtin::Min | Builtin::Max | Builtin::LatestByPosition => bound.ty,
        Builtin::CollectList if bound.ty == Type::Jsonb => Type::Jsonb,
        Builtin::CollectList | Builtin::CollectSet => match bound.ty.scalar() {
            Some(scalar) => Type::Array(scalar),
            None => return refused("text, numbers or booleans"),
        },
    };
    Ok(bound::Aggregate {
        function: Folder::Builtin(builtin),
        args: vec![(String::new(), bound)],
        ty,
    })
}

/// The segments of a `jsonb_set` path. Ones that would need quotes aren't supported.
fn json_path(text: &str) -> Result<Vec<String>, String> {
    let inner = text
        .strip_prefix('{')
        .and_then(|text| text.strip_suffix('}'));
    let segments: Vec<String> = inner
        .unwrap_or_default()
        .split(',')
        .map(str::to_owned)
        .collect();
    let is_plain = |segment: &String| {
        let plain = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
        !segment.is_empty() && segment.chars().all(plain) && !segment.eq_ignore_ascii_case("null")
    };
    if segments.iter().all(is_plain) {
        return Ok(segments);
    }
    Err(format!(
        "'{text}' isn't a path: write '{{status}}', or '{{a,b}}' for `b` inside `a`"
    ))
}

fn to_jsonb_hint(value: Result<Expr>) -> Result<Expr> {
    value.map_err(|problem| match problem.message.starts_with("expected") {
        true => problem.hint("make it JSONB with `to_jsonb(…)`"),
        false => problem,
    })
}

pub fn select(catalog: &Catalog, select: &ast::Select) -> Result<Select> {
    let (bound, _) = scoped(catalog, select)?;
    if select.as_of.is_some()
        && let Relation::View { view, .. } = bound.relation
    {
        return Err(Diagnostic::new(
            format!("`{}` shows only how things are now", view.name()),
            None,
        )
        .hint("the log has the changes: `SELECT * FROM system.subscription.*`"));
    }
    Ok(bound)
}

/// Binds a subscription's query, with the columns of its key and of its options. As in ORDER BY,
/// a name is an output first, then a column.
pub fn subscription(
    catalog: &Catalog,
    query: &ast::Select,
    partition_by: &[ast::Name],
    options: &[(&ast::OptionDef, ast::Name)],
) -> Result<Subscription> {
    let ticks = match query.from.as_slice() {
        [Source::Cron(cron)] => Some(cron.ticks(query)),
        _ => None,
    };
    let (query, scope) = scoped(catalog, ticks.as_ref().unwrap_or(query))?;
    let what = match &query.relation {
        Relation::Log | Relation::Events { .. } => None,
        Relation::View { view, .. } => Some(format!("`{}` is a view", view.name())),
        Relation::Projection(projection) => {
            Some(format!("`{}` is a projection", ident(&projection.name)))
        }
        Relation::Fold(_) | Relation::Join(_) => Some("an aggregate isn't one".to_owned()),
    };
    if let Some(what) = what {
        return Err(Diagnostic::new(
            format!("a subscription reads events, and {what}"),
            None,
        ));
    }
    let column = |name: &ast::Name| match query.outputs.iter().find(|o| o.name == name.value) {
        Some(output) => Ok(output.expr.clone()),
        None => scope.column(None, name),
    };
    let key = partition_by.iter().map(|name| {
        let expr = column(name)?;
        if !expr.ty.is_ordered() {
            return Err(Diagnostic::new(
                format!("PARTITION BY can't use `{name}`: it's {}", expr.ty),
                name.at,
            ));
        }
        Ok(expr)
    });
    let key = key.collect::<Result<_>>()?;
    let options = options.iter().map(|(def, name)| {
        let expr = column(name)?;
        let problem = format!("`{}` is {}, and `{name}` is {}", def.name, def.ty, expr.ty);
        let expr = coerce(expr, def.ty, name.at).map_err(|_| Diagnostic::new(problem, name.at))?;
        Ok((def.name.value.clone(), expr))
    });
    let options = options.collect::<Result<_>>()?;
    Ok(Subscription {
        query,
        key,
        options,
    })
}

/// Binds a projection's query, without an order.
pub fn projection(catalog: &Catalog, query: &ast::Select) -> Result<Select> {
    for item in &query.items {
        let SelectItem::Expr { expr, alias } = item else {
            continue;
        };
        let name = output_name(expr, alias.as_ref())?;
        if name == SOURCES || alias.is_some() && name.starts_with('_') {
            return Err(Diagnostic::new(
                format!("a projection can't name a column `{}`", ident(&name)),
                expr.at,
            )
            .hint("every row gets its own `_sources`, and other names with `_` are the layer's"));
        }
    }
    let (mut bound, _) = scoped(catalog, query)?;
    match &bound.relation {
        Relation::View { view, .. } => {
            return Err(Diagnostic::new(
                format!(
                    "a projection reads events and projections, and `{}` is a view",
                    view.name()
                ),
                None,
            ));
        }
        Relation::Fold(fold) if !fold.relation.is_events() => {
            return Err(Diagnostic::new(
                "a projection's GROUP BY folds events, which never change once they're in",
                None,
            )
            .hint("group the events in one projection, and join that in another"));
        }
        _ => {}
    }
    // From the `*` of another projection.
    bound.outputs.retain(|output| output.name != SOURCES);
    bound.order_by.clear();
    Ok(bound)
}

/// Binds a new aggregate, whose place among them all is `id`.
pub fn aggregate(catalog: &Catalog, new: &ast::Aggregate, id: usize) -> Result<Aggregate> {
    let (relation, mut columns) = from(catalog, &new.from, Some(&new.row))?;
    if !relation.is_events() {
        return Err(Diagnostic::new("an aggregate folds events", new.name.at));
    }
    if new.row.value == "state" {
        return Err(Diagnostic::new("`state` is the state's name", new.row.at));
    }
    for column in &mut columns {
        column.key = format!("e.{}", column.name);
    }
    columns.push(ScopeColumn::new("state", new.state));
    let step = Scope::new(columns).expr(&new.step);
    let step = step.and_then(|step| coerce(step, new.state, None));
    // Its places are in the string, not in the statement.
    let mut step = step.map_err(|problem| Diagnostic {
        message: format!("in STEP, {}", problem.message),
        at: new.name.at,
        ..problem
    })?;
    let mut used = BTreeMap::new();
    step.columns(&mut |key, ty| {
        if let Some(name) = key.strip_prefix("e.") {
            used.insert(name.to_owned(), ty);
        }
    });
    let init = constant(&new.init, new.state).map_err(|problem| {
        Diagnostic::new(format!("INIT is {}: {problem}", new.state), new.name.at)
    })?;
    Ok(Aggregate {
        id,
        name: new.name.value.clone(),
        state: new.state,
        init,
        step,
        columns: used.into_iter().collect(),
        definition: new.clone(),
    })
}

fn scoped(catalog: &Catalog, select: &ast::Select) -> Result<(Select, Scope)> {
    let (mut relation, columns) = joined(catalog, select)?;
    let mut scope = Scope::new(columns);
    let filter = select.filter.as_ref();
    let mut filter = filter.map(|filter| scope.condition(filter)).transpose()?;
    let ordered = select.order_by.iter().map(|order| &order.expr);
    let folds = |item: &SelectItem| matches!(item, SelectItem::Expr { expr, .. } if !expr.aggregates().is_empty());
    let is_grouped = !select.group_by.is_empty()
        || select.session.is_some()
        || select.having.is_some()
        || select.items.iter().any(folds)
        || ordered.clone().any(|expr| !expr.aggregates().is_empty());
    if let Relation::View { view, .. } = &relation
        && (is_grouped || select.distinct)
    {
        let problem = match is_grouped {
            true => format!("`{}` can't be grouped", view.name()),
            false => format!("`{}` can't be read with DISTINCT", view.name()),
        };
        return Err(Diagnostic::new(problem, None));
    }
    if is_grouped {
        if select.session.is_some() && !relation.is_events() {
            return Err(Diagnostic::new(
                "WINDOW SESSION goes by when events happened, so it reads events",
                None,
            ));
        }
        let keys = select.group_by.iter();
        let keys = keys.map(|key| group_key(&scope, &select.items, key));
        scope = Scope {
            columns: Vec::new(),
            group: Some(Box::new(Group {
                keys: keys.collect::<Result<_>>()?,
                input: scope,
                is_session: select.session.is_some(),
                reads_events: relation.is_events(),
                defined: catalog.aggregates.clone(),
                aggregates: RefCell::default(),
            })),
        };
    }
    let mut outputs = outputs(&scope, &select.items)?;
    let having = select.having.as_ref();
    let having = having.map(|having| scope.condition(having)).transpose()?;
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
                expr: match select.distinct {
                    true => distinct_key(&outputs, &expr, order.expr.at)?,
                    false => expr,
                },
                descending: order.descending,
                nulls_first: order.nulls_first.unwrap_or(order.descending),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    if let Some(group) = &scope.group {
        relation = Relation::Fold(Box::new(Fold {
            relation,
            filter: filter.take(),
            keys: group.keys.clone(),
            aggregates: group.aggregates.take(),
            session: select.session,
        }));
        filter = having;
    }
    if select.distinct {
        (relation, outputs) = distinct(relation, filter.take(), outputs)?;
    }
    let key = relation.key().into_iter();
    order_by.extend(key.map(|(name, ty)| OrderBy {
        expr: Expr::column(name, ty),
        descending: false,
        nulls_first: false,
    }));
    let select = Select {
        relation,
        outputs,
        filter,
        order_by,
        limit: select.limit,
        offset: select.offset.unwrap_or(0),
    };
    Ok((select, scope))
}

/// The rows of `relation` grouped by all that's selected from them, so each comes once, in the
/// place of its first.
fn distinct(
    relation: Relation,
    filter: Option<Expr>,
    outputs: Vec<Output>,
) -> Result<(Relation, Vec<Output>)> {
    if let Some(Output { name, expr }) = outputs.iter().find(|o| !o.expr.ty.is_ordered()) {
        let problem = format!("DISTINCT can't compare `{}`: it's {}", ident(name), expr.ty);
        return Err(Diagnostic::new(problem, None).hint("leave it out, or select a part of it"));
    }
    let (names, keys): (Vec<String>, Vec<Expr>) =
        outputs.into_iter().map(|o| (o.name, o.expr)).unzip();
    let outputs = names.into_iter().zip(&keys).enumerate();
    let outputs = outputs.map(|(n, (name, key))| Output {
        name,
        expr: Expr::column(format!("k{n}"), key.ty),
    });
    let outputs = outputs.collect();
    let fold = Fold {
        relation,
        filter,
        keys,
        aggregates: Vec::new(),
        session: None,
    };
    Ok((Relation::Fold(Box::new(fold)), outputs))
}

/// The column of [`distinct`]'s groups that `expr` is.
fn distinct_key(outputs: &[Output], expr: &Expr, at: Option<Location>) -> Result<Expr> {
    let n = outputs.iter().position(|output| output.expr == *expr);
    let n = n.ok_or_else(|| {
        Diagnostic::new("with DISTINCT, ORDER BY takes only what's selected", at)
            .hint("rows that are the same can differ in anything else")
    })?;
    Ok(Expr::column(format!("k{n}"), expr.ty))
}

/// As in Postgres, a bare name in GROUP BY is a column first, then an output.
fn group_key(scope: &Scope, items: &[SelectItem], key: &ast::Expr) -> Result<Expr> {
    let mut expr = key;
    if let ast::ExprKind::Column {
        qualifier: None,
        name,
    } = &*key.kind
        && !scope.columns.iter().any(|column| column.name == name.value)
    {
        let named = items.iter().find_map(|item| match item {
            SelectItem::Expr { expr, alias } if alias.as_ref() == Some(name) => Some(expr),
            _ => None,
        });
        expr = named.unwrap_or(key);
    }
    if matches!(&*expr.kind, ast::ExprKind::Literal(_)) {
        return Err(Diagnostic::new(
            "GROUP BY needs a column, not a constant",
            key.at,
        ));
    }
    let bound = scope.expr(expr)?;
    if !bound.ty.is_ordered() {
        return Err(Diagnostic::new(
            format!("GROUP BY can't use {}", bound.ty),
            key.at,
        ));
    }
    Ok(bound)
}

/// What a FROM reads, with its JOIN.
fn joined(catalog: &Catalog, select: &ast::Select) -> Result<(Relation, Vec<ScopeColumn>)> {
    let (left, left_columns) = from(catalog, &select.from, select.alias.as_ref())?;
    let Some(join) = &select.join else {
        return Ok((left, left_columns));
    };
    let right = std::slice::from_ref(&join.source);
    let (right, right_columns) = from(catalog, right, join.alias.as_ref())?;
    for relation in [&left, &right] {
        if let Relation::View { view, .. } = relation {
            return Err(Diagnostic::new(
                format!("`{}` can't be joined", view.name()),
                None,
            ));
        }
    }
    let same = |side: &[ScopeColumn]| side.first().and_then(|column| column.qualifier.clone());
    if let Some(name) = same(&left_columns)
        && same(&right_columns).as_ref() == Some(&name)
    {
        return Err(Diagnostic::new(
            format!("both sides of the JOIN are `{}`", ident(&name)),
            join.on.at,
        )
        .hint("give each its own alias"));
    }
    let side = |relation, columns: &[ScopeColumn]| Side {
        relation,
        columns: columns.iter().map(|c| (c.key.clone(), c.ty)).collect(),
    };
    let (left, right) = (side(left, &left_columns), side(right, &right_columns));
    let prefixed = |prefix: &'static str, columns: Vec<ScopeColumn>| {
        columns.into_iter().map(move |column| ScopeColumn {
            key: format!("{prefix}{}", column.key),
            ..column
        })
    };
    let columns = prefixed("l.", left_columns).chain(prefixed("r.", right_columns));
    let scope = Scope::new(columns.collect());
    let mut on = Vec::new();
    equalities(&scope, &join.on, &mut on)?;
    let join = Join {
        left,
        right,
        is_left: join.is_left,
        on,
    };
    Ok((Relation::Join(Box::new(join)), scope.columns))
}

/// Splits an ON into the pairs that have to be equal, the left side's first.
fn equalities(scope: &Scope, on: &ast::Expr, pairs: &mut Vec<(Expr, Expr)>) -> Result<()> {
    let refused = || {
        Diagnostic::new(
            "ON takes only `=` between the two sides, joined by AND",
            on.at,
        )
        .hint("write `a.x = b.x AND a.y = b.y`, and any other condition in WHERE")
    };
    match &*on.kind {
        ast::ExprKind::Binary {
            op: BinaryOp::And,
            left,
            right,
        } => {
            equalities(scope, left, pairs)?;
            return equalities(scope, right, pairs);
        }
        ast::ExprKind::Binary {
            op: BinaryOp::Eq, ..
        } => {}
        _ => return Err(refused()),
    }
    let ExprKind::Binary {
        mut left,
        mut right,
        ..
    } = *scope.expr(on)?.kind
    else {
        unreachable!("an `=` binds to one");
    };
    // The one side that the expression reads, taken off its columns' keys.
    let side = |expr: &mut Expr| {
        let mut sides = Vec::new();
        expr.columns(&mut |key, _| {
            sides.push(key.starts_with("l."));
            key.drain(..2);
        });
        sides.dedup();
        match sides[..] {
            [is_left] => Some(is_left),
            _ => None,
        }
    };
    if !left.ty.is_ordered() {
        return Err(Diagnostic::new(
            format!("ON can't compare {}", left.ty),
            on.at,
        ));
    }
    match (side(&mut left), side(&mut right)) {
        (Some(true), Some(false)) => pairs.push((left, right)),
        (Some(false), Some(true)) => pairs.push((right, left)),
        _ => return Err(refused()),
    }
    Ok(())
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
            SelectItem::Wildcard if scope.group.is_some() => {
                return Err(Diagnostic::new("`*` can't be grouped", None)
                    .hint("name the columns in GROUP BY, and fold the others"));
            }
            SelectItem::Wildcard if scope.columns.iter().any(|c| c.key.starts_with("l.")) => {
                return Err(Diagnostic::new("`*` can't be used with a JOIN", None)
                    .hint("name the columns you need"));
            }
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

/// The rows of `sources`, and their columns under `alias`.
fn from(
    catalog: &Catalog,
    sources: &[Source],
    alias: Option<&ast::Name>,
) -> Result<(Relation, Vec<ScopeColumn>)> {
    let (relation, mut columns) = read(catalog, sources)?;
    if let Some(alias) = alias {
        for column in &mut columns {
            column.qualifier = Some(alias.value.clone());
        }
    }
    Ok((relation, columns))
}

fn read(catalog: &Catalog, sources: &[Source]) -> Result<(Relation, Vec<ScopeColumn>)> {
    let system = SYSTEM_COLUMNS
        .iter()
        .map(|(name, ty)| ScopeColumn::new(name, *ty));
    let payload = ScopeColumn {
        key: PAYLOAD.to_owned(),
        ..ScopeColumn::new("data", Type::Jsonb)
    };
    let cron = sources.iter().find_map(|source| match source {
        Source::Cron(cron) => Some(cron),
        _ => None,
    });
    if let Some(cron) = cron {
        return Err(Diagnostic::new(
            "only a subscription reads `CRON(…)`, and it reads nothing else",
            cron.schedule.at,
        )
        .hint("`SELECT * FROM system.cron.ticked` reads the ticks so far"));
    }
    if sources.contains(&Source::Log) {
        if sources.len() > 1 {
            return Err(Diagnostic::new(
                "`log` is already every event: read it alone",
                None,
            ));
        }
        return Ok((Relation::Log, system.chain([payload]).collect()));
    }
    if let [
        Source::Event {
            name,
            version: None,
        },
    ] = sources
    {
        if let Some(view) = View::ALL.into_iter().find(|v| v.name() == name.value) {
            let columns = view.columns().iter();
            let columns = columns.map(|(name, ty)| ScopeColumn::new(name, *ty));
            let rows = catalog.rows(view);
            return Ok((Relation::View { view, rows }, columns.collect()));
        }
        if !name.value.contains('.') {
            let projection = catalog.projected(name)?;
            let columns = projection
                .columns
                .iter()
                .map(|(name, ty)| (name.as_str(), *ty));
            let columns = columns.chain([(SOURCES, Type::Array(Scalar::BigInt))]);
            let columns = columns.map(|(column, ty)| ScopeColumn {
                qualifier: Some(name.value.clone()),
                ..ScopeColumn::new(column, ty)
            });
            let columns = columns.collect();
            return Ok((Relation::Projection(Box::new(projection)), columns));
        }
    }
    let projection = sources.iter().find_map(|source| match source {
        Source::Event { name, .. } if catalog.projections.contains_key(&name.value) => Some(name),
        _ => None,
    });
    if let Some(name) = projection {
        return Err(Diagnostic::new(
            format!("`{name}` is a projection: read it alone, without a version"),
            name.at,
        )
        .hint("to put two together, use `JOIN … ON`"));
    }
    let mut reads: BTreeMap<String, Read> = BTreeMap::new();
    for source in sources {
        let (events, version) = match source {
            Source::Log | Source::Cron(_) => unreachable!("handled above"),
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
        .map(|(name, ty)| ScopeColumn::new(name, *ty));
    let mut columns: Vec<ScopeColumn> = system.chain(declared).collect();
    if is_union {
        columns.push(payload);
    }
    let relation = Relation::Events {
        reads,
        columns: shared.into_iter().map(|(name, _)| name).collect(),
    };
    Ok((relation, columns))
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
            .code(problem.0)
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
        (Literal::String(text), _) => Const::from_text(text, ty).map_err(|problem| problem.1),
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
                Const::from_text(&text, ty).map_err(|problem| Diagnostic::new(problem.1, at))?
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
