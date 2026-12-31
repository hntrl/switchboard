//! `swb docs`, and the list of its pages in the skill.

use std::path::Path;
use std::process::Command;

fn swb(args: &[&str]) -> Result<String, String> {
    let output = Command::new(env!("CARGO_BIN_EXE_swb"))
        .args(args)
        .output()
        .expect("runs");
    let text = |bytes| String::from_utf8(bytes).expect("UTF-8");
    if output.status.success() {
        Ok(text(output.stdout))
    } else {
        Err(text(output.stderr))
    }
}

/// The pages' ids, in the sidebar's order.
fn pages() -> Vec<String> {
    let list = swb(&["docs"]).expect("lists");
    let ids = list.lines().map(|line| {
        let (id, description) = line.split_once("  ").expect("an id and a description");
        assert!(!description.trim().is_empty(), "{id} has no description");
        id.to_owned()
    });
    ids.collect()
}

#[test]
fn reads_every_page_and_its_sections() {
    for id in pages() {
        let page = swb(&["docs", "read", &id]).expect("reads");
        assert!(page.starts_with("# "), "{id} starts with its title");
        assert!(!page.contains("\ndescription: "), "{id} has frontmatter");
    }
    let page = swb(&["docs", "read", "guide/events"]).expect("reads");
    let section = swb(&["docs", "read", "guide/events#change-a-type"]).expect("reads");
    assert!(section.starts_with("## Change a type\n"));
    assert!(page.contains(section.trim_end()));
    assert!(!section.contains("\n## "), "only that section");
}

#[test]
fn a_section_comes_with_what_is_nested_in_it() {
    let section = swb(&["docs", "read", "docs/spec.md#subscriptions"]).expect("reads");
    assert!(section.contains("\n### "));
    assert!(!section.contains("\n## "));
}

#[test]
fn says_what_is_there_instead() {
    let missing = swb(&["docs", "read", "guide/event"]).expect_err("no such page");
    assert!(missing.contains("guide/events"), "{missing}");
    let missing = swb(&["docs", "read", "guide/events#nope"]).expect_err("no such section");
    assert!(missing.contains("define-a-type"), "{missing}");
    swb(&["docs", "search", "zzzq"]).expect_err("nothing found");
}

#[test]
fn a_search_result_can_be_read() {
    let hits = swb(&["docs", "search", "Lease", "token"]).expect("finds");
    let places = hits.lines().step_by(2).filter(|line| line.contains('/'));
    let places: Vec<_> = places.filter(|line| !line.contains(' ')).collect();
    assert!(
        places[0].starts_with("reference/spec#lease-tokens"),
        "{hits}"
    );
    for place in places {
        let text = swb(&["docs", "read", place]).expect("reads");
        let text = text.to_lowercase();
        assert!(text.contains("lease") && text.contains("token"), "{place}");
    }
}

/// The skill's last section, written from the list of pages. The worker agent has a copy, since
/// `mda deploy` leaves out links and what's outside its folder.
#[test]
fn the_skill_lists_every_page() {
    const HEADING: &str = "## Read more\n";
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/switchboard/SKILL.md");
    let copy = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/worker-agent/skills/switchboard/SKILL.md");
    let skill = std::fs::read_to_string(&path).expect("read SKILL.md");
    let (before, _) = skill.split_once(HEADING).expect("a `Read more` section");

    let mut folders: Vec<(String, Vec<String>)> = Vec::new();
    for id in pages() {
        let (folder, page) = id.split_once('/').expect("a folder");
        match folders.last_mut() {
            Some((last, pages)) if last == folder => pages.push(page.to_owned()),
            _ => folders.push((folder.to_owned(), vec![page.to_owned()])),
        }
    }
    let mut wanted = format!(
        "{before}{HEADING}\nIf you have the `swb` command, `swb docs read guide/events` prints a \
         page, and\n`swb docs search <words>` finds a section. `reference/spec` is the whole \
         language. In a checkout of\nSwitchboard, the pages are in docs/.\n\n"
    );
    for (folder, pages) in folders {
        wanted += &format!("- `{folder}/`: {}\n", pages.join(", "));
    }
    if std::env::var_os("UPDATE_SKILL").is_some() {
        std::fs::write(&path, &wanted).expect("write SKILL.md");
        std::fs::write(&copy, &wanted).expect("write the worker agent's copy");
    } else {
        assert!(
            skill == wanted,
            "SKILL.md doesn't list the pages: UPDATE_SKILL=1 cargo test -p switchboard-cli"
        );
        assert!(
            std::fs::read_to_string(&copy).expect("read the worker agent's copy") == wanted,
            "the worker agent's SKILL.md is old: UPDATE_SKILL=1 cargo test -p switchboard-cli"
        );
    }
}
