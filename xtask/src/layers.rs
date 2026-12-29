//! `cargo xtask check-layers`: enforces the crate dependency rules of the workspace.
//!
//! RDA's crates form a fixed, layered graph. A lower crate never depends on a higher
//! one, and some crates must stay free of any async runtime so that they can be used
//! on their own and on wasm. These rules are easy to break by accident with a single
//! line in a `Cargo.toml`, so CI checks them on every change:
//!
//! 1. **Known crates.** Every workspace member is listed in [`ALLOWED`] or
//!    [`INTERNAL`]. Adding a crate means deciding where it sits in the graph.
//! 2. **Allowed edges.** A crate's normal and build dependencies on other workspace
//!    crates are a subset of its row in [`ALLOWED`]. Internal tools are never a
//!    dependency of a library crate.
//! 3. **Exact pins.** Normal and build dependencies between workspace crates use an
//!    exact version requirement (`=x.y.z`) equal to the workspace version, because
//!    all crates are released together.
//! 4. **Path-only test kit.** A dev-dependency on `rda-test` carries no version, so
//!    publishing strips it (`rda-test` itself depends on `rda`).
//! 5. **Publishable closure.** A crate that can be published depends only on crates
//!    that can be published.
//! 6. **Runtime-free crates.** [`RUNTIME_FREE`] crates have no async runtime in
//!    their normal dependency tree, with their default features.
//!
//! Rules 1–5 are checked from `cargo metadata`; rule 6 uses `cargo tree`.

use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;

use serde_json::Value;

/// The allowed normal and build dependencies of each library and binary crate on
/// other workspace crates. Optional dependencies count as edges too.
pub(crate) const ALLOWED: &[(&str, &[&str])] = &[
    ("rda-base", &[]),
    ("rda-macros", &[]),
    ("rda-rt", &["rda-base"]),
    ("rda-model", &["rda-base"]),
    // `rda-rt` only with the feature `blob-s3`.
    ("rda-store", &["rda-base", "rda-rt"]),
    ("rda-http", &["rda-base", "rda-rt", "rda-model"]),
    ("rda-cache", &["rda-base", "rda-model"]),
    (
        "rda-gateway",
        &[
            "rda-base",
            "rda-rt",
            "rda-model",
            "rda-store",
            "rda-cache",
            "rda-http",
        ],
    ),
    (
        "rda-voice",
        &["rda-base", "rda-rt", "rda-model", "rda-http"],
    ),
    (
        "rda-lavalink",
        &["rda-base", "rda-rt", "rda-model", "rda-http"],
    ),
    (
        "rda",
        &[
            "rda-base",
            "rda-rt",
            "rda-model",
            "rda-macros",
            "rda-store",
            "rda-http",
            "rda-gateway",
            "rda-cache",
            "rda-voice",
            "rda-lavalink",
            "rda-redis",
            "rda-postgres",
            "rda-nats",
            "rda-kafka",
        ],
    ),
    (
        "rda-redis",
        &[
            "rda-base",
            "rda-rt",
            "rda-store",
            "rda-gateway",
            "rda-http",
            "rda-model",
            "rda-cache",
        ],
    ),
    (
        "rda-postgres",
        &["rda-base", "rda-rt", "rda-model", "rda-store"],
    ),
    (
        "rda-nats",
        &["rda-base", "rda-rt", "rda-store", "rda-gateway"],
    ),
    (
        "rda-kafka",
        &["rda-base", "rda-rt", "rda-store", "rda-gateway"],
    ),
    (
        "rda-test",
        &[
            "rda",
            "rda-gateway",
            "rda-cache",
            "rda-http",
            "rda-model",
            "rda-rt",
            "rda-base",
        ],
    ),
    (
        "rda-proxy",
        &[
            "rda-base",
            "rda-model",
            "rda-rt",
            "rda-http",
            "rda-gateway",
            "rda-cache",
            "rda-store",
            "rda-redis",
            "rda-nats",
            "rda-kafka",
        ],
    ),
    ("rda-cli", &["rda-rt", "rda-model", "rda-http", "rda-store"]),
];

/// Internal packages: never published and free to depend on any workspace crate.
pub(crate) const INTERNAL: &[&str] = &[
    "rda-codegen",
    "xtask",
    "rda-examples",
    "rda-example-workers",
    "rda-bench",
    "rda-contract-bot",
    "rda-guide-check",
];

/// Crates that must not pull in an async runtime with their default features.
pub(crate) const RUNTIME_FREE: &[&str] = &["rda-base", "rda-model", "rda-store", "rda-cache"];

/// Crate names that count as an async runtime for [`RUNTIME_FREE`].
const RUNTIMES: &[&str] = &["tokio", "async-std", "smol", "async-executor", "async-io"];

