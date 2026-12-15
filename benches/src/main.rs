//! `rda-bench`: runs RDA's benchmarks and simulations and prints the
//! numbers. See `benches/README.md`.

// The tool's output is its purpose.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::process::ExitCode;

use rda_bench::measure::bytes;
use rda_bench::{shards, timers};

const HELP: &str = "\
rda-bench: RDA's benchmarks and simulations

USAGE:
    rda-bench <BENCHMARK> [OPTIONS]

BENCHMARKS:
    shards      the shard simulation (default 512 shards, --full 10,000)
    timers      coarse timers (default 1,000,000, --full 10,000,000)

OPTIONS:
    --full                  the full size (see benches/README.md for RAM and time)
    --shards <N>            shards to simulate
    --max-concurrency <N>   identify buckets (default 16)
    --seed <N>              the seed of the run
    --count <N>             timers or jobs to run
    --json <PATH>           also write the results as JSON

Exits with 1 when an invariant or budget is broken.";

/// The parsed command line.
struct Args {
    benchmark: String,
    full: bool,
    shards: Option<u32>,
    max_concurrency: Option<u16>,
    seed: Option<u64>,
    count: Option<usize>,
    json: Option<String>,
}

fn parse(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
    let benchmark = args.next().ok_or("name a benchmark")?;
    let mut parsed = Args {
        benchmark,
        full: false,
        shards: None,
        max_concurrency: None,
        seed: None,
        count: None,
        json: None,
    };
    while let Some(flag) = args.next() {
        let mut value = || args.next().ok_or(format!("{flag} needs a value"));
        let number = |text: String| {
            text.replace('_', "")
                .parse::<u64>()
                .map_err(|_| format!("{flag}: `{text}` is not a number"))
        };
        match flag.as_str() {
            "--full" => parsed.full = true,
            "--shards" => parsed.shards = Some(narrow(number(value()?)?, &flag)?),
            "--max-concurrency" => {
                parsed.max_concurrency = Some(narrow(number(value()?)?, &flag)?);
            }
            "--seed" => parsed.seed = Some(number(value()?)?),
            "--count" => parsed.count = Some(narrow(number(value()?)?, &flag)?),
            "--json" => parsed.json = Some(value()?),
            other => return Err(format!("unknown option `{other}`")),
        }
    }
    Ok(parsed)
}

fn narrow<T: TryFrom<u64>>(value: u64, flag: &str) -> Result<T, String> {
    T::try_from(value).map_err(|_| format!("{flag}: {value} is too large"))
}

