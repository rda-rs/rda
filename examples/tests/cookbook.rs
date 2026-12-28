//! Keeps the code in the guide identical to the compiled examples: every
//! `<!-- file: PATH -->` marker in the recipes and the tutorial must be
//! followed by a code block holding exactly that file, without the `//!`
//! lines at its top (they say how to run the example in this repository),
//! and every `cookbook_*` example must appear on a recipe page.

use std::path::Path;

/// The workspace root, one folder above this package.
fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the examples package is inside the workspace")
}

/// Reads a text file with `\n` line endings, whatever the checkout uses.
fn read(path: &Path) -> String {
    std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
        .replace("\r\n", "\n")
}

/// The (path, code) pairs of the page: each marker and the code block
/// after it.
fn snippets(page: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut lines = page.lines();
    while let Some(line) = lines.next() {
        let Some(path) = line
            .strip_prefix("<!-- file: ")
            .and_then(|rest| rest.strip_suffix(" -->"))
        else {
            continue;
        };
        let fence = lines.next().unwrap_or_default();
        assert!(
            fence.starts_with("```"),
            "the marker for {path} is not followed by a code block"
        );
        let mut code = String::new();
        for line in lines.by_ref() {
            if line == "```" {
                break;
            }
            code.push_str(line);
            code.push('\n');
        }
        found.push((path.to_owned(), code));
    }
    found
}

/// An example without its header: the `//!` lines at the top, which are
/// about running it in this repository, and the empty line after them.
fn without_header(file: &str) -> &str {
    let mut rest = file;
    while let Some((line, after)) = rest.split_once('\n') {
        if !line.starts_with("//!") {
            break;
        }
        rest = after;
    }
    if rest.len() < file.len() {
        rest.trim_start_matches('\n')
    } else {
        file
    }
}

/// The snippets of a guide page, each compared with its file.
fn checked_snippets(name: &str) -> Vec<(String, String)> {
    let snippets = snippets(&read(&root().join("docs/guide").join(name)));
    for (path, code) in &snippets {
        let file = read(&root().join(path));
        assert!(
            *code == without_header(&file),
            "the copy of {path} in {name} differs from the file; paste the file into the page, \
             without the `//!` lines at its top"
        );
    }
    snippets
}

#[test]
fn the_tutorial_shows_the_finished_bot() {
    let snippets = checked_snippets("buttons-and-forms.md");
    assert_eq!(snippets.len(), 1);
    assert_eq!(snippets[0].0, "examples/examples/suggestion_box.rs");
}

#[test]
fn the_test_on_the_testing_page_runs() {
    let snippets = checked_snippets("testing.md");
    assert_eq!(snippets[0].0, "examples/tests/suggestion_box/tutorial.rs");
}

#[test]
fn cookbook_snippets_match_the_examples() {
    let mut snippets = Vec::new();
    for page in std::fs::read_dir(root().join("docs/guide")).expect("guide folder") {
        let name = page.expect("guide folder entry").file_name();
        let name = name.to_string_lossy();
        if name.starts_with("recipe-") || name == "database.md" {
            snippets.extend(checked_snippets(&name));
        }
    }
    let examples = std::fs::read_dir(root().join("examples/examples")).expect("examples folder");
    for entry in examples {
        let name = entry.expect("examples folder entry").file_name();
        let name = name.to_string_lossy();
        if name.starts_with("cookbook_") {
            let path = format!("examples/examples/{name}");
            assert!(
                snippets.iter().any(|(shown, _)| *shown == path),
                "{path} is on no recipe page"
            );
        }
    }
}
