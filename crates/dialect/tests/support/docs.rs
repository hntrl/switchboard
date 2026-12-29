//! The documents with SQL in them. The conformance `docs` test reads this file too.

use std::path::Path;

/// The folders of docs/ that the site publishes, besides the spec.
const PAGES: &[&str] = &["docs/guide", "docs/reference", "docs/workers", "docs/cli"];

/// The site's pages, relative to `root` and in order.
pub fn pages(root: &Path) -> Vec<String> {
    let mut pages = Vec::new();
    for folder in PAGES {
        collect(root, folder, &mut pages);
    }
    assert!(!pages.is_empty(), "no pages under {}", root.display());
    pages.sort();
    pages
}

fn collect(root: &Path, folder: &str, pages: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(root.join(folder)) else {
        return;
    };
    for entry in entries {
        let entry = entry.expect("an entry");
        let path = format!("{folder}/{}", entry.file_name().display());
        if entry.path().is_dir() {
            collect(root, &path, pages);
        } else if path.ends_with(".md") {
            pages.push(path);
        }
    }
}

pub struct Block {
    pub sql: String,
    /// It's an example of what doesn't parse: the fence says `sql error`.
    pub fails: bool,
}

/// Each fenced `sql` block, in order. The rest of the fence's line, such as a title, is ignored.
pub fn sql_blocks(markdown: &str) -> impl Iterator<Item = Block> {
    let mut lines = markdown.lines();
    std::iter::from_fn(move || {
        let info = lines.find_map(|line| {
            let info = line.trim_start().strip_prefix("```sql")?;
            (info.is_empty() || info.starts_with(' ')).then_some(info)
        })?;
        let body = lines.by_ref().take_while(|line| line.trim() != "```");
        Some(Block {
            sql: body.flat_map(|line| [line, "\n"]).collect(),
            fails: info.split(' ').any(|word| word == "error"),
        })
    })
}
