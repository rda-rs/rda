//! `cargo xtask publish-check`: verifies that the workspace is ready for
//! `cargo publish`, without touching the network.
//!
//! All published crates are released together, with one version, in dependency
//! order. A release fails halfway (some crates uploaded, some not) when a single
//! manifest is wrong, and crates.io never lets a version be uploaded twice. These
//! rules catch the usual mistakes before a release is attempted:
//!
//! 1. **Metadata.** Every publishable crate has a description, the project license
//!    ([`LICENSE`]), the project repository ([`REPOSITORY`]), a readme, a
//!    `documentation` link to its docs.rs page, a `rust-version`, one to five valid
//!    keywords, one to five known crates.io categories and a
//!    `[package.metadata.docs.rs]` table.
//! 2. **Published closure.** A publishable crate depends only on publishable
//!    workspace crates, optional dependencies included (normal and build
//!    dependencies; dev-dependencies are covered by rule 4).
//! 3. **Lockstep pins.** Normal and build dependencies between workspace crates are
//!    path dependencies pinned as `=x.y.z` to the shared version.
//! 4. **Path-only dev-dependencies.** A publishable crate's dev-dependencies on
//!    workspace crates carry no version, so publishing strips them and no crate
//!    has to be on crates.io before the crates whose tests use it.
//! 5. **One version.** All publishable crates share one version.
//! 6. **Internal tools stay internal.** No package listed in
//!    [`layers::INTERNAL`] is publishable.
//! 7. **License files.** `cargo publish` packages only a crate's own directory,
//!    so every publishable crate carries copies of the root [`LICENSE_FILES`],
//!    identical to the root ones. A crate with generated code (a
//!    `src/generated` directory, derived from Discord's MIT-licensed OpenAPI
//!    specification) also carries an identical copy of [`NOTICE_FILE`].
//!
//! On success the task prints the publish order: every crate after the crates it
//! depends on.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::layers::{self, DepKind, Package};

/// The license expression every published crate carries.
pub(crate) const LICENSE: &str = "MIT OR Apache-2.0";

/// The repository every published crate links to.
pub(crate) const REPOSITORY: &str = "https://github.com/rda-rs/rda";

/// The license texts every published crate ships (rule 7).
pub(crate) const LICENSE_FILES: [&str; 2] = ["LICENSE-MIT", "LICENSE-APACHE"];

/// The third-party notice that crates with generated code ship (rule 7).
pub(crate) const NOTICE_FILE: &str = "THIRD-PARTY-NOTICES.md";

/// The license and notice files of one publishable crate, as read from its
/// directory (rule 7).
#[derive(Clone, Debug, Default)]
pub(crate) struct CrateFiles {
    /// The crate name.
    pub(crate) name: String,
    /// Whether the crate has a `src/generated` directory.
    pub(crate) has_generated_code: bool,
    /// The content of each file of [`LICENSE_FILES`] and [`NOTICE_FILE`] found in
    /// the crate directory, by file name; a missing file has no entry.
    pub(crate) files: BTreeMap<String, String>,
}

/// Checks rule 7: compares each crate's license and notice files with the
/// workspace root's copies in `root` (file name to content), and returns one
/// message per missing or differing file.
pub(crate) fn check_files(root: &BTreeMap<String, String>, crates: &[CrateFiles]) -> Vec<String> {
    let mut violations = Vec::new();
    for krate in crates {
        let notice = krate.has_generated_code.then_some(NOTICE_FILE);
        for file in LICENSE_FILES.into_iter().chain(notice) {
            match (krate.files.get(file), root.get(file)) {
                (None, _) => violations.push(format!(
                    "`{}` is missing `{file}`; copy it from the workspace root",
                    krate.name
                )),
                (Some(copy), Some(original)) if copy != original => violations.push(format!(
                    "`{}`: `{file}` differs from the workspace root copy; copy it again",
                    krate.name
                )),
                _ => {}
            }
        }
    }
    violations
}

/// The most keywords and categories crates.io accepts per crate.
const MAX_LIST: usize = 5;

/// The longest keyword crates.io accepts.
const MAX_KEYWORD_LEN: usize = 20;