fn main() -> ExitCode {
    let args = match parse(std::env::args().skip(1)) {
        Ok(args) if args.benchmark != "help" && args.benchmark != "--help" => args,
        Ok(_) => {
            println!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Err(problem) => {
            eprintln!("rda-bench: {problem}\n\n{HELP}");
            return ExitCode::from(2);
        }
    };
    let (json, violations) = match args.benchmark.as_str() {
        "shards" => run_shards(&args),
        "timers" => run_timers(&args),
        other => {
            eprintln!("rda-bench: unknown benchmark `{other}`\n\n{HELP}");
            return ExitCode::from(2);
        }
    };
    if let Some(path) = &args.json
        && let Err(error) = std::fs::write(path, format!("{json:#}\n"))
    {
        eprintln!("rda-bench: cannot write {path}: {error}");
        return ExitCode::from(2);
    }
    if violations.is_empty() {
        println!("\nPASS");
        ExitCode::SUCCESS
    } else {
        println!("\nFAIL");
        for violation in &violations {
            println!("  - {violation}");
        }
        ExitCode::FAILURE
    }
}

fn run_shards(args: &Args) -> (serde_json::Value, Vec<String>) {
    let default = if args.full {
        shards::FULL_SHARDS
    } else {
        shards::DEFAULT_SHARDS
    };
    let mut config = shards::Config::new(args.shards.unwrap_or(default));
    if let Some(max_concurrency) = args.max_concurrency {
        config.max_concurrency = max_concurrency;
    }
    if let Some(seed) = args.seed {
        config.seed = seed;
    }
    println!(
        "shard simulation: {} shards, max_concurrency {}, seed {}",
        config.shards, config.max_concurrency, config.seed
    );
    let report = shards::run(&config);
    println!(
        "simulated {:.0} s in {:.1} s real; heap {} per shard, peak {}",
        report.simulated.as_secs_f64(),
        report.real.as_secs_f64(),
        bytes(report.heap_per_shard()),
        bytes(report.heap_peak()),
    );
    println!(
        "{:<20} {:>6} {:>11} {:>9} {:>10} {:>8}",
        "scenario", "hit", "recovery s", "bound s", "identifies", "resumes"
    );
    for result in &report.scenarios {
        println!(
            "{:<20} {:>6} {:>11} {:>9.1} {:>10} {:>8}",
            result.scenario.name(),
            result.hit,
            result
                .recovery
                .map_or_else(|| "never".to_owned(), |d| format!("{:.1}", d.as_secs_f64())),
            result.bound.as_secs_f64(),
            result.identifies,
            result.resumes,
        );
    }
    let c = &report.counters;
    println!(
        "events: {} generated, {} processed, {} lost with their session, {} duplicates, {} gaps",
        c.generated, c.processed, c.lost, c.duplicates, c.gaps
    );
    println!(
        "session starts: {} of {} (refused locally: {}); pacing violations: {}; most events held for one shard: {}",
        report.discord_starts,
        report.start_limit,
        c.refused_starts,
        c.pacing_violations,
        c.max_buffer
    );
    (report.to_json(), report.violations())
}

fn run_timers(args: &Args) -> (serde_json::Value, Vec<String>) {
    let default = if args.full {
        timers::FULL_TIMERS
    } else {
        timers::DEFAULT_TIMERS
    };
    let count = args.count.unwrap_or(default);
    println!("coarse timers: {count} timers in one shard");
    let report = timers::run(count);
    println!(
        "heap per timer: {} B in the service + {} B handle (budget {} B); peak {}",
        report.service_bytes_per_timer,
        report.handle_bytes,
        timers::BYTES_PER_TIMER_BUDGET,
        bytes(report.heap_peak)
    );
    println!(
        "per operation: insert {:.0} ns, reset {:.0} ns, cancel {:.0} ns (budget {:.0} ns)",
        report.insert_ns,
        report.reset_ns,
        report.cancel_ns,
        timers::NANOS_PER_OP_BUDGET
    );
    let ms = |d: std::time::Duration| d.as_secs_f64() * 1e3;
    println!(
        "lateness ({} ms resolution): p50 {:.1} ms, p99 {:.1} ms, max {:.1} ms; {} early; {:.1} s real",
        timers::resolution().as_millis(),
        ms(report.lateness.quantile(0.5)),
        ms(report.lateness.quantile(0.99)),
        ms(report.lateness.max()),
        report.early,
        report.real.as_secs_f64()
    );
    (report.to_json(), report.violations())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Result<Args, String> {
        parse(line.split_whitespace().map(str::to_owned))
    }

    #[test]
    fn options_are_parsed() {
        let parsed =
            args("shards --shards 10_000 --max-concurrency 64 --seed 9 --count 5 --full").unwrap();
        assert_eq!(parsed.count, Some(5));
        assert_eq!(parsed.benchmark, "shards");
        assert_eq!(parsed.shards, Some(10_000));
        assert_eq!(parsed.max_concurrency, Some(64));
        assert_eq!(parsed.seed, Some(9));
        assert!(parsed.full);
        assert!(args("").is_err());
        assert!(args("shards --shards").is_err());
        assert!(args("shards --shards many").is_err());
        assert!(args("shards --max-concurrency 70000").is_err());
        assert!(args("shards --bogus").is_err());
    }
}