/// The kind of a dependency, as `cargo metadata` reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DepKind {
    /// A regular `[dependencies]` entry.
    Normal,
    /// A `[build-dependencies]` entry.
    Build,
    /// A `[dev-dependencies]` entry.
    Dev,
}

/// One dependency of a workspace package.
#[derive(Clone, Debug)]
pub(crate) struct Dependency {
    /// The package name of the dependency (not a rename).
    pub(crate) name: String,
    /// The version requirement as written, `*` when none was given.
    pub(crate) req: String,
    /// Which dependency table it comes from.
    pub(crate) kind: DepKind,
    /// Whether it is an optional dependency (enabled by a feature).
    pub(crate) optional: bool,
    /// Whether it is a path dependency (a workspace crate on disk).
    pub(crate) path: bool,
}

/// The parts of a workspace package the checks need.
#[derive(Clone, Debug)]
pub(crate) struct Package {
    /// The package name.
    pub(crate) name: String,
    /// The package version.
    pub(crate) version: String,
    /// Whether `cargo publish` may upload it (`publish` is not `false`).
    pub(crate) publishable: bool,
    /// All of its dependencies.
    pub(crate) dependencies: Vec<Dependency>,
}

/// Extracts the workspace members from the JSON output of
/// `cargo metadata --format-version 1 --no-deps`.
///
/// # Errors
///
/// Returns a description of the problem when the JSON does not have the expected
/// shape, for example after an incompatible change of the metadata format.
pub(crate) fn parse_metadata(metadata: &Value) -> Result<Vec<Package>, String> {
    let members: BTreeSet<&str> = metadata["workspace_members"]
        .as_array()
        .ok_or("`workspace_members` is missing")?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let packages = metadata["packages"]
        .as_array()
        .ok_or("`packages` is missing")?;

    let mut out = Vec::new();
    for package in packages {
        let id = package["id"].as_str().ok_or("a package has no `id`")?;
        if !members.contains(id) {
            continue;
        }
        let field = |key: &str| {
            package[key]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("package `{id}` has no `{key}`"))
        };
        // `publish` is `null` when publishing is allowed and a list of allowed
        // registries otherwise; `publish = false` becomes an empty list.
        let publishable = match &package["publish"] {
            Value::Null => true,
            Value::Array(registries) => !registries.is_empty(),
            _ => return Err(format!("package `{id}` has an unexpected `publish` value")),
        };
        let mut dependencies = Vec::new();
        for dep in package["dependencies"].as_array().into_iter().flatten() {
            let kind = match dep["kind"].as_str() {
                None => DepKind::Normal,
                Some("build") => DepKind::Build,
                Some("dev") => DepKind::Dev,
                Some(other) => return Err(format!("unknown dependency kind `{other}`")),
            };
            dependencies.push(Dependency {
                name: dep["name"].as_str().unwrap_or_default().to_owned(),
                req: dep["req"].as_str().unwrap_or("*").to_owned(),
                kind,
                optional: dep["optional"].as_bool().unwrap_or(false),
                path: dep["path"].is_string(),
            });
        }
        out.push(Package {
            name: field("name")?,
            version: field("version")?,
            publishable,
            dependencies,
        });
    }
    Ok(out)
}

/// Checks rules 1–5 (see the module documentation) and returns one message per
/// violation, in a stable order. An empty result means the graph is valid.
pub(crate) fn check(packages: &[Package]) -> Vec<String> {
    let allowed: BTreeMap<&str, &[&str]> = ALLOWED.iter().copied().collect();
    let by_name: BTreeMap<&str, &Package> = packages.iter().map(|p| (p.name.as_str(), p)).collect();
    let mut violations = Vec::new();

    for package in packages {
        let name = package.name.as_str();
        let internal = INTERNAL.contains(&name);
        let Some(row) = allowed.get(name).copied().or(internal.then_some(&[][..])) else {
            violations.push(format!(
                "`{name}` is not listed in xtask's layer table; add it to ALLOWED or INTERNAL"
            ));
            continue;
        };

        for dep in &package.dependencies {
            let Some(target) = by_name.get(dep.name.as_str()) else {
                continue; // an external crate
            };
            let edge = format!("`{name}` -> `{}`", dep.name);
            if dep.kind == DepKind::Dev {
                if dep.name == "rda-test" && dep.req != "*" {
                    violations.push(format!(
                        "{edge}: dev-dependencies on rda-test must be path-only (remove the version)"
                    ));
                }
                continue;
            }
            if !internal && !row.contains(&dep.name.as_str()) {
                violations.push(format!("{edge}: dependency not allowed by the layer table"));
            }
            if !internal {
                let pin = format!("={}", target.version);
                if dep.req != pin {
                    violations.push(format!(
                        "{edge}: internal dependencies must be pinned as `{pin}`, found `{}`",
                        dep.req
                    ));
                }
            }
            if package.publishable && !target.publishable {
                violations.push(format!(
                    "{edge}: a publishable crate depends on a crate that is not published"
                ));
            }
        }
    }
    violations
}