/// crates.io category slugs this check accepts. Unknown slugs are rejected at
/// upload time, after earlier crates of the release may already be published.
/// The list is a subset of the categories on crates.io; add a slug here after
/// checking it on <https://crates.io/category_slugs>.
const KNOWN_CATEGORIES: &[&str] = &[
    "api-bindings",
    "asynchronous",
    "authentication",
    "caching",
    "command-line-interface",
    "command-line-utilities",
    "compression",
    "concurrency",
    "config",
    "cryptography",
    "data-structures",
    "database",
    "database-implementations",
    "date-and-time",
    "development-tools",
    "development-tools::build-utils",
    "development-tools::debugging",
    "development-tools::procedural-macro-helpers",
    "development-tools::profiling",
    "development-tools::testing",
    "encoding",
    "internationalization",
    "localization",
    "multimedia",
    "multimedia::audio",
    "network-programming",
    "parser-implementations",
    "parsing",
    "rust-patterns",
    "text-processing",
    "value-formatting",
    "wasm",
    "web-programming",
    "web-programming::http-client",
    "web-programming::http-server",
    "web-programming::websocket",
];

/// The package metadata fields that `cargo publish` and crates.io use.
#[derive(Clone, Debug, Default)]
pub(crate) struct Metadata {
    /// `description`.
    pub(crate) description: Option<String>,
    /// `license`.
    pub(crate) license: Option<String>,
    /// `repository`.
    pub(crate) repository: Option<String>,
    /// `readme`, as a path.
    pub(crate) readme: Option<String>,
    /// `documentation`.
    pub(crate) documentation: Option<String>,
    /// `rust-version`.
    pub(crate) rust_version: Option<String>,
    /// `keywords`.
    pub(crate) keywords: Vec<String>,
    /// `categories`.
    pub(crate) categories: Vec<String>,
    /// Whether a `[package.metadata.docs.rs]` table exists.
    pub(crate) docs_rs: bool,
}

/// A workspace package with its dependency data and publishing metadata.
#[derive(Clone, Debug)]
pub(crate) struct Manifest {
    /// Name, version, publishability and dependencies.
    pub(crate) package: Package,
    /// The publishing metadata.
    pub(crate) metadata: Metadata,
}

