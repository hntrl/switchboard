//! Runs the text of a `run_statement` call. Conformance and the evals use this path too.

use serde_json::{Value, json};
use switchboard_dialect::ast::{DeliverTo, Statement};
use switchboard_dialect::{Diagnostic, parse};
use switchboard_mcp_events::Listeners;
pub use switchboard_store::Failure;
use switchboard_store::{Outcome, Running};

/// Runs the statements of `text` in order as `caller`, all of them or none. Nothing runs unless
/// all of `text` parses.
///
/// With a lease's `token` they're its run's: the target is the caller, the inserts respond to
/// what was delivered, and `CURRENT` is that delivery's key.
pub async fn run(
    listeners: &Listeners,
    caller: &str,
    token: Option<&str>,
    text: &str,
) -> Result<Vec<Outcome>, Failure> {
    let mut statements = parse(text)?;
    if statements.is_empty() {
        return Err(Diagnostic::new("there's no statement to run", None).into());
    }
    let running = match token {
        Some(token) => Some(listeners.store().running(token).await?),
        None => None,
    };
    let caller = running.as_ref().map_or(caller, |running| &running.target);
    if let Some(running) = &running {
        for statement in &mut statements {
            attribute(statement, running);
        }
    }
    listeners.run_call(caller, &statements).await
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

/// What the `run_statement` tool returns for each statement.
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
