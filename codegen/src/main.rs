//! Command-line entry point of the RDA code generator (internal tool).
//!
//! | Command | What it does |
//! |---|---|
//! | `check` | Verifies the pinned schema against `spec.lock` and reads it |
//! | `report` | Prints the structural report of the schema |
//! | `generate` | Writes the generated model code (`--check` only compares) |

// A command-line tool reports its results on the terminal.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::process::ExitCode;

use rda_codegen::graph::Report;

const USAGE: &str = "\
usage: rda-codegen <command>

commands:
  check    verify the pinned schema against spec.lock and read it
  report   print the structural report of the schema
  generate write the generated model code
           (--check: fail if the committed code is out of date)";

fn main() -> ExitCode {
    let command = std::env::args().nth(1);
    let result = match command.as_deref() {
        Some("check") => check(),
        Some("report") => report(),
        Some("generate") => generate(std::env::args().nth(2).as_deref() == Some("--check")),
        Some("help" | "-h" | "--help") => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn check() -> Result<(), String> {
    let (lock, spec) = rda_codegen::load_spec(&rda_codegen::package_dir())?;
    warn(&spec);
    println!(
        "schema ok: commit {} ({} operations, {} schemas, {} warnings)",
        lock.commit,
        spec.operations.len(),
        spec.schemas.len(),
        spec.warnings.len()
    );
    Ok(())
}

/// Prints what the schema reader could not make sense of.
fn warn(spec: &rda_codegen::openapi::Spec) {
    for warning in &spec.warnings {
        eprintln!("warning: {warning}");
    }
}

fn report() -> Result<(), String> {
    let (_, spec) = rda_codegen::load_spec(&rda_codegen::package_dir())?;
    print!("{}", Report::build(&spec)?);
    Ok(())
}

fn generate(check_only: bool) -> Result<(), String> {
    let dir = rda_codegen::package_dir();
    let (lock, mut spec) = rda_codegen::load_spec(&dir)?;
    warn(&spec);
    let mut overrides = rda_codegen::overrides::Overrides::load(&dir)?;
    overrides.load_lock(&dir)?;
    overrides.deprecations = rda_codegen::deprecations::Deprecations::load(&dir)?;
    overrides.deprecations.check(&spec)?;
    let events = rda_codegen::events::Events::load(&dir)?;
    rda_codegen::events::inject(&events, &mut spec, &mut overrides)?;
    let limits = rda_codegen::limits::load(&dir)?;
    let document: serde_json::Value = serde_json::from_slice(&lock.read_verified(&dir)?)
        .map_err(|e| format!("the schema is not valid JSON: {e}"))?;
    let files =
        rda_codegen::generate::generate(&lock, &spec, &overrides, &events, (&limits, &document))?;
    let root = rda_codegen::workspace_root();
    if check_only {
        let differing = rda_codegen::generate::check(&root, &files)?;
        if differing.is_empty() {
            println!("generated code is up to date ({} files)", files.len());
            return Ok(());
        }
        let list: Vec<String> = differing
            .iter()
            .map(|p| format!("  {}", p.display()))
            .collect();
        return Err(format!(
            "generated code is out of date:\n{}\nrun `cargo run -p rda-codegen -- generate`",
            list.join("\n")
        ));
    }
    rda_codegen::generate::write(&root, &files)?;
    println!("wrote {} files", files.len());
    Ok(())
}
