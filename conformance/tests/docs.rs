//! Every `sql` block in the spec and the skill runs, in order, on one log per document. A
//! block that doesn't parse yet is in the drift test's pending list, and is skipped here.

use switchboard_conformance::{DATABASE_URL, fresh_store};
use switchboard_dialect::parse;
use switchboard_server::sql;

#[tokio::test]
async fn documented_statements_run() {
    let url = std::env::var(DATABASE_URL).expect("SWITCHBOARD_DATABASE_URL: cargo xtask db");
    for (doc, text) in [
        ("docs/spec.md", include_str!("../../docs/spec.md")),
        (
            "SKILL.md",
            include_str!("../../skills/switchboard/SKILL.md"),
        ),
    ] {
        let store = fresh_store(&url, "swb_docs").await.expect("a fresh log");
        for block in text.split("```sql\n").skip(1) {
            let block = block.split("```").next().unwrap_or_default();
            if parse(block).is_err() {
                continue;
            }
            let result = sql::run(&store, "docs", block).await;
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
