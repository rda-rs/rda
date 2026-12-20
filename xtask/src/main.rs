//! Development tasks for the RDA workspace, run as `cargo xtask <task>`.
//!
//! The tasks automate checks that are specific to this repository and therefore
//! cannot be expressed with standard Cargo tooling. They run in CI and can be run
//! locally with the same command.
//!
//! | Task | What it does |
//! |---|---|
//! | `check-layers` | Verifies the crate dependency rules (see `layers.rs`) and the layer order inside `rda-model` (see `model_layers.rs`) |
//! | `publish-check` | Verifies that the published crates are ready for `cargo publish` and prints the publish order (see `publish.rs`); no network access |
//! | `bench-gate` | Runs the instruction-count benchmarks under Valgrind and the allocation benchmarks, and fails on a regression against `benches/micro/baseline.json`; `--update` rewrites the baseline (see `bench_gate.rs`; Linux only) |

// A command-line tool reports its results on the terminal.
#![allow(clippy::print_stdout, clippy::print_stderr)]

mod bench_gate;
#[cfg(test)]
mod deploy;
#[cfg(test)]
mod helm;
mod layers;
mod model_layers;
mod publish;

use std::process::{Command, ExitCode};

const USAGE: &str = "\
usage: cargo xtask <task>

tasks:
  check-layers   verify the crate dependency rules and the rda-model layer order
  publish-check  verify the published crates' manifests and print the publish order
  bench-gate     run the instruction-count (Linux, Valgrind) and allocation benchmarks
                 and compare them with benches/micro/baseline.json; `--update` rewrites it";

fn main() -> ExitCode {
    let task = std::env::args().nth(1);
    match task.as_deref() {
        Some("check-layers") => report("check-layers", check_layers()),
        Some("publish-check") => report("publish-check", publish_check()),
        Some("bench-gate") => {
            let update = match std::env::args().nth(2).as_deref() {
                None => false,
                Some("--update") => true,
                Some(other) => {
                    eprintln!("unknown bench-gate option `{other}`\n\n{USAGE}");
                    return ExitCode::FAILURE;
                }
            };
            report(
                "bench-gate",
                bench_gate::run(&cargo(), &workspace_root(), update),
            )
        }
        Some("help" | "-h" | "--help") => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("unknown task `{other}`\n\n{USAGE}");
            ExitCode::FAILURE
        }
        None => {
            eprintln!("{USAGE}");
            ExitCode::FAILURE
        }
    }
}

/// The `cargo` binary that invoked this task, so the same toolchain is used.
fn cargo() -> String {
    std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned())
}

/// The workspace root: the parent of this crate's directory.
fn workspace_root() -> std::path::PathBuf {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest_dir.parent().unwrap_or(manifest_dir).to_path_buf()
}

/// Runs `cargo metadata --no-deps` for the workspace and parses its output.
fn workspace_metadata(cargo: &str) -> Result<serde_json::Value, String> {
    let output = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .output()
        .map_err(|e| format!("failed to run `cargo metadata`: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "`cargo metadata` failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("`cargo metadata` returned invalid JSON: {e}"))
}

/// Runs every layer rule and collects the violations.
fn check_layers() -> Result<Vec<String>, String> {
    let cargo = cargo();
    let metadata = workspace_metadata(&cargo)?;
    let packages = layers::parse_metadata(&metadata)?;
    let mut violations = layers::check(&packages);
    violations.extend(layers::check_runtime_free(&cargo)?);
    let model_src = metadata["workspace_root"]
        .as_str()
        .map(|root| std::path::Path::new(root).join("crates/rda-model/src"))
        .ok_or("`cargo metadata` has no workspace root")?;
    violations.extend(model_layers::check_model(&model_src)?);
    Ok(violations)
}

/// Runs every publishing rule and, when they pass, prints the published crates in
/// the order `cargo publish` must upload them.
fn publish_check() -> Result<Vec<String>, String> {
    let metadata = workspace_metadata(&cargo())?;
    let manifests = publish::parse_metadata(&metadata)?;
    let mut violations = publish::check(&manifests);
    violations.extend(license_file_violations(&metadata, &manifests)?);
    if violations.is_empty() {
        let order = publish::publish_order(&manifests)?;
        let version = manifests
            .iter()
            .find(|m| m.package.publishable)
            .map_or("-", |m| m.package.version.as_str());
        println!(
            "{} crates to publish at version {version}, in this order:",
            order.len()
        );
        for (index, name) in order.iter().enumerate() {
            println!("  {:>2}. {name}", index + 1);
        }
    }
    Ok(violations)
}

/// Reads the license and notice files of the workspace root and of every
/// publishable crate, and checks them with [`publish::check_files`].
fn license_file_violations(
    metadata: &serde_json::Value,
    manifests: &[publish::Manifest],
) -> Result<Vec<String>, String> {
    let root = std::path::PathBuf::from(
        metadata["workspace_root"]
            .as_str()
            .ok_or("`workspace_root` is missing")?,
    );
    let read_files = |dir: &std::path::Path| {
        publish::LICENSE_FILES
            .into_iter()
            .chain([publish::NOTICE_FILE])
            .filter_map(|file| {
                let text = std::fs::read_to_string(dir.join(file)).ok()?;
                Some((file.to_owned(), text))
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let mut crates = Vec::new();
    for manifest in manifests.iter().filter(|m| m.package.publishable) {
        let name = &manifest.package.name;
        let manifest_path = metadata["packages"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|p| p["name"].as_str() == Some(name))
            .and_then(|p| p["manifest_path"].as_str())
            .ok_or_else(|| format!("no manifest path for `{name}`"))?;
        let dir = std::path::Path::new(manifest_path)
            .parent()
            .ok_or_else(|| format!("bad manifest path for `{name}`"))?;
        crates.push(publish::CrateFiles {
            name: name.clone(),
            has_generated_code: dir.join("src").join("generated").is_dir(),
            files: read_files(dir),
        });
    }
    Ok(publish::check_files(&read_files(&root), &crates))
}

/// Prints the outcome of a check and turns it into the process exit code.
fn report(task: &str, result: Result<Vec<String>, String>) -> ExitCode {
    match result {
        Ok(violations) if violations.is_empty() => {
            println!("{task}: ok");
            ExitCode::SUCCESS
        }
        Ok(violations) => {
            for violation in &violations {
                eprintln!("error: {violation}");
            }
            eprintln!("{task}: {} violation(s)", violations.len());
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
