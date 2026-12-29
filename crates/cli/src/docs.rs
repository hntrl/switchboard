//! `swb docs`: the docs site's pages, bundled by build.rs.

use std::cmp::Reverse;
use std::fmt::Write;

/// Each page's id and file.
const PAGES: &[(&str, &str)] = include!(concat!(env!("OUT_DIR"), "/pages.rs"));

/// How many sections a search prints.
const HITS: usize = 10;

struct Page {
    id: &'static str,
    title: &'static str,
    description: &'static str,
    body: &'static str,
}

struct Section<'a> {
    /// 1 for the page's title and what's above its first heading.
    level: usize,
    heading: &'a str,
    text: String,
}

fn pages() -> impl Iterator<Item = Page> {
    PAGES.iter().map(|&(id, file)| {
        let Some((front, body)) = file
            .strip_prefix("---\n")
            .and_then(|file| file.split_once("\n---\n"))
        else {
            // The spec, which starts with its title.
            let (title, body) = file.split_once('\n').unwrap_or((file, ""));
            return Page {
                id,
                title: title.trim_start_matches("# "),
                description: "The whole language, and what each part of it means.",
                body: body.trim(),
            };
        };
        let field = |name: &str| {
            let line = front.lines().find_map(|line| line.strip_prefix(name));
            line.unwrap_or_default().trim_matches([' ', '"'])
        };
        Page {
            id,
            title: field("title:"),
            description: field("description:"),
            body: body.trim(),
        }
    })
}

/// The page's sections, in order. Together they're the whole page.
fn sections<'a>(page: &'a Page) -> Vec<Section<'a>> {
    let mut sections = vec![Section {
        level: 1,
        heading: page.title,
        text: format!("# {}\n\n{}\n\n", page.title, page.description),
    }];
    let mut fenced = false;
    for line in page.body.lines() {
        fenced ^= line.trim_start().starts_with("```");
        let level = line.bytes().take_while(|&byte| byte == b'#').count();
        if let Some(heading) = line[level..].strip_prefix(' ')
            && level > 0
            && !fenced
        {
            sections.push(Section {
                level,
                heading,
                text: String::new(),
            });
        }
        let text = &mut sections.last_mut().expect("the title's").text;
        text.push_str(line);
        text.push('\n');
    }
    sections
}

/// The heading's `#anchor`, as on the site and on GitHub.
fn anchor(heading: &str) -> String {
    let kept = heading.chars().filter_map(|char| match char {
        ' ' => Some('-'),
        '-' | '_' => Some(char),
        _ => char.is_alphanumeric().then_some(char),
    });
    kept.collect::<String>().to_lowercase()
}

/// A line for each page.
pub fn list() -> String {
    let width = pages().map(|page| page.id.len()).max().unwrap_or(0);
    let mut out = String::new();
    for Page {
        id, description, ..
    } in pages()
    {
        writeln!(out, "{id:width$}  {description}").expect("written");
    }
    out
}

/// The page, or the section of it that `wanted` names after a `#`, with what's nested in it.
pub fn read(wanted: &str) -> Result<String, String> {
    let (name, section) = match wanted.split_once('#') {
        Some((name, section)) => (name, Some(section)),
        None => (wanted, None),
    };
    // Its path in the repo works too.
    let id = name.strip_prefix("docs/").unwrap_or(name);
    let id = id.strip_suffix(".md").unwrap_or(id);
    let id = if id == "spec" { "reference/spec" } else { id };
    let Some(page) = pages().find(|page| page.id == id) else {
        let last = id.rsplit('/').next().unwrap_or(id);
        let close = pages().filter(|page| !last.is_empty() && page.id.contains(last));
        let close: Vec<_> = close.map(|page| page.id).collect();
        return Err(if close.is_empty() {
            format!("there's no page `{name}`. `swb docs` lists them")
        } else {
            format!(
                "there's no page `{name}`. Did you mean {}?",
                close.join(" or ")
            )
        });
    };
    let sections = sections(&page);
    let Some(wanted) = section else {
        return Ok(sections.into_iter().map(|section| section.text).collect());
    };
    let Some(at) = sections
        .iter()
        .position(|section| anchor(section.heading) == wanted)
    else {
        let anchors = sections[1..].iter().map(|section| anchor(section.heading));
        let anchors: Vec<_> = anchors.collect();
        return Err(format!(
            "{id} has no section `{wanted}`. It has {}",
            anchors.join(", ")
        ));
    };
    let level = sections[at].level;
    let nested = sections[at + 1..]
        .iter()
        .take_while(|section| section.level > level);
    let text = std::iter::once(&sections[at]).chain(nested);
    let text: String = text.map(|section| section.text.as_str()).collect();
    Ok(format!("{}\n", text.trim_end()))
}

/// The sections that have every word of `query`, those with more of them in the heading first.
pub fn search(query: &str) -> Result<String, String> {
    let words = query.to_lowercase();
    let words: Vec<_> = words.split_whitespace().collect();
    let count = |text: &str| -> usize { words.iter().map(|word| occurrences(text, word)).sum() };
    let mut hits = Vec::new();
    for page in pages() {
        for (at, section) in sections(&page).iter().enumerate() {
            let text = section.text.to_lowercase();
            if !words.iter().all(|word| occurrences(&text, word) > 0) {
                continue;
            }
            let place = match at {
                0 => page.id.to_owned(),
                _ => format!("{}#{}", page.id, anchor(section.heading)),
            };
            // The line with the most of the words, below the heading.
            let lines = section.text.lines().skip(1);
            let line = lines
                .filter(|line| !line.starts_with("```") && count(&line.to_lowercase()) > 0)
                .max_by_key(|line| {
                    let line = line.to_lowercase();
                    let has = |word: &&&str| occurrences(&line, word) > 0;
                    words.iter().filter(has).count()
                });
            let line: String = line.unwrap_or_default().trim().chars().take(160).collect();
            let rank = (count(&section.heading.to_lowercase()), count(&text));
            hits.push((Reverse(rank), format!("{place}\n    {line}\n")));
        }
    }
    if hits.is_empty() {
        return Err(format!("nothing in the docs has all of `{query}`"));
    }
    hits.sort_by_key(|&(rank, _)| rank);
    let more = hits.len().saturating_sub(HITS);
    let mut out: String = hits.into_iter().take(HITS).map(|(_, hit)| hit).collect();
    if more > 0 {
        writeln!(out, "{more} more. Add a word to narrow it down.").expect("written");
    }
    Ok(out)
}

/// How often a word of `text` starts with `word`: `lease` is in `leases`, but not in `release`.
fn occurrences(text: &str, word: &str) -> usize {
    let starts = |at: usize| !text[..at].ends_with(char::is_alphanumeric);
    text.match_indices(word)
        .filter(|&(at, _)| starts(at))
        .count()
}
