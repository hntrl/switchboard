//! Every `sql` block in the spec and the skill runs, in order, on one log per document. A
//! block that doesn't parse yet is in the drift test's pending list, and is skipped here.

use switchboard_conformance::{DATABASE_URL, fresh_log, serve};
use switchboard_dialect::parse;
use switchboard_server::sql;

/// The documents' MCP servers, all in one.
const OFFERED: &str = "
    CREATE EVENT pull_request.opened VERSION 1 (repo TEXT);
    CREATE EVENT check.failed VERSION 1 (repo TEXT, number INT);
    CREATE EVENT incident.triggered VERSION 1 (priority TEXT);
    CREATE EVENT incident.resolved VERSION 1 (priority TEXT);
";

/// What the spec's examples take as given.
const GIVEN: &str = "
    CREATE EVENT gong.transcript.created VERSION 1 (call_id INT, body TEXT);
    CREATE EVENT gong.transcript.updated VERSION 1 (call_id INT, body TEXT);
    CREATE EVENT slack.message.posted VERSION 1 (channel TEXT, thread_ts TEXT);
    CREATE EVENT agent.ci_fixer.fix_pushed VERSION 1 (
      repo TEXT, number INT, sha TEXT, summary TEXT
    );
    CREATE TARGET TYPE claude VERSION 1 SUBSCRIPTION OPTIONS (prompt TEXT);
    CREATE TARGET support_agent TYPE claude;
    CREATE TARGET langgraph_claude_reviewer TYPE claude;
";

#[tokio::test]
async fn documented_statements_run() {
    let url = std::env::var(DATABASE_URL).expect("SWITCHBOARD_DATABASE_URL: cargo xtask db");
    let upstream = fresh_log(&url, "swb_docs_upstream").await.expect("a log");
    sql::run(&upstream, "docs", OFFERED).await.expect("defined");
    let (upstream, _stop) = serve(upstream, 0).await;
    for (doc, text) in [
        ("docs/spec.md", include_str!("../../docs/spec.md")),
        (
            "SKILL.md",
            include_str!("../../skills/switchboard/SKILL.md"),
        ),
    ] {
        let log = fresh_log(&url, "swb_docs").await.expect("a fresh log");
        if doc == "docs/spec.md" {
            sql::run(&log, "docs", GIVEN).await.expect("defined");
        }
        let blocks = text.split("```sql\n").skip(1);
        let blocks = blocks.map(|block| block.split("```").next().unwrap_or_default());
        let blocks = blocks.filter(|block| parse(block).is_ok());
        // The spec describes subscriptions before the targets they deliver to.
        let (targets, others): (Vec<_>, Vec<_>) =
            blocks.partition(|block| block.starts_with("CREATE TARGET TYPE"));
        for block in targets.into_iter().chain(others) {
            let block = block
                .replace("https://mcp.github.com", &upstream)
                .replace("https://mcp.pagerduty.com", &upstream);
            let result = sql::run(&log, "docs", &block).await;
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
