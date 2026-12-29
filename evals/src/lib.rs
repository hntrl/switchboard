//! Runs an agent's SQL for a task on a fresh log and grades what it did there. Any SQL that
//! gets the result passes: nothing compares it with the solution.

mod tasks;

use anyhow::{Context, Result, ensure};
use serde_json::Value;
use switchboard_conformance::fresh_log;
use switchboard_server::sql;
use switchboard_store::Outcome;

pub use tasks::{TASKS, Task};

const SKILL: &str = include_str!("../../skills/switchboard/SKILL.md");

/// What the agent gets: the skill, what's already in the log, and the ask.
pub fn prompt(task: &Task) -> String {
    let setup = match task.setup.trim() {
        "" => "Nothing is defined yet.".to_owned(),
        setup => format!("These statements have already run:\n\n```sql\n{setup}\n```"),
    };
    format!(
        "{SKILL}\n# Your task\n\n{setup}\n\n{}\n\nReply with the Switchboard SQL to run, in one \
         ```sql block, and nothing else.\n",
        task.ask
    )
}

/// The SQL in an agent's reply: its last code block, or all of it.
pub fn answer(reply: &str) -> &str {
    let mut blocks = reply.split("```").skip(1).step_by(2);
    let last = blocks.by_ref().last().unwrap_or(reply);
    last.strip_prefix("sql").unwrap_or(last)
}

/// Fails, saying why, unless `answer` does what `task` asks.
pub async fn grade(url: &str, task: &Task, answer: &str) -> Result<()> {
    let log = fresh_log(url, &format!("swb_eval_{}", task.name)).await?;
    if !task.setup.is_empty() {
        sql::run(&log, "setup", None, task.setup).await?;
    }
    let mut outcomes = sql::run(&log, "agent", None, answer).await?;
    if let Some(refused) = task.refused {
        ensure!(
            sql::run(&log, "rival", None, refused).await.is_err(),
            "this should have been refused: {refused}"
        );
    }
    if let Some(check) = task.check {
        outcomes = sql::run(&log, "check", None, check).await?;
    }
    let Some(Outcome::Rows { rows, .. }) = outcomes.pop() else {
        anyhow::bail!("the last statement returned no rows");
    };
    let rows: Value = rows
        .into_iter()
        .map(|row| row.into_iter().map(|(_, value)| value).collect::<Value>())
        .collect();
    let expected = (task.expect)();
    ensure!(rows == expected, "expected {expected}, got {rows}");
    Ok(())
}

/// The Postgres server to run on.
pub fn database_url() -> Result<String> {
    let name = switchboard_conformance::DATABASE_URL;
    std::env::var(name).with_context(|| format!("{name} isn't set: run `cargo xtask db`"))
}
