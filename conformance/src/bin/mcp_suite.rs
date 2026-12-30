//! Runs the MCP conformance suite's events scenarios against a fresh log, and compares what fails
//! with mcp-expected-failures.yml. `cargo xtask mcp-conformance` gets the suite and runs this.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use switchboard_conformance::{fresh_log, serve};
use switchboard_mcp_events::Listeners;
use switchboard_server::sql;
use tokio::process::Command;

const CALLER: &str = "suite";
const EXPECTED: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/mcp-expected-failures.yml");

/// Each scenario, and the seconds between events while it runs. Polls are watched for six seconds.
/// A stream has to go quiet for 15, or it sends no heartbeat.
const SCENARIOS: &[(&str, u64)] = &[
    ("events-discovery", 2),
    ("events-poll", 2),
    ("events-push", 20),
    ("events-webhook", 2),
    ("events-webhook-delivery", 2),
];

/// The scenarios use the first event type listed, so its name comes before `system`.
const SETUP: &str = "CREATE EVENT suite.sent VERSION 1 (n INT)";

#[tokio::main]
async fn main() -> Result<()> {
    let suite = std::env::args().nth(1);
    let suite = suite.context("usage: mcp_suite <the suite's index.js>")?;
    let log = fresh_log("swb_mcp_suite").await?;
    sql::run(&log, CALLER, None, SETUP).await?;
    let (url, _serving) = serve(log.clone(), 0, Vec::new()).await;
    let mut failed = Vec::new();
    for (scenario, seconds) in SCENARIOS {
        let mut node = Command::new("node");
        node.args([&suite, "server", "--url", &url, "--scenario", scenario])
            .args(["--expected-failures", EXPECTED, "--timeout", "120000"])
            // It's code from outside, so it gets none of the secrets there may be here.
            .env_clear()
            .envs(std::env::var_os("PATH").map(|path| ("PATH", path)))
            .kill_on_drop(true);
        let output = tokio::select! {
            output = node.output() => output.context("couldn't run node")?,
            error = insert(&log, Duration::from_secs(*seconds)) => return error,
        };
        if output.status.success() {
            println!("{scenario}: ok");
        } else {
            // Long, and only of use when something's wrong.
            print!("{}", String::from_utf8_lossy(&output.stdout));
            eprint!("{}", String::from_utf8_lossy(&output.stderr));
            failed.push(*scenario);
        }
    }
    if !failed.is_empty() {
        bail!("not as {EXPECTED} says: {}", failed.join(", "));
    }
    Ok(())
}

/// Inserts an event every so often, until it can't.
async fn insert(log: &Listeners, every: Duration) -> Result<()> {
    loop {
        tokio::time::sleep(every).await;
        sql::run(log, CALLER, None, "INSERT INTO suite.sent (n) VALUES (1)").await?;
    }
}
