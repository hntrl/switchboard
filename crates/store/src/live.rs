//! Live reads: a SELECT's rows now, and again each time they change.

use std::collections::BTreeMap;

use switchboard_dialect::Diagnostic;
use switchboard_dialect::ast::{self, Source};
use switchboard_dialect::bound::View;
use tokio::sync::watch;

use crate::Store;
use crate::error::{Error, Result};
use crate::projections::projections;
use crate::statements::Outcome;

/// A SELECT that's being followed. It holds no connection while it waits.
pub struct Live {
    select: ast::Select,
    /// Whether it reads projections, and so everything else at their position too.
    is_projected: bool,
    appended: watch::Receiver<i64>,
    projected: watch::Receiver<BTreeMap<String, (i64, i64)>>,
    last: Option<Outcome>,
}

impl Store {
    /// Follows `select`. It can't read a view: those change without an event to wake on.
    pub fn live(&self, select: ast::Select) -> Result<Live> {
        for source in select.sources() {
            if let Source::Event { name, .. } = source
                && View::ALL.iter().any(|view| view.name() == name.value)
            {
                let problem = format!("a live read can't follow the view `{name}`");
                return Err(Error::Rejected(Diagnostic::new(problem, name.at).hint(
                    "follow events or a projection, or read the view with `run_statement`",
                )));
            }
        }
        Ok(Live {
            is_projected: select.as_of.is_none() && projections(&select).next().is_some(),
            select,
            appended: self.appended(),
            projected: self.projected.subscribe(),
            last: None,
        })
    }
}

impl Live {
    /// The rows, at once the first time and then when they've changed. `store` is the one
    /// that made this. Nothing comes while a projection it reads is rebuilding.
    pub async fn next(&mut self, store: &Store) -> Result<&Outcome> {
        loop {
            if self.last.is_some() {
                // The senders are the store's, which outlives this.
                let _ = if self.is_projected {
                    self.projected.changed().await
                } else {
                    self.appended.changed().await
                };
            }
            let found = match store.select(&self.select).await {
                Err(Error::Rebuilding(_)) if self.last.is_some() => continue,
                found => found?,
            };
            if self.last.as_ref() != Some(&found) {
                return Ok(self.last.insert(found));
            }
        }
    }
}
