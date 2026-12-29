//! Every `sql` block in the spec and the skill runs, in order, on one log per document. A
//! block that doesn't parse yet is in the drift test's pending list, and is skipped here.

use switchboard_conformance::{DATABASE_URL, fresh_log, serve};
use switchboard_dialect::parse;
use switchboard_server::sql;

/// The documents' MCP servers, all in one.
const OFFERED: &str = "
    CREATE EVENT pull_request.opened VERSION 1 (repo TEXT);
    CREATE EVENT incident.triggered VERSION 1 (priority TEXT);
    CREATE EVENT incident.resolved VERSION 1 (priority TEXT);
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
        for block in text.split("```sql\n").skip(1) {
            let block = block.split("```").next().unwrap_or_default();
            if parse(block).is_err() {
                continue;
            }
            let block = block
                .replace("https://mcp.github.com", &upstream)
                .replace("https://mcp.pagerduty.com", &upstream);
            let result = sql::run(&log, "docs", &block).await;
            // The spec also lists the layer's own events, which nobody else can define.
            let is_ours = block.contains("CREATE EVENT system.");
            match result {
                Ok(_) => assert!(!is_ours, "{doc} defined a system event:\n{block}"),
                Err(failure) => assert!(
                    is_ours && failure.to_string().contains("only the layer"),
                    "{doc}: {failure}\n{block}"
                ),
            }
        }
    }
}
