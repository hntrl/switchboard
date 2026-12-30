//! The drift test: every ```sql block in the spec, the skill and the pages of the docs site
//! must parse, and every ```sql error block must not.
//!
//! The page about `system.error` must list the codes that `SqlState` does.

use std::path::Path;

#[path = "support/docs.rs"]
mod docs;

#[test]
fn documented_statements_parse() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut problems = Vec::new();
    let others = ["docs/spec.md", "skills/switchboard/SKILL.md"].map(str::to_owned);
    for doc in others.into_iter().chain(docs::pages(&root)) {
        let text = std::fs::read_to_string(root.join(&doc)).expect("read doc");
        for (n, block) in docs::sql_blocks(&text).enumerate() {
            let key = format!("{doc}#{}", n + 1);
            match switchboard_dialect::parse(&block.sql) {
                Ok(_) if block.fails => {
                    problems.push(format!("{key} is marked `error`, but it parses"));
                }
                Err(diagnostic) if !block.fails => {
                    problems.push(format!("{key} doesn't parse: {diagnostic}"));
                }
                _ => {}
            }
        }
    }
    assert!(problems.is_empty(), "\n{}\n", problems.join("\n"));
}

#[test]
fn error_codes_are_documented() {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/reference/system-objects.md");
    let page = std::fs::read_to_string(page).expect("read doc");
    let (_, table) = page.split_once("\n#### Error codes\n").expect("a section");
    let table = table.split("\n#").next().expect("a table");
    let rows = table.lines().filter_map(|line| line.strip_prefix("| `"));
    let rows: Vec<_> = rows
        .map(|row| row.split("` | `").collect::<Vec<_>>())
        .map(|cells| (cells[0], cells[1].split('`').next().expect("a condition")))
        .collect();
    let codes = switchboard_dialect::SqlState::DOCUMENTED.iter();
    let codes: Vec<_> = codes.map(|(code, name)| (code.as_str(), *name)).collect();
    assert_eq!(rows, codes);
}
