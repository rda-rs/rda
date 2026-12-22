//! Checks the guide's pages against its menu, `docs/guide/guide.toml`:
//! every page is listed once, links and moved addresses lead somewhere, and
//! pages stay short enough to read.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Guide {
    /// Pages allowed to be longer than their part's `words`.
    over_budget: BTreeSet<String>,
    part: Vec<Part>,
    /// Old page to where it, or its sections, went.
    moved: BTreeMap<String, Moved>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Part {
    title: String,
    /// The most words a page of this part has; no limit when missing.
    words: Option<usize>,
    #[serde(default)]
    pages: Vec<String>,
    #[serde(default)]
    group: Vec<Group>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Group {
    title: String,
    pages: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Moved {
    to: Option<String>,
    #[serde(default)]
    anchors: BTreeMap<String, String>,
}

impl Part {
    fn all_pages(&self) -> impl Iterator<Item = &String> {
        self.pages
            .iter()
            .chain(self.group.iter().flat_map(|group| &group.pages))
    }
}

fn folder() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/guide"))
}

fn guide() -> Guide {
    toml::from_str(&read("guide.toml")).expect("guide.toml is valid")
}

fn read(page: &str) -> String {
    std::fs::read_to_string(folder().join(page))
        .unwrap_or_else(|error| panic!("cannot read docs/guide/{page}: {error}"))
        .replace("\r\n", "\n")
}

/// Every page by its path in `docs/guide`, without the template of the
/// error pages.
fn pages() -> BTreeMap<String, String> {
    let mut pages = BTreeMap::new();
    for sub in ["", "errors/"] {
        for entry in std::fs::read_dir(folder().join(sub)).expect("the folder exists") {
            let name = entry.expect("the folder is readable").file_name();
            let name = name.to_str().expect("page names are UTF-8");
            if name.ends_with(".md") && !name.starts_with('_') {
                let page = format!("{sub}{name}");
                let text = read(&page);
                pages.insert(page, text);
            }
        }
    }
    pages
}

/// The lines of a page outside code blocks.
fn prose(text: &str) -> impl Iterator<Item = &str> {
    let mut code = false;
    text.lines().filter(move |line| {
        let fence = line.trim_start().starts_with("```");
        code ^= fence;
        !code && !fence
    })
}

/// The section IDs of a page, as mdBook makes them from the headings.
fn sections(text: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for line in prose(text) {
        let heading = line.trim_start_matches('#');
        if heading.len() == line.len() || !heading.starts_with(' ') {
            continue;
        }
        let id: String = heading
            .trim()
            .to_lowercase()
            .chars()
            .filter_map(|c| match c {
                ' ' => Some('-'),
                '-' | '_' => Some(c),
                _ => c.is_alphanumeric().then_some(c),
            })
            .collect();
        // A repeated heading gets a number.
        let mut unique = id.clone();
        let mut number = 0;
        while !found.insert(unique.clone()) {
            number += 1;
            unique = format!("{id}-{number}");
        }
    }
    found
}

/// Why `target` (`page.md` or `page.md#section`) leads nowhere, if so.
fn problem(pages: &BTreeMap<String, String>, target: &str) -> Option<&'static str> {
    let (page, section) = target.split_once('#').unwrap_or((target, ""));
    let Some(text) = pages.get(page) else {
        return Some("no such page");
    };
    (!section.is_empty() && !sections(text).contains(section)).then_some("no such section")
}

#[test]
fn the_menu_lists_every_page_once() {
    let guide = guide();
    let mut listed = BTreeSet::new();
    for part in &guide.part {
        for page in part.all_pages() {
            assert!(
                listed.insert(page.clone()),
                "{page} is in the menu twice ({})",
                part.title
            );
        }
        for group in &part.group {
            assert!(!group.pages.is_empty(), "{} has no pages", group.title);
        }
    }
    // The introduction is always first, and the error index lists the
    // error pages.
    let found: BTreeSet<String> = pages()
        .into_keys()
        .filter(|page| page == "errors/README.md" || (page != "README.md" && !page.contains('/')))
        .collect();
    assert_eq!(
        listed, found,
        "guide.toml and the pages in docs/guide differ"
    );
}

#[test]
fn links_between_pages_lead_somewhere() {
    let pages = pages();
    let mut broken = Vec::new();
    for (page, text) in &pages {
        let in_errors = page.starts_with("errors/");
        for line in prose(text) {
            for link in line.split("](").skip(1) {
                let link = link.split(')').next().unwrap_or_default();
                // `<url>` shows how a link is written.
                if link.contains("://") || link.starts_with('<') {
                    continue;
                }
                let target = if link.starts_with('#') {
                    format!("{page}{link}")
                } else if let Some(up) = link.strip_prefix("../") {
                    if !in_errors || up.starts_with("../") {
                        // A file elsewhere in the repository.
                        let file = link.split('#').next().unwrap_or_default();
                        let from = folder().join(if in_errors { "errors" } else { "" });
                        if !from.join(file).exists() {
                            broken.push(format!("{page}: {link} (no such file)"));
                        }
                        continue;
                    }
                    up.to_owned()
                } else if in_errors {
                    format!("errors/{link}")
                } else {
                    link.to_owned()
                };
                if let Some(problem) = problem(&pages, &target) {
                    broken.push(format!("{page}: {link} ({problem})"));
                }
            }
        }
    }
    assert!(broken.is_empty(), "broken links:\n{}", broken.join("\n"));
}

#[test]
fn moved_addresses_lead_somewhere() {
    let pages = pages();
    let mut broken = Vec::new();
    for (old, moved) in guide().moved {
        assert_eq!(
            moved.to.is_none(),
            pages.contains_key(&old),
            "{old}: `to` is for pages that no longer exist, and required for them"
        );
        for (section, target) in &moved.anchors {
            if let Some(problem) = problem(&pages, target) {
                broken.push(format!("{old}#{section} -> {target} ({problem})"));
            }
            if pages
                .get(&old)
                .is_some_and(|text| sections(text).contains(section))
            {
                broken.push(format!("{old}#{section} still exists"));
            }
        }
        if let Some(problem) = moved.to.as_deref().and_then(|to| problem(&pages, to)) {
            broken.push(format!("{old}: {problem}"));
        }
    }
    assert!(broken.is_empty(), "guide.toml:\n{}", broken.join("\n"));
}

#[test]
fn pages_stay_within_their_budget() {
    let guide = guide();
    let pages = pages();
    let mut over = BTreeSet::new();
    for part in &guide.part {
        let Some(limit) = part.words else { continue };
        for page in part.all_pages() {
            let words = pages[page].split_whitespace().count();
            if words > limit {
                over.insert(page.clone());
                assert!(
                    guide.over_budget.contains(page),
                    "{page} has {words} words; pages of \"{}\" have at most {limit}. Split it, \
                     or move details to the API documentation",
                    part.title
                );
            }
        }
    }
    assert_eq!(
        guide.over_budget, over,
        "these pages are short enough now: remove them from `over_budget`"
    );
}

#[test]
fn the_tutorial_leads_from_page_to_page() {
    let guide = guide();
    let tutorial = &guide.part[0].pages;
    for pair in tutorial.windows(2) {
        let next: Vec<_> = read(&pair[0])
            .lines()
            .filter(|line| line.starts_with("**Next:**"))
            .map(str::to_owned)
            .collect();
        assert!(
            next.len() == 1 && next[0].ends_with(&format!("]({})", pair[1])),
            "{} must end with one `**Next:**` link to {}",
            pair[0],
            pair[1]
        );
    }
}
