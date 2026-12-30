//! Subscriptions as nothing takes from them: each one's queue of events per key.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use switchboard_dialect::ast::{self, Source, Statement};
use switchboard_dialect::bound::{self, View};
use switchboard_dialect::catalog::Change;
use switchboard_dialect::types::Const;

use crate::eval::{eval, holds};
use crate::{Error, Log, Outcome, Result, Row};

#[derive(Default)]
pub struct Queue {
    /// The last position it read.
    read: usize,
    keys: BTreeMap<String, Key>,
}

#[derive(Default)]
struct Key {
    /// The last position it got past.
    position: usize,
    waiting: BTreeSet<usize>,
}

impl Log {
    /// The event that records `change`, if it's to a target type, a target or a subscription.
    pub(crate) fn delivery(&self, change: &Change) -> (&'static str, Value) {
        let dropped = |name: &str| json!({ "name": name });
        match change {
            Change::TargetType(ty) => {
                let statement = Statement::CreateTargetType {
                    if_not_exists: false,
                    target_type: ast::TargetType::clone(ty),
                };
                let data = json!({
                    "name": ty.name.value,
                    "version": ty.version,
                    "definition": statement.to_string(),
                });
                match self.catalog.target_type(&ty.name) {
                    Ok(_) => ("system.target_type.altered", data),
                    Err(_) => ("system.target_type.created", data),
                }
            }
            Change::DroppedTargetType(ty) => {
                ("system.target_type.dropped", dropped(&ty.name.value))
            }
            Change::Target(target) => {
                let data =
                    json!({ "name": target.name, "type": target.ty, "options": target.options });
                match self.catalog.target(&target.name.as_str().into()) {
                    Ok(_) => ("system.target.altered", data),
                    Err(_) => ("system.target.created", data),
                }
            }
            Change::DroppedTarget(target) => ("system.target.dropped", dropped(&target.name)),
            Change::Subscribed(new) if self.queues.contains_key(&new.name) => {
                ("system.subscription.altered", new.to_json())
            }
            Change::Subscribed(new) => ("system.subscription.created", new.to_json()),
            Change::Unsubscribed(old) => ("system.subscription.dropped", dropped(&old.name)),
            _ => unreachable!("Log::change records the others"),
        }
    }

    /// Gives a new subscription its queue, or sorts an altered one's again. `position` is
    /// where the statement was recorded, and the catalog has it already.
    pub(crate) fn subscribed(&mut self, name: &str, position: usize) -> Result<()> {
        let subscription = self.catalog.subscription(&name.into())?.clone();
        let Some(mut queue) = self.queues.remove(name) else {
            let from = subscription.from_position.map(|n| n.saturating_sub(1));
            let read = from.map_or(position, |n| usize::try_from(n).expect("64 bits"));
            let queue = Queue {
                read,
                ..Queue::default()
            };
            self.queues.insert(name.to_owned(), queue);
            return Ok(());
        };
        let matches = self.matches(&subscription.bind(&self.catalog)?)?;
        for (key, held) in &mut queue.keys {
            let Some(next) = held.waiting.first().copied() else {
                continue;
            };
            let matches = matches.iter().filter(|(_, matched)| matched == key);
            let waiting = matches.map(|(at, _)| *at);
            held.waiting = waiting
                .filter(|at| (next..=queue.read).contains(at))
                .collect();
        }
        self.queues.insert(name.to_owned(), queue);
        Ok(())
    }

    /// Queues what each subscription hasn't read yet.
    pub(crate) fn route(&mut self, name: &str) -> Result<()> {
        let subscription = self.catalog.subscription(&name.into())?;
        let matches = self.matches(&subscription.bind(&self.catalog)?)?;
        let head = self.events.len();
        let queue = self.queues.get_mut(name).expect("one per subscription");
        for (at, key) in matches {
            if at > queue.read {
                queue.keys.entry(key).or_default().waiting.insert(at);
            }
        }
        queue.read = head.max(queue.read);
        Ok(())
    }

    /// [`Self::route`] for every subscription, if `select` reads a view that counts them.
    pub(crate) fn route_for(&mut self, select: &ast::Select) -> Result<()> {
        let counts = [View::Keys, View::Targets, View::Subscriptions].map(View::name);
        let reads = |source: &Source| matches!(source, Source::Event { name, .. } if counts.contains(&name.value.as_str()));
        if select.from.iter().any(reads) {
            for name in self.queues.keys().cloned().collect::<Vec<_>>() {
                self.route(&name)?;
            }
        }
        Ok(())
    }

