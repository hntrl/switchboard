//! The drift test: every ```sql block in the spec and the skill must parse.
//!
//! Blocks the dialect can't parse yet are listed in `drift.pending` as
//! `<file>#<n> | <first line>`. It's a ratchet: a block that fails without an entry, an
//! entry whose block now parses, and an entry that matches no block all fail.

use std::collections::BTreeMap;
use std::path::Path;

const DOCS: &[&str] = &["docs/spec.md", "skills/switchboard/SKILL.md"];

#[test]
fn spec_and_skill_parse() {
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
    for doc in DOCS {
        let text = std::fs::read_to_string(root.join(doc)).expect("read doc");
        for (n, block) in sql_blocks(&text).into_iter().enumerate() {
            let key = format!("{doc}#{}", n + 1);
            let first = block.lines().next().unwrap_or_default().trim().to_owned();
            let parsed = switchboard_dialect::parse(&block);
            match (pending.remove(&key), parsed) {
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

/// The contents of each fenced ```sql block, in order.
fn sql_blocks(markdown: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current: Option<String> = None;
    for line in markdown.lines() {
        match current.as_mut() {
            None if line.trim_start() == "```sql" => current = Some(String::new()),
            None => {}
            Some(_) if line.trim_start() == "```" => blocks.extend(current.take()),
            Some(block) => {
                block.push_str(line);
                block.push('\n');
            }
        }
    }
    blocks
}
