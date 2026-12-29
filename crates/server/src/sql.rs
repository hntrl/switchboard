//! Runs the text of a `switchboard_run_statement` call. Conformance and the evals use this path too.

use std::fmt;

use serde_json::{Value, json};
use switchboard_dialect::ast::{DeliverTo, Statement};
use switchboard_dialect::{Diagnostic, parse};
use switchboard_mcp_events::Listeners;
use switchboard_store::{Error, Outcome, Running};

/// Why a call stopped. The statements before `statement` took effect.
#[derive(Debug)]
pub struct Failure {
    /// 1-based, and 0 when the text didn't parse, so nothing ran.
    pub statement: usize,
    pub error: Error,
}

/// Runs the statements of `text` in order as `caller`, each in its own transaction, and
/// stops at the first that fails. Nothing runs unless all of `text` parses.
///
/// With a lease's `token` they're its run's: the target is the caller, the inserts respond to
/// what was delivered, and `CURRENT` is that delivery's key.
pub async fn run(
    listeners: &Listeners,
    caller: &str,
    token: Option<&str>,
    text: &str,
) -> Result<Vec<Outcome>, Failure> {
    let failed = |statement, error| Failure { statement, error };
    let mut statements = parse(text).map_err(|error| failed(0, error.into()))?;
    if statements.is_empty() {
        let empty = Diagnostic::new("there's no statement to run", None);
        return Err(failed(0, empty.into()));
    }
    let running = match token {
        Some(token) => {
            let running = listeners.store().running(token).await;
            Some(running.map_err(|error| failed(0, error))?)
        }
        None => None,
    };
    let caller = running.as_ref().map_or(caller, |running| &running.target);
    if let Some(running) = &running {
        for statement in &mut statements {
            attribute(statement, running);
        }
    }
    let mut outcomes = Vec::with_capacity(statements.len());
    for (n, statement) in statements.iter().enumerate() {
        match listeners.execute(caller, statement).await {
            Ok(outcome) => outcomes.push(outcome),
            Err(error) => return Err(failed(n + 1, error)),
        }
    }
    Ok(outcomes)
}

/// Says in `statement` which run it's from.
fn attribute(statement: &mut Statement, running: &Running) {
    match statement {
        Statement::Insert(insert) => {
            for id in &running.events {
                if !insert.in_response_to.contains(id) {
                    insert.in_response_to.push(id.clone());
                }
            }
        }
        Statement::CreateSubscription(subscription)
        | Statement::AlterSubscription(subscription) => {
            if let DeliverTo::Current(run) = &mut subscription.deliver_to {
                *run = Some(running.run.clone());
            }
        }
        _ => {}
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error.fmt(f)?;
        match self.statement {
            0 | 1 => Ok(()),
            n => write!(
                f,
                "\nstatement {n} failed; the {} before it took effect",
                n - 1
            ),
        }
    }
}

impl std::error::Error for Failure {}

/// What the `switchboard_run_statement` tool returns for each statement.
pub fn to_json(outcome: &Outcome) -> Value {
    match outcome {
        Outcome::Changed {
            event,
            version,
            position,
        } => json!({ "event": event, "version": version, "_position": position }),
        Outcome::McpServer {
            server,
            events,
            position,
        } => json!({ "mcp_server": server, "events": events, "_position": position }),
        Outcome::Defined {
            resource,
            name,
            position,
        } => json!({ *resource: name, "_position": position }),
        Outcome::Key {
            subscription,
            key,
            next,
        } => json!({ "subscription": subscription, "key": key, "next": next }),
        Outcome::Inserted(appended) => {
            let inserted: Vec<Value> = appended
                .iter()
                .map(|event| {
                    json!({
                        "_id": event.id,
                        "_position": event.position,
                        "duplicate": event.duplicate,
                    })
                })
                .collect();
            json!({ "inserted": inserted })
        }
        Outcome::Rows { rows, truncated } => json!({ "rows": rows, "truncated": truncated }),
    }
}
