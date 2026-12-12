//! Command-line entry point of the RDA code generator (internal tool).
//!
//! | Command | What it does |
//! |---|---|
//! | `check` | Verifies the pinned schema against `spec.lock` and reads it |
//! | `report` | Prints the structural report of the schema |

// A command-line tool reports its results on the terminal.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::process::ExitCode;

use rda_codegen::graph::Report;

const USAGE: &str = "\
usage: rda-codegen <command>

commands:
  check    verify the pinned schema against spec.lock and read it
  report   print the structural report of the schema";

fn main() -> ExitCode {
    let command = std::env::args().nth(1);
    let result = match command.as_deref() {
        Some("check") => check(),
        Some("report") => report(),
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
    println!(
        "schema ok: commit {} ({} operations, {} schemas, {} warnings)",
        lock.commit,
        spec.operations.len(),
        spec.schemas.len(),
        spec.warnings.len()
    );
    Ok(())
}

fn report() -> Result<(), String> {
    let (_, spec) = rda_codegen::load_spec(&rda_codegen::package_dir())?;
    print!("{}", Report::build(&spec)?);
    Ok(())
}
