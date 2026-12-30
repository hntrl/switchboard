//! The drift test: every ```sql block in the spec, the skill and the pages of the docs site
//! must parse, and every ```sql error block must not.
//!
//! Blocks of the spec and the skill that the dialect can't parse yet are listed in
//! `drift.pending` as `<file>#<n> | <first line>`. It's a ratchet: a block that fails without
//! an entry, an entry whose block now parses, and an entry that matches no block all fail.
//! Pages have no entries: they only describe what works.
//!
//! The page about `system.error` must list the codes that `SqlState` does.

use std::collections::BTreeMap;
use std::path::Path;

#[path = "support/docs.rs"]
mod docs;

const RATCHETED: &[&str] = &["docs/spec.md", "skills/switchboard/SKILL.md"];

#[test]
fn documented_statements_parse() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let pending_file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/drift.pending");
    let mut pending: BTreeMap<String, String> = std::fs::read_to_string(&pending_file)
        .expect("read drift.pending")
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (key, first) = line.split_once(" | ").expect("`<file>#<n> | <first line>`");
            (key.to_owned(), first.to_owned())
        })
        .collect();

    let mut problems = Vec::new();
    let pages = docs::pages(&root);
    let ratcheted = RATCHETED.iter().map(|&doc| doc.to_owned());
    for doc in ratcheted.chain(pages.iter().cloned()) {
        let text = std::fs::read_to_string(root.join(&doc)).expect("read doc");
        for (n, docs::Block { sql: block, fails }) in docs::sql_blocks(&text).enumerate() {
            let key = format!("{doc}#{}", n + 1);
            let first = block.lines().next().unwrap_or_default().trim().to_owned();
            let parsed = switchboard_dialect::parse(&block);
            if fails {
                if parsed.is_ok() {
                    problems.push(format!("{key} is marked `error`, but it parses"));
                }
                continue;
            }
            match (pending.remove(&key), parsed) {
                (Some(_), _) if pages.contains(&doc) => {
                    problems.push(format!("{key}: a page can't be in drift.pending"))
                }
                (None, Ok(_)) => {}
                (None, Err(diagnostic)) => problems.push(format!(
                    "{key} doesn't parse: {diagnostic}\n  fix the block or the dialect \
                     (or, only while its statement hasn't landed, add `{key} | {first}`)"
                )),
                (Some(listed), _) if listed != first => problems.push(format!(
                    "{key} moved: drift.pending says `{listed}`, the block starts `{first}`"
                )),
                (Some(_), Ok(_)) => {
                    problems.push(format!("{key} parses now: delete it from drift.pending"))
                }
                (Some(_), Err(_)) => {}
            }
        }
    }
    problems.extend(
        pending
            .keys()
            .map(|key| format!("{key} matches no block: delete it from drift.pending")),
    );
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
