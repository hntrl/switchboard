//! Projections and aggregates in the catalog.

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::ast::{self, Name, Source, Statement};
use crate::bind;
use crate::bound::{self, Expr};
use crate::catalog::{Catalog, Change};
use crate::delivery::{breaks, exists, in_use, unknown};
use crate::diagnostic::{Diagnostic, Result};
use crate::types::{Const, Type};

#[derive(Debug, Clone, PartialEq)]
pub struct Projection {
    pub name: String,
    pub version: u32,
    pub query: ast::Select,
}

/// A fold that `CREATE AGGREGATE` made. There's no way to change or drop one.
#[derive(Debug, Clone, PartialEq)]
pub struct Aggregate {
    /// Its place among them all, from 1.
    pub id: usize,
    pub name: String,
    pub state: Type,
    pub init: Const,
    /// The next state, from the column `state` and the event's, which have `e.` before them.
    pub step: Expr,
    /// The event's columns that `step` reads.
    pub columns: Vec<(String, Type)>,
    pub definition: ast::Aggregate,
}

impl Projection {
    /// The projections it reads directly.
    fn reads(&self) -> impl Iterator<Item = &str> {
        self.query.sources().filter_map(|source| match source {
            Source::Event { name, .. } if !name.value.contains('.') => Some(name.value.as_str()),
            _ => None,
        })
    }
}

impl Catalog {
    pub fn projection(&self, name: &Name) -> Result<&Arc<Projection>> {
        self.projections.get(&name.value).ok_or_else(|| {
            let problem = unknown("projection", name, self.projections.keys());
            match problem.hint {
                Some(_) => problem,
                None => problem.hint("an event's name has a dot in it, such as `github.push`"),
            }
        })
    }

    pub fn projections(&self) -> impl Iterator<Item = &Arc<Projection>> {
        self.projections.values()
    }

    /// The projections whose new version isn't read yet, each with the columns it still has.
    #[must_use]
    pub fn serving(&self, columns: Vec<(String, Vec<(String, Type)>)>) -> Self {
        let mut serving = self.clone();
        serving.serving = columns.into_iter().collect();
        serving
    }

    /// The projection `name`, with its query and all that it reads bound.
    pub fn projected(&self, name: &Name) -> Result<bound::Projection> {
        let query = bind::projection(self, &self.projection(name)?.query)?;
        let columns = query.outputs.iter().map(|o| (o.name.clone(), o.expr.ty));
        let serving = self.serving.get(&name.value).cloned();
        Ok(bound::Projection {
            name: name.value.clone(),
            columns: serving.unwrap_or_else(|| columns.collect()),
            query,
        })
    }

    /// Checks a statement about a projection or an aggregate.
    pub(crate) fn projecting(&self, statement: &Statement) -> Result<Change> {
        match statement {
            Statement::CreateProjection {
                projection: name,
                query,
            } => {
                if self.projections.contains_key(&name.value) {
                    return Err(exists("projection", name)
                        .hint(format!("`ALTER PROJECTION {name} AS SELECT …` changes it")));
                }
                if name.value == "log" || name.value.contains('.') {
                    return Err(Diagnostic::new(
                        format!("a projection can't be named `{name}`"),
                        name.at,
                    ));
                }
                bind::projection(self, query)?;
                Ok(Change::Projected(Arc::new(Projection {
                    name: name.value.clone(),
                    version: 1,
                    query: query.clone(),
                })))
            }
            Statement::AlterProjection {
                projection: name,
                query,
            } => {
                let new = Projection {
                    name: name.value.clone(),
                    version: self.projection(name)?.version + 1,
                    query: query.clone(),
                };
                if self.reads(&new, &name.value) {
                    return Err(Diagnostic::new(
                        format!("the projection `{name}` would read itself"),
                        name.at,
                    ));
                }
                bind::projection(self, query)?;
                let change = Change::Projected(Arc::new(new));
                self.keeps_dependents([&change])?;
                Ok(change)
            }
            Statement::DropProjection { projection: name } => {
                let projection = self.projection(name)?;
                let mut users = self.projections.values();
                if let Some(user) = users.find(|user| user.reads().any(|read| read == name.value)) {
                    return Err(in_use("projection", name, "the projection", &user.name));
                }
                Ok(Change::DroppedProjection(projection.clone()))
            }
            Statement::CreateAggregate(new) => {
                let name = &new.name;
                let is_function = ast::Function::ALL.iter().any(|f| f.name() == name.value);
                if self.aggregates.contains_key(&name.value)
                    || is_function
                    || ast::Builtin::named(&name.value).is_some()
                {
                    return Err(exists("aggregate", name).hint("create it under another name"));
                }
                let aggregate = bind::aggregate(self, new, self.aggregates.len() + 1)?;
                Ok(Change::Aggregate(Arc::new(aggregate)))
            }
            _ => unreachable!("Catalog::check sends only these"),
        }
    }

    /// Whether `projection` reads the one called `name`, directly or through others.
    fn reads(&self, projection: &Projection, name: &str) -> bool {
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut waiting: Vec<&str> = projection.reads().collect();
        while let Some(read) = waiting.pop() {
            if seen.insert(read)
                && let Some(read) = self.projections.get(read)
            {
                waiting.extend(read.reads());
            }
        }
        seen.contains(name)
    }

    /// Fails if a subscription, a projection or an aggregate wouldn't work after `changes` to
    /// what it reads.
    pub fn keeps_dependents<'a>(
        &self,
        changes: impl IntoIterator<Item = &'a Change>,
    ) -> Result<()> {
        if self.subscriptions.is_empty()
            && self.projections.is_empty()
            && self.aggregates.is_empty()
        {
            return Ok(());
        }
        let mut after = self.clone();
        for change in changes {
            after.apply(change.clone());
        }
        for subscription in self.subscriptions.values() {
            subscription.bind(&after).map_err(|problem| {
                breaks("subscription", &subscription.name, &problem.message, None)
                    .hint("alter or drop the subscription first")
            })?;
        }
        for aggregate in self.aggregates.values() {
            let name = &aggregate.name;
            match bind::aggregate(&after, &aggregate.definition, aggregate.id) {
                Ok(bound) if bound == **aggregate => {}
                Ok(_) => {
                    let problem = "a column it reads would have another type";
                    return Err(breaks("aggregate", name, problem, None));
                }
                Err(problem) => return Err(breaks("aggregate", name, &problem.message, None)),
            }
        }
        for projection in after.projections.values() {
            bind::projection(&after, &projection.query).map_err(|problem| {
                breaks("projection", &projection.name, &problem.message, None)
                    .hint("alter or drop the projection first")
            })?;
        }
        Ok(())
    }
}
