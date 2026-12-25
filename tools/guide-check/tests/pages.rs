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

/// The visible lines of a page's `rust` code blocks (also those marked
/// `rust,ignore`), without the hidden `# ` lines, and those hidden lines.
fn rust_lines(text: &str) -> (Vec<&str>, Vec<&str>) {
    let (mut shown, mut hidden) = (Vec::new(), Vec::new());
    let mut language = None;
    for line in text.lines().map(str::trim) {
        if let Some(info) = line.strip_prefix("```") {
            language = language.is_none().then_some(info);
        } else if language.is_some_and(|info| info.starts_with("rust")) {
            match line.strip_prefix("# ") {
                Some(line) => hidden.push(line),
                None => shown.push(line),
            }
        }
    }
    (shown, hidden)
}

#[test]
fn pages_name_the_crates_their_code_needs() {
    // `cargo new` and `cargo add rda` bring none of these, and this crate
    // has them all, so a block that needs one compiles here but not in the
    // reader's project.
    const CRATES: [&str; 6] = ["anyhow", "rand", "serde", "serde_json", "tokio", "tracing"];
    let mut missing = Vec::new();
    for (page, text) in pages() {
        let (shown, _) = rust_lines(&text);
        let code: Vec<&str> = shown
            .iter()
            .map(|line| line.split("//").next().unwrap_or_default())
            .collect();
        for name in CRATES {
            let path = format!("{name}::");
            let used = code.iter().any(|line| {
                line.match_indices(&path).any(|(at, _)| {
                    let before = line[..at].chars().next_back();
                    !before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == ':')
                })
            });
            let named = text.lines().any(|line| {
                line.starts_with(&format!("{name} = "))
                    || line.split('`').any(|part| {
                        part.trim()
                            .strip_prefix("cargo add ")
                            .is_some_and(|rest| rest.split_whitespace().any(|word| word == name))
                    })
            });
            if used && !named {
                missing.push(format!("{page}: `{name}`"));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "these pages use a crate without saying `cargo add <crate>`:\n{}",
        missing.join("\n")
    );
}

#[test]
fn imports_the_reader_needs_are_shown() {
    let mut missing = Vec::new();
    for (page, text) in pages() {
        let (shown, hidden) = rust_lines(&text);
        for import in hidden {
            let wanted = import.starts_with("use std::") || import.starts_with("use rda::");
            if wanted && !shown.contains(&import) {
                missing.push(format!("{page}: {import}"));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "the site hides these imports, and the reader's code needs them; show them once on the \
         page:\n{}",
        missing.join("\n")
    );
}

#[test]
fn features_are_added_and_not_replaced() {
    // A whole `rda = { .. }` line takes the features away that earlier
    // pages added, such as `telemetry`.
    let mut found = Vec::new();
    for (page, text) in pages() {
        for line in text.lines().map(str::trim) {
            if line.starts_with("rda = {") && !line.contains("default-features = false") {
                found.push(format!("{page}: {line}"));
            }
        }
    }
    assert!(
        found.is_empty(),
        "write `cargo add rda --features <feature>` instead of:\n{}",
        found.join("\n")
    );
}

#[test]
fn every_page_is_linked_from_another() {
    let pages = pages();
    let linked: BTreeSet<String> = pages
        .iter()
        .flat_map(|(page, text)| {
            let folder = page.rsplit_once('/').map_or("", |(folder, _)| folder);
            prose(text)
                .flat_map(|line| line.split("](").skip(1))
                .filter_map(|link| link.split([')', '#']).next())
                .map(move |link| match link.strip_prefix("../") {
                    Some(link) => link.to_owned(),
                    None if folder.is_empty() => link.to_owned(),
                    None => format!("{folder}/{link}"),
                })
                .filter(move |target| target != page)
        })
        .collect();
    let alone: Vec<_> = pages
        .keys()
        // The site makes the list of the error pages itself.
        .filter(|page| *page != "README.md" && !page.starts_with("errors/"))
        .filter(|page| !linked.contains(*page))
        .collect();
    assert!(
        alone.is_empty(),
        "no other page links to these, so only the menu and the search find them: {alone:?}"
    );
}

#[test]
fn entry_points_do_not_link_to_moved_pages() {
    let root = folder().join("../..");
    let moved = guide().moved;
    let gone: Vec<String> = moved
        .iter()
        .filter(|(_, moved)| moved.to.is_some())
        .map(|(page, _)| format!("/guide/{}.html", page.trim_end_matches(".md")))
        .collect();
    for file in ["README.md", "site/landing/index.html"] {
        let text = std::fs::read_to_string(root.join(file)).expect("the file exists");
        for page in &gone {
            assert!(!text.contains(page), "{file} links to {page}, which moved");
        }
    }
}

#[test]
fn services_can_write_their_data() {
    // `DynamicUser=yes` alone runs the bot in `/`, where it cannot create
    // the `data` folder that other pages use for the store.
    for (page, text) in pages() {
        for unit in text.split("```ini").skip(1) {
            let unit = unit.split("```").next().unwrap_or_default();
            if unit.contains("DynamicUser=yes") {
                assert!(
                    unit.contains("StateDirectory=") && unit.contains("WorkingDirectory="),
                    "{page}: a unit with `DynamicUser=yes` needs `StateDirectory=` and \
                     `WorkingDirectory=`"
                );
            }
        }
    }
}

#[test]
fn the_log_of_the_first_start_is_what_rda_writes() {
    /// Whether a source file below `folder` contains `text`.
    fn written(folder: &Path, text: &str) -> bool {
        std::fs::read_dir(folder)
            .expect("the source folder exists")
            .map(|entry| entry.expect("the source folder is readable").path())
            .any(|path| {
                if path.is_dir() {
                    return written(&path, text);
                }
                std::fs::read_to_string(&path).is_ok_and(|source| source.contains(text))
            })
    }
    let page = read("first-bot.md");
    let crates = folder().join("../../crates");
    for message in [
        "none of them is privileged",
        "synced the commands",
        "the shard is connected",
    ] {
        assert!(page.contains(message), "first-bot.md shows \"{message}\"");
        assert!(
            written(&crates.join("rda/src"), message)
                || written(&crates.join("rda-gateway/src"), message),
            "first-bot.md shows a log line that RDA does not write: \"{message}\""
        );
    }
}
