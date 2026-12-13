//! The `contract-bot` binary; see the library docs and `README.md`.

// A command-line tool reports on the terminal.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::process::ExitCode;
use std::sync::Arc;

use rda_contract_bot::config::{Command, Setup, USAGE, parse_args};
use rda_contract_bot::{RunOptions, run};
use rda_http::transport::{ReqwestTransport, TransportConfig};

fn main() -> ExitCode {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(Command::Help) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(Command::Run(args)) => args,
        Err(error) => {
            eprintln!("error: {error}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let setup = match Setup::from_lookup(|name| std::env::var(name).ok()) {
        Ok(setup) => setup,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::from(2);
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("error: the async runtime cannot start: {error}");
            return ExitCode::from(2);
        }
    };
    let result = runtime.block_on(async {
        let transport = ReqwestTransport::new(&TransportConfig::default())
            .map_err(|error| format!("the HTTP transport cannot be built: {error}"))?;
        run(
            &args,
            setup,
            Arc::new(transport),
            RunOptions::default(),
            |line| println!("{line}"),
        )
        .await
    });
    match result {
        Ok(outcome) => {
            let verdict = if outcome.passed { "PASS" } else { "FAIL" };
            println!(
                "{verdict}: report written to {}",
                args.out.join("report.md").display()
            );
            if outcome.passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(2)
        }
    }
}
