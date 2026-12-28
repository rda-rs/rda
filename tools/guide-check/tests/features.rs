//! Checks what a reader needs besides the code: that a page names the
//! Cargo features its code uses, that the feature table is complete, and
//! that commands on the pages are safe to copy.

use std::collections::BTreeMap;
use std::path::Path;

fn root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn read(path: &str) -> String {
    std::fs::read_to_string(root().join(path))
        .unwrap_or_else(|error| panic!("cannot read {path}: {error}"))
        .replace("\r\n", "\n")
}

/// Every page by its path in the repository.
fn pages() -> BTreeMap<String, String> {
    let mut pages = BTreeMap::new();
    for folder in ["docs/guide", "docs/guide/errors"] {
        for entry in std::fs::read_dir(root().join(folder)).expect("the folder exists") {
            let name = entry.expect("the folder is readable").file_name();
            let name = name.to_str().expect("page names are UTF-8");
            if name.ends_with(".md") {
                let page = format!("{folder}/{name}");
                let text = read(&page);
                pages.insert(page, text);
            }
        }
    }
    pages
}

/// The lines of the Rust blocks of a page that the reader sees.
fn shown_code(text: &str) -> String {
    let mut code = String::new();
    let mut rust = None;
    for line in text.lines() {
        if let Some(language) = line.trim_start().strip_prefix("```") {
            rust = rust.is_none().then(|| language.starts_with("rust"));
        } else if rust == Some(true) && !line.starts_with("# ") {
            code.push_str(line);
            code.push('\n');
        }
    }
    code
}

/// The features of the `rda` crate, without `default`.
fn features() -> Vec<String> {
    let manifest: toml::Table = read("crates/rda/Cargo.toml")
        .parse()
        .expect("the manifest is valid");
    manifest["features"]
        .as_table()
        .expect("the crate has features")
        .keys()
        .filter(|name| *name != "default")
        .cloned()
        .collect()
}

#[test]
fn pages_name_the_features_their_code_needs() {
    // This crate has every feature, so the blocks compile here without.
    const NEEDED: &[(&str, &[&str])] = &[
        ("Store::local(", &["local-store"]),
        ("Store::redis(", &["redis", "redis-cluster"]),
        ("Store::postgres(", &["postgres"]),
        ("cron = \"", &["cron"]),
        (".persist_sessions(", &["persist"]),
        ("Locales::", &["i18n"]),
        ("HttpBot", &["http-mode", "worker-09"]),
        ("rda::broker", &["redis-broker"]),
        ("rda::flow", &["flows"]),
        ("rda::lavalink", &["lavalink"]),
        ("rda::oauth", &["oauth"]),
        ("rda::postgres", &["postgres"]),
        ("rda::record", &["record"]),
        ("rda::redis", &["redis", "redis-cluster"]),
        ("rda::voice", &["voice", "voice-receive"]),
        ("rda::webhook_events", &["webhook-events"]),
        ("rda::workers", &["worker-09"]),
    ];
    let mut missing = Vec::new();
    for (page, text) in pages() {
        let code = shown_code(&text);
        for (used, features) in NEEDED {
            let named = features.iter().any(|feature| {
                text.contains(&format!("`{feature}`"))
                    || text.contains(&format!("\"{feature}\""))
                    || text.lines().any(|line| {
                        line.split_once("cargo add rda --features ")
                            .is_some_and(|(_, list)| {
                                list.split([',', ' ', '`', ')'])
                                    .any(|name| name == *feature)
                            })
                    })
            });
            if code.contains(used) && !named {
                missing.push(format!("{page}: {used} needs {}", features[0]));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "say which feature the code needs:\n{}",
        missing.join("\n")
    );
}

#[test]
fn the_feature_table_is_complete() {
    let table = read("docs/guide/compatibility.md");
    let missing: Vec<String> = features()
        .into_iter()
        .filter(|name| {
            !table
                .lines()
                .any(|line| line.starts_with("| `") && line.contains(&format!("`{name}`")))
        })
        .collect();
    assert!(missing.is_empty(), "not in the feature table: {missing:?}");
}

#[test]
fn copied_servers_listen_on_this_machine_only() {
    for (page, text) in pages() {
        for line in text.lines().filter(|line| line.contains("docker run")) {
            let mut words = line.split_whitespace();
            while let Some(word) = words.next() {
                if word == "-p" || word == "--publish" {
                    let ports = words.next().unwrap_or_default();
                    assert!(
                        ports.matches(':').count() == 2,
                        "{page}: `{ports}` opens the port to the internet; write \
                         `127.0.0.1:{ports}`"
                    );
                }
            }
        }
    }
}

#[test]
fn examples_are_taken_from_the_release() {
    // On `main` they may use what is not released yet.
    let tag = concat!("v", env!("CARGO_PKG_VERSION"));
    let mut files = pages();
    files.insert("README.md".to_owned(), read("README.md"));
    for (file, text) in files {
        for line in text.lines().filter(|line| line.contains("git clone")) {
            assert!(
                line.contains(&format!("--branch {tag} ")),
                "{file}: `{line}` must name the release, {tag}"
            );
        }
        assert!(
            !text.contains("/rda-rs/rda/tree/main/examples"),
            "{file} links to the examples of `main`; link to those of {tag}"
        );
        for link in text.split("/rda-rs/rda/tree/").skip(1) {
            assert!(
                !link.starts_with('v') || link.starts_with(&format!("{tag}/")),
                "{file} links to the files of another release than {tag}"
            );
        }
    }
}