    /// The position and key of every event that `subscription` matches.
    fn matches(&self, subscription: &bound::Subscription) -> Result<Vec<(usize, String)>> {
        let mut matches = Vec::new();
        for row in self.relation(&subscription.query.relation, self.events.len())? {
            let filter = subscription.query.filter.as_ref();
            if filter.map_or(Ok(Some(true)), |filter| holds(filter, &row))? != Some(true) {
                continue;
            }
            let Const::Int(position) = row["_position"] else {
                unreachable!("every event has a position");
            };
            let parts = subscription.key.iter();
            let parts = parts.map(|part| Ok(eval(part, &row)?.to_json().unwrap_or_default()));
            let key = match &parts.collect::<Result<Vec<Value>>>()?[..] {
                [] | [Value::Null] => String::new(),
                [Value::String(text)] => text.clone(),
                [part] => part.to_string(),
                parts => {
                    let parts: Vec<String> = parts.iter().map(Value::to_string).collect();
                    format!("[{}]", parts.join(", "))
                }
            };
            matches.push((usize::try_from(position).expect("positive"), key));
        }
        Ok(matches)
    }

    pub(crate) fn skip(&mut self, statement: &Statement) -> Result<Outcome> {
        let refused = |why: &str| Error::Rejected(why.to_owned());
        let (Statement::ResumeKey { subscription, .. } | Statement::SkipEvent { subscription, .. }) =
            statement
        else {
            unreachable!("Log::execute sends only these");
        };
        self.catalog.subscription(subscription)?;
        let Statement::SkipEvent { key, position, .. } = statement else {
            return Err(refused("nothing is ever parked here"));
        };
        self.route(&subscription.value)?;
        let queue = self.queues.get_mut(&subscription.value);
        let keys = &mut queue.expect("one per subscription").keys;
        let held = keys.get_mut(key).ok_or_else(|| refused("no such key"))?;
        let position = usize::try_from(*position).expect("64 bits");
        let is_next = held.waiting.first() == Some(&position);
        if !held.waiting.remove(&position) {
            return Err(refused("it isn't waiting"));
        }
        if is_next {
            held.position = position;
        }
        Ok(Outcome::Skipped {
            next: held.waiting.first().copied(),
        })
    }

    /// The rows of `view`, given the part the catalog has.
    pub(crate) fn view(&self, view: View, known: &[Vec<Const>]) -> Result<Vec<Row>> {
        let text = |text: &str| Const::Text(text.to_owned());
        let int = |n: usize| Const::Int(n.try_into().expect("a short log"));
        let lag = |queue: &Queue| {
            queue
                .keys
                .values()
                .map(|key| key.waiting.len())
                .sum::<usize>()
        };
        let mut rows: Vec<Vec<Const>> = known.to_vec();
        match view {
            View::McpServers
            | View::TargetTypes
            | View::Events
            | View::Subscriptions
            | View::Deliveries => {}
            View::Projections => {
                let head = self.events.len();
                for row in &mut rows {
                    let Const::Text(name) = &row[0] else {
                        unreachable!("a name is text");
                    };
                    // One that fails has stopped somewhere.
                    let projection = self.catalog.projected(&name.as_str().into())?;
                    self.projection(&projection, head)?;
                    row.extend([int(head), Const::Int(0), text("running"), Const::Null]);
                }
            }
            View::Targets => {
                for row in &mut rows {
                    let users = self.catalog.subscriptions();
                    let users = users.filter(|s| text(&s.deliver_to) == row[0]);
                    let backlog = users.map(|user| lag(&self.queues[&user.name])).sum();
                    row.extend([Const::Int(0), int(backlog)]);
                }
            }
            View::Keys => {
                for (name, queue) in &self.queues {
                    rows.extend(queue.keys.iter().map(|(key, held)| {
                        vec![
                            text(name),
                            text(key),
                            int(held.position),
                            int(held.waiting.len()),
                            Const::Null,
                            Const::Null,
                            Const::Int(0),
                            Const::Null,
                            text("idle"),
                        ]
                    }));
                }
            }
        }
        let columns = view.columns().iter().map(|(name, _)| (*name).to_owned());
        let rows = rows.into_iter();
        Ok(rows.map(|row| columns.clone().zip(row).collect()).collect())
    }
}
