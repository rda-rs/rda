//! Keeps the code in the guide's cookbook identical to the compiled
//! examples: every `<!-- file: PATH -->` marker in `docs/guide/cookbook.md`
//! must be followed by a code block holding exactly that file, and every
//! `cookbook_*` example must appear in the page.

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

#[test]
fn cookbook_snippets_match_the_examples() {
    let page = read(&root().join("docs/guide/cookbook.md"));
    let snippets = snippets(&page);
    for (path, code) in &snippets {
        let file = read(&root().join(path));
        assert!(
            *code == file,
            "the cookbook's copy of {path} differs from the file; paste the file into the page"
        );
    }
    let examples = std::fs::read_dir(root().join("examples/examples")).expect("examples folder");
    for entry in examples {
        let name = entry.expect("examples folder entry").file_name();
        let name = name.to_string_lossy();
        if name.starts_with("cookbook_") {
            let path = format!("examples/examples/{name}");
            assert!(
                snippets.iter().any(|(shown, _)| *shown == path),
                "{path} is not in the cookbook"
            );
        }
    }
}
