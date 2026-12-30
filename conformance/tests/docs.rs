//! Every `sql` block in the spec, the skill and the pages of the docs site runs, in order, on one
//! log per document. A block that doesn't parse is the drift test's to judge, and is skipped here.

use std::path::Path;
use std::time::Duration;

use switchboard_conformance::{fresh_log, serve};
use switchboard_dialect::parse;
use switchboard_mcp_events::Listeners;
use switchboard_server::sql;

#[path = "../../crates/dialect/tests/support/docs.rs"]
mod docs;

/// The documents' MCP servers, all in one.
const OFFERED: &str = "
    CREATE EVENT pull_request.opened VERSION 1 (repo TEXT, number INT, sender TEXT);
    CREATE EVENT pull_request.synchronize VERSION 1 (repo TEXT, number INT, sender TEXT);
    CREATE EVENT pull_request_review.submitted VERSION 1 (repo TEXT, number INT, sender TEXT);
    CREATE EVENT check.failed VERSION 1 (repo TEXT, number INT);
    CREATE EVENT incident.triggered VERSION 1 (priority TEXT);
    CREATE EVENT incident.resolved VERSION 1 (priority TEXT);
    CREATE EVENT subscription.changed VERSION 1 (customer TEXT, monthly INT);
    CREATE EVENT contract.changed VERSION 1 (customer TEXT, yearly INT);
";

/// What the spec's examples take as given.
const GIVEN: &str = "
    CREATE EVENT gong.transcript.created VERSION 1 (call_id INT, body TEXT);
    CREATE EVENT gong.transcript.updated VERSION 1 (call_id INT, body TEXT);
    CREATE EVENT slack.message.posted VERSION 1 (channel TEXT, thread_ts TEXT, text TEXT);
    CREATE EVENT github.pr.opened VERSION 1 (repo TEXT, number INT, reviewer TEXT);
    CREATE EVENT github.review.requested VERSION 1 (repo TEXT, number INT, reviewer TEXT);
    CREATE EVENT github.pr.merged VERSION 1 (repo TEXT, number INT, reviewer TEXT);
    CREATE EVENT github.pr.closed VERSION 1 (repo TEXT, number INT, reviewer TEXT);
    CREATE EVENT agent.ci_fixer.fix_pushed VERSION 1 (
      repo TEXT, number INT, sha TEXT, summary TEXT
    );
    CREATE TARGET support_agent TYPE claude OPTIONS (repo_path = '/workspace/support');
    CREATE TARGET langgraph_claude_reviewer TYPE claude
      OPTIONS (repo_path = '/workspace/langgraph');
";

/// The token of a run: the spec's `call_notes` on a new call, or a page's `fix_checks` on an event
/// that it inserted itself.
async fn lease(log: &Listeners, doc: &str) -> String {
    let subscription = if doc == "docs/spec.md" {
        let call = "INSERT INTO gong.transcript.created (call_id) VALUES (43)";
        sql::run(log, "docs", None, call).await.expect("inserted");
        "call_notes"
    } else {
        "fix_checks"
    };
    let lease = Duration::from_secs(60);
    let taken = log.store().take("docs", subscription, 1, lease).await;
    taken.expect("takes").remove(0).token
}

#[tokio::test]
async fn documented_statements_run() {
    let upstream = fresh_log("swb_docs_upstream").await.expect("a log");
    sql::run(&upstream, "docs", None, OFFERED)
        .await
        .expect("defined");
    let (upstream, _stop) = serve(upstream, 0, Vec::new()).await;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let pages = docs::pages(&root);
    let documents = ["docs/spec.md", "skills/switchboard/SKILL.md"].map(str::to_owned);
    // The target types that the workers create when they connect, which pages take as given.
    let mut types = String::new();
    for doc in documents.iter().chain(&pages) {
        let text = std::fs::read_to_string(root.join(doc)).expect("read doc");
        let log = fresh_log("swb_docs").await.expect("a fresh log");
        let blocks = docs::sql_blocks(&text).filter(|block| !block.fails);
        let blocks = blocks.map(|block| block.sql);
        let blocks = blocks.filter(|block| parse(block).is_ok());
        // The spec describes subscriptions before the targets they deliver to.
        let (mut first, others): (Vec<_>, Vec<_>) =
            blocks.partition(|block| block.starts_with("CREATE TARGET TYPE"));
        if doc == "docs/spec.md" {
            types = first.concat();
            first.push(GIVEN.to_owned());
        } else if pages.contains(doc) {
            first.push(types.clone());
        }
        for block in first.into_iter().chain(others) {
            let block = block
                .replace("https://mcp.github.com", &upstream)
                .replace("https://mcp.pagerduty.com", &upstream)
                .replace("https://github.example.com/mcp", &upstream)
                .replace("https://salesforce.example.com/mcp", &upstream)
                .replace("https://stripe.example.com/mcp", &upstream)
                // Positions that this log gets to.
                .replace("1849302", "4")
                .replace("1850000", "5");
            let token = if block.contains("DELIVER TO CURRENT") {
                Some(lease(&log, doc).await)
            } else {
                None
            };
            let result = sql::run(&log, "docs", token.as_deref(), &block).await;
            // As the service does all the time.
            while log.store().project().await.expect("moves on") {}
            // The spec also lists the layer's own events, which nobody else can define.
            let refusal = if block.contains("CREATE EVENT system.") {
                Some("only the layer")
            } else if block.starts_with("RESUME KEY") {
                // Nothing is delivered here. The `worker` test parks a key.
                Some("has no key")
            } else {
                None
            };
            match (result, refusal) {
                (Ok(_), None) => {}
                (Ok(_), Some(_)) => panic!("{doc} ran, and shouldn't:\n{block}"),
                (Err(failure), refusal) => assert!(
                    refusal.is_some_and(|refusal| failure.to_string().contains(refusal)),
                    "{doc}: {failure}\n{block}"
                ),
            }
        }
    }
}