/// Extracts the workspace members with their publishing metadata from the JSON
/// output of `cargo metadata --format-version 1 --no-deps`.
///
/// # Errors
///
/// Returns a description of the problem when the JSON does not have the expected
/// shape.
pub(crate) fn parse_metadata(metadata: &Value) -> Result<Vec<Manifest>, String> {
    let packages = layers::parse_metadata(metadata)?;
    let by_name: BTreeMap<&str, &Value> = metadata["packages"]
        .as_array()
        .ok_or("`packages` is missing")?
        .iter()
        .filter_map(|p| Some((p["name"].as_str()?, p)))
        .collect();
    let mut out = Vec::new();
    for package in packages {
        let json = by_name
            .get(package.name.as_str())
            .ok_or_else(|| format!("package `{}` disappeared from the metadata", package.name))?;
        let text = |key: &str| json[key].as_str().map(str::to_owned);
        let list = |key: &str| -> Vec<String> {
            json[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        };
        let metadata = Metadata {
            description: text("description"),
            license: text("license"),
            repository: text("repository"),
            readme: text("readme"),
            documentation: text("documentation"),
            rust_version: text("rust_version"),
            keywords: list("keywords"),
            categories: list("categories"),
            docs_rs: json["metadata"]["docs"]["rs"].is_object(),
        };
        out.push(Manifest { package, metadata });
    }
    Ok(out)
}

/// Checks rules 1–6 (see the module documentation) and returns one message per
/// violation, in a stable order. An empty result means the workspace can be
/// published.
pub(crate) fn check(manifests: &[Manifest]) -> Vec<String> {
    let by_name: BTreeMap<&str, &Package> = manifests
        .iter()
        .map(|m| (m.package.name.as_str(), &m.package))
        .collect();
    let mut violations = Vec::new();

    for manifest in manifests {
        let package = &manifest.package;
        let name = package.name.as_str();
        if !package.publishable {
            continue;
        }
        if layers::INTERNAL.contains(&name) {
            violations.push(format!(
                "`{name}` is an internal tool and must set `publish = false`"
            ));
        }
        check_metadata(name, &manifest.metadata, &mut violations);

        for dep in &package.dependencies {
            let Some(target) = by_name.get(dep.name.as_str()) else {
                continue; // an external crate
            };
            let edge = format!("`{name}` -> `{}`", dep.name);
            if dep.kind == DepKind::Dev {
                if dep.req != "*" {
                    violations.push(format!(
                        "{edge}: dev-dependencies on workspace crates must be path-only \
                         (use `{{ path = \"../{}\" }}` without a version)",
                        dep.name
                    ));
                }
                continue;
            }
            if !target.publishable {
                let optional = if dep.optional { "optional " } else { "" };
                violations.push(format!(
                    "{edge}: {optional}dependency on a crate that is not published; \
                     add the edge in the release that first publishes `{}`",
                    dep.name
                ));
            }
            let pin = format!("={}", target.version);
            if !dep.path || dep.req != pin {
                violations.push(format!(
                    "{edge}: must be a path dependency pinned as `{pin}` (use the \
                     `[workspace.dependencies]` entry), found `{}`",
                    dep.req
                ));
            }
        }
    }

    let versions: BTreeSet<&str> = manifests
        .iter()
        .filter(|m| m.package.publishable)
        .map(|m| m.package.version.as_str())
        .collect();
    if versions.len() > 1 {
        let list: Vec<String> = manifests
            .iter()
            .filter(|m| m.package.publishable)
            .map(|m| format!("{} {}", m.package.name, m.package.version))
            .collect();
        violations.push(format!(
            "published crates must share one version, found: {}",
            list.join(", ")
        ));
    }
    violations
}

/// Checks rule 1 for one crate.
fn check_metadata(name: &str, metadata: &Metadata, violations: &mut Vec<String>) {
    let mut missing = |field: &str| {
        violations.push(format!("`{name}`: `{field}` is missing"));
    };
    if metadata.description.as_deref().is_none_or(str::is_empty) {
        missing("description");
    }
    if metadata.readme.is_none() {
        missing("readme");
    }
    if metadata.rust_version.is_none() {
        missing("rust-version");
    }
    if !metadata.docs_rs {
        missing("[package.metadata.docs.rs]");
    }
    if metadata.license.as_deref() != Some(LICENSE) {
        violations.push(format!("`{name}`: `license` must be `{LICENSE}`"));
    }
    if metadata.repository.as_deref() != Some(REPOSITORY) {
        violations.push(format!("`{name}`: `repository` must be `{REPOSITORY}`"));
    }
    let docs = format!("https://docs.rs/{name}");
    if metadata.documentation.as_deref() != Some(docs.as_str()) {
        violations.push(format!("`{name}`: `documentation` must be `{docs}`"));
    }

    if metadata.keywords.is_empty() || metadata.keywords.len() > MAX_LIST {
        violations.push(format!(
            "`{name}`: needs 1 to {MAX_LIST} keywords, found {}",
            metadata.keywords.len()
        ));
    }
    for keyword in &metadata.keywords {
        if !valid_keyword(keyword) {
            violations.push(format!(
                "`{name}`: keyword `{keyword}` is not valid on crates.io (at most \
                 {MAX_KEYWORD_LEN} ASCII letters, digits, `-`, `_` or `+`, starting \
                 with a letter or digit)"
            ));
        }
    }

    if metadata.categories.is_empty() || metadata.categories.len() > MAX_LIST {
        violations.push(format!(
            "`{name}`: needs 1 to {MAX_LIST} categories, found {}",
            metadata.categories.len()
        ));
    }
    for category in &metadata.categories {
        if !KNOWN_CATEGORIES.contains(&category.as_str()) {
            violations.push(format!(
                "`{name}`: category `{category}` is not a known crates.io slug \
                 (see KNOWN_CATEGORIES in xtask/src/publish.rs)"
            ));
        }
    }
}

/// Whether crates.io accepts `keyword`.
fn valid_keyword(keyword: &str) -> bool {
    let mut chars = keyword.chars();
    let starts_well = chars.next().is_some_and(|c| c.is_ascii_alphanumeric());
    starts_well
        && keyword.len() <= MAX_KEYWORD_LEN
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+'))
}

/// Orders the publishable crates so that every crate comes after the workspace
/// crates it depends on (normal and build dependencies). Ties are broken by name,
/// so the order is stable.
///
/// # Errors
///
/// Returns an error naming the crates involved when the dependencies form a cycle.
pub(crate) fn publish_order(manifests: &[Manifest]) -> Result<Vec<String>, String> {
    let published: BTreeSet<&str> = manifests
        .iter()
        .filter(|m| m.package.publishable)
        .map(|m| m.package.name.as_str())
        .collect();
    let mut pending: BTreeMap<&str, BTreeSet<&str>> = manifests
        .iter()
        .filter(|m| m.package.publishable)
        .map(|m| {
            let deps = m
                .package
                .dependencies
                .iter()
                .filter(|d| d.kind != DepKind::Dev && published.contains(d.name.as_str()))
                .map(|d| d.name.as_str())
                .collect();
            (m.package.name.as_str(), deps)
        })
        .collect();

    let mut order = Vec::new();
    while !pending.is_empty() {
        let ready: Vec<&str> = pending
            .iter()
            .filter(|(_, deps)| deps.is_empty())
            .map(|(name, _)| *name)
            .collect();
        if ready.is_empty() {
            let left: Vec<&str> = pending.keys().copied().collect();
            return Err(format!(
                "the dependencies of these crates form a cycle: {}",
                left.join(", ")
            ));
        }
        for name in ready {
            pending.remove(name);
            for deps in pending.values_mut() {
                deps.remove(name);
            }
            order.push(name.to_owned());
        }
    }
    Ok(order)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layers::Dependency;

    fn complete(name: &str) -> Metadata {
        Metadata {
            description: Some("A crate.".to_owned()),
            license: Some(LICENSE.to_owned()),
            repository: Some(REPOSITORY.to_owned()),
            readme: Some("../../README.md".to_owned()),
            documentation: Some(format!("https://docs.rs/{name}")),
            rust_version: Some("1.95".to_owned()),
            keywords: vec!["discord".to_owned(), "bot".to_owned()],
            categories: vec!["api-bindings".to_owned()],
            docs_rs: true,
        }
    }

    /// A dependency: `(name, req, kind, optional, path)`.
    type Dep<'a> = (&'a str, &'a str, DepKind, bool, bool);

    fn manifest(name: &str, version: &str, publishable: bool, deps: &[Dep<'_>]) -> Manifest {
        Manifest {
            package: Package {
                name: name.to_owned(),
                version: version.to_owned(),
                publishable,
                dependencies: deps
                    .iter()
                    .map(|&(name, req, kind, optional, path)| Dependency {
                        name: name.to_owned(),
                        req: req.to_owned(),
                        kind,
                        optional,
                        path,
                    })
                    .collect(),
            },
            metadata: complete(name),
        }
    }

    fn normal(name: &str) -> Dep<'_> {
        (name, "=0.1.0", DepKind::Normal, false, true)
    }

    #[test]
    fn ready_workspace_passes() {
        let manifests = [
            manifest("rda-base", "0.1.0", true, &[]),
            manifest(
                "rda-model",
                "0.1.0",
                true,
                &[
                    normal("rda-base"),
                    ("serde_json", "^1", DepKind::Normal, false, false),
                    ("rda-rt", "*", DepKind::Dev, false, true),
                ],
            ),
            manifest("rda-rt", "0.1.0", true, &[normal("rda-base")]),
            // Unpublished crates may do anything.
            manifest(
                "rda-cli",
                "0.0.0",
                false,
                &[("rda-model", "*", DepKind::Normal, false, true)],
            ),
        ];
        assert_eq!(check(&manifests), Vec::<String>::new());
    }

    #[test]
    fn missing_metadata_is_reported() {
        let mut bare = manifest("rda-base", "0.1.0", true, &[]);
        bare.metadata = Metadata::default();
        let violations = check(&[bare]);
        for field in [
            "description",
            "readme",
            "rust-version",
            "docs.rs",
            "license",
            "repository",
            "documentation",
            "keywords",
            "categories",
        ] {
            assert!(
                violations.iter().any(|v| v.contains(field)),
                "{field} not reported: {violations:?}"
            );
        }
    }

    #[test]
    fn unpublished_crates_need_no_metadata() {
        let mut bare = manifest("rda-voice", "0.1.0", false, &[]);
        bare.metadata = Metadata::default();
        assert_eq!(check(&[bare]), Vec::<String>::new());
    }

    #[test]
    fn invalid_keywords_and_categories_are_reported() {
        let mut m = manifest("rda-base", "0.1.0", true, &[]);
        m.metadata.keywords = vec![
            "-leading-dash".to_owned(),
            "has space".to_owned(),
            "a-keyword-that-is-far-too-long".to_owned(),
        ];
        m.metadata.categories = vec!["discord".to_owned()];
        let violations = check(&[m]);
        assert_eq!(violations.len(), 4, "{violations:?}");
    }

    #[test]
    fn too_many_keywords_are_reported() {
        let mut m = manifest("rda-base", "0.1.0", true, &[]);
        m.metadata.keywords = ["a", "b", "c", "d", "e", "f"].map(str::to_owned).to_vec();
        let violations = check(&[m]);
        assert!(violations[0].contains("1 to 5 keywords"), "{violations:?}");
    }

    #[test]
    fn wrong_documentation_link_is_reported() {
        let mut m = manifest("rda-base", "0.1.0", true, &[]);
        m.metadata.documentation = Some("https://docs.rs/rda".to_owned());
        let violations = check(&[m]);
        assert!(violations[0].contains("documentation"), "{violations:?}");
    }

    #[test]
    fn optional_dependency_on_unpublished_crate_is_reported() {
        let manifests = [
            manifest(
                "rda",
                "0.1.0",
                true,
                &[("rda-voice", "=0.1.0", DepKind::Normal, true, true)],
            ),
            manifest("rda-voice", "0.1.0", false, &[]),
        ];
        let violations = check(&manifests);
        assert_eq!(violations.len(), 1, "{violations:?}");
        assert!(
            violations[0].contains("optional dependency"),
            "{violations:?}"
        );
    }

    #[test]
    fn loose_or_registry_internal_dependency_is_reported() {
        let manifests = [
            manifest(
                "rda-model",
                "0.1.0",
                true,
                &[("rda-base", "^0.1.0", DepKind::Normal, false, true)],
            ),
            manifest(
                "rda-rt",
                "0.1.0",
                true,
                &[("rda-base", "=0.1.0", DepKind::Build, false, false)],
            ),
            manifest("rda-base", "0.1.0", true, &[]),
        ];
        let violations = check(&manifests);
        assert_eq!(violations.len(), 2, "{violations:?}");
        assert!(
            violations.iter().all(|v| v.contains("pinned")),
            "{violations:?}"
        );
    }

    #[test]
    fn versioned_dev_dependency_is_reported() {
        let manifests = [
            manifest(
                "rda-store",
                "0.1.0",
                true,
                &[("rda-rt", "=0.1.0", DepKind::Dev, false, true)],
            ),
            manifest("rda-rt", "0.1.0", true, &[]),
        ];
        let violations = check(&manifests);
        assert_eq!(violations.len(), 1, "{violations:?}");
        assert!(violations[0].contains("path-only"), "{violations:?}");
    }

    #[test]
    fn diverging_versions_are_reported() {
        let manifests = [
            manifest("rda-base", "0.1.0", true, &[]),
            manifest("rda-rt", "0.1.1", true, &[]),
            manifest("rda-voice", "0.0.0", false, &[]),
        ];
        let violations = check(&manifests);
        assert_eq!(violations.len(), 1, "{violations:?}");
        assert!(violations[0].contains("rda-rt 0.1.1"), "{violations:?}");
        assert!(!violations[0].contains("rda-voice"), "{violations:?}");
    }

    #[test]
    fn publishable_internal_tool_is_reported() {
        let violations = check(&[manifest("xtask", "0.1.0", true, &[])]);
        assert!(violations[0].contains("internal tool"), "{violations:?}");
    }

    fn files(name: &str, generated: bool, present: &[(&str, &str)]) -> CrateFiles {
        CrateFiles {
            name: name.to_owned(),
            has_generated_code: generated,
            files: present
                .iter()
                .map(|(file, text)| ((*file).to_owned(), (*text).to_owned()))
                .collect(),
        }
    }

    fn root_files() -> BTreeMap<String, String> {
        [
            ("LICENSE-MIT", "mit"),
            ("LICENSE-APACHE", "apache"),
            (NOTICE_FILE, "notice"),
        ]
        .into_iter()
        .map(|(file, text)| (file.to_owned(), text.to_owned()))
        .collect()
    }

    #[test]
    fn complete_license_files_pass() {
        let crates = [
            files(
                "rda-a",
                false,
                &[("LICENSE-MIT", "mit"), ("LICENSE-APACHE", "apache")],
            ),
            files(
                "rda-b",
                true,
                &[
                    ("LICENSE-MIT", "mit"),
                    ("LICENSE-APACHE", "apache"),
                    (NOTICE_FILE, "notice"),
                ],
            ),
        ];
        assert!(check_files(&root_files(), &crates).is_empty());
    }

    #[test]
    fn missing_or_stale_license_files_are_reported() {
        let crates = [
            files("rda-a", false, &[("LICENSE-MIT", "old mit")]),
            files(
                "rda-b",
                true,
                &[("LICENSE-MIT", "mit"), ("LICENSE-APACHE", "apache")],
            ),
        ];
        let violations = check_files(&root_files(), &crates);
        assert_eq!(violations.len(), 3, "{violations:?}");
        assert!(violations[0].contains("`rda-a`: `LICENSE-MIT` differs"));
        assert!(violations[1].contains("`rda-a` is missing `LICENSE-APACHE`"));
        assert!(violations[2].contains("`rda-b` is missing `THIRD-PARTY-NOTICES.md`"));
    }

    #[test]
    fn publish_order_puts_dependencies_first() {
        let manifests = [
            manifest(
                "rda",
                "0.1.0",
                true,
                &[normal("rda-http"), normal("rda-base")],
            ),
            manifest("rda-http", "0.1.0", true, &[normal("rda-base")]),
            manifest("rda-base", "0.1.0", true, &[]),
            manifest("rda-macros", "0.1.0", true, &[]),
            // Dev-dependencies and unpublished crates do not affect the order.
            manifest(
                "rda-test",
                "0.1.0",
                true,
                &[normal("rda"), ("rda-base", "*", DepKind::Dev, false, true)],
            ),
            manifest("rda-cli", "0.1.0", false, &[normal("rda-http")]),
        ];
        let order = publish_order(&manifests).expect("no cycle");
        assert_eq!(
            order,
            ["rda-base", "rda-macros", "rda-http", "rda", "rda-test"]
        );
    }

    #[test]
    fn publish_order_reports_cycles() {
        let manifests = [
            manifest("rda-a", "0.1.0", true, &[normal("rda-b")]),
            manifest("rda-b", "0.1.0", true, &[normal("rda-a")]),
        ];
        let error = publish_order(&manifests).expect_err("cycle");
        assert!(error.contains("rda-a, rda-b"), "{error}");
    }

    #[test]
    fn parses_cargo_metadata() {
        let metadata = serde_json::json!({
            "workspace_members": ["base-id"],
            "packages": [{
                "id": "base-id", "name": "rda-base", "version": "0.1.0", "publish": null,
                "description": "Core.", "license": LICENSE, "repository": REPOSITORY,
                "readme": "../../README.md", "documentation": "https://docs.rs/rda-base",
                "rust_version": "1.95", "keywords": ["discord"], "categories": ["api-bindings"],
                "metadata": { "docs": { "rs": { "all-features": true } } },
                "dependencies": [
                    { "name": "rda-rt", "req": "*", "kind": "dev", "optional": false, "path": "/w/crates/rda-rt" },
                    { "name": "serde_core", "req": "^1", "kind": null, "optional": true }
                ]
            }]
        });
        let manifests = parse_metadata(&metadata).expect("valid metadata");
        assert_eq!(manifests.len(), 1);
        let m = &manifests[0];
        assert!(m.metadata.docs_rs);
        assert_eq!(m.metadata.keywords, ["discord"]);
        assert!(m.package.dependencies[0].path);
        assert!(!m.package.dependencies[1].path);
        assert!(m.package.dependencies[1].optional);
        assert_eq!(check(&manifests), Vec::<String>::new());
    }
}