/// Checks rule 6: runs `cargo tree` for every [`RUNTIME_FREE`] crate and reports
/// any async runtime found in its normal dependency tree.
///
/// # Errors
///
/// Returns an error when `cargo tree` cannot be run or fails.
pub(crate) fn check_runtime_free(cargo: &str) -> Result<Vec<String>, String> {
    let mut violations = Vec::new();
    for krate in RUNTIME_FREE {
        let output = Command::new(cargo)
            .args(["tree", "--package", krate, "--edges", "normal"])
            .args(["--prefix", "none", "--format", "{p}"])
            .output()
            .map_err(|e| format!("failed to run `cargo tree`: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "`cargo tree -p {krate}` failed:\n{}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        let tree = String::from_utf8_lossy(&output.stdout);
        for line in tree.lines() {
            let dep = line.split_whitespace().next().unwrap_or_default();
            if RUNTIMES.contains(&dep) {
                violations.push(format!(
                    "`{krate}` must stay runtime-free but depends on `{dep}`"
                ));
            }
        }
    }
    violations.sort();
    violations.dedup();
    Ok(violations)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(name: &str, publishable: bool, deps: &[(&str, &str, DepKind)]) -> Package {
        Package {
            name: name.to_owned(),
            version: "0.1.0".to_owned(),
            publishable,
            dependencies: deps
                .iter()
                .map(|&(name, req, kind)| Dependency {
                    name: name.to_owned(),
                    req: req.to_owned(),
                    kind,
                    optional: false,
                    path: true,
                })
                .collect(),
        }
    }

    #[test]
    fn valid_graph_passes() {
        let packages = [
            package("rda-base", true, &[("serde_core", "1", DepKind::Normal)]),
            package(
                "rda-model",
                true,
                &[("rda-base", "=0.1.0", DepKind::Normal)],
            ),
            package(
                "rda-test",
                false,
                &[("rda-model", "=0.1.0", DepKind::Normal)],
            ),
            package("rda-codegen", false, &[("rda-model", "*", DepKind::Normal)]),
        ];
        assert_eq!(check(&packages), Vec::<String>::new());
    }

    #[test]
    fn forbidden_edge_is_reported() {
        // rda-model must never depend on rda-http (a higher layer).
        let packages = [
            package(
                "rda-model",
                true,
                &[("rda-http", "=0.1.0", DepKind::Normal)],
            ),
            package("rda-http", true, &[]),
        ];
        let violations = check(&packages);
        assert_eq!(violations.len(), 1, "{violations:?}");
        assert!(violations[0].contains("not allowed"), "{violations:?}");
    }

    #[test]
    fn unknown_crate_is_reported() {
        let violations = check(&[package("rda-new", false, &[])]);
        assert!(violations[0].contains("not listed"), "{violations:?}");
    }

    #[test]
    fn loose_internal_requirement_is_reported() {
        let packages = [
            package("rda-model", true, &[("rda-base", "0.1", DepKind::Normal)]),
            package("rda-base", true, &[]),
        ];
        let violations = check(&packages);
        assert!(violations[0].contains("pinned"), "{violations:?}");
    }

    #[test]
    fn versioned_rda_test_dev_dependency_is_reported() {
        let packages = [
            package("rda-http", true, &[("rda-test", "=0.1.0", DepKind::Dev)]),
            package("rda-test", false, &[]),
        ];
        let violations = check(&packages);
        assert!(violations[0].contains("path-only"), "{violations:?}");
    }

    #[test]
    fn publishable_crate_on_unpublished_crate_is_reported() {
        let packages = [
            package(
                "rda-model",
                true,
                &[("rda-base", "=0.1.0", DepKind::Normal)],
            ),
            package("rda-base", false, &[]),
        ];
        let violations = check(&packages);
        assert!(violations[0].contains("not published"), "{violations:?}");
    }

    #[test]
    fn parses_cargo_metadata() {
        let metadata = serde_json::json!({
            "workspace_members": ["a-id"],
            "packages": [
                {
                    "id": "a-id", "name": "rda-base", "version": "0.1.0", "publish": [],
                    "dependencies": [{ "name": "rda-x", "req": "=0.1.0", "kind": "dev" }]
                },
                { "id": "external", "name": "serde", "version": "1.0.0", "publish": null }
            ]
        });
        let packages = parse_metadata(&metadata).expect("valid metadata");
        assert_eq!(packages.len(), 1);
        assert!(!packages[0].publishable);
        assert_eq!(packages[0].dependencies[0].kind, DepKind::Dev);
    }
}
