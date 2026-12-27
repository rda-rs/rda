//! `bench-gate`: the instruction-count and allocation regression gate.
//!
//! Runs the instruction-count benchmarks of `rda-bench` ([`BENCHES`])
//! under Valgrind's Callgrind (through gungraun), reads the instruction
//! count (`Ir`) of every benchmark from gungraun's JSON output and compares
//! it with the committed baseline, `benches/micro/baseline.json`. A
//! benchmark that needs more instructions than the baseline plus the
//! tolerance (3%, and at least the noise floor of 100 instructions) fails
//! the gate, and so does a benchmark that was added or removed without
//! updating the baseline. Improvements beyond the
//! tolerance pass with a note to update the baseline, so it stays tight.
//!
//! It then runs `micro-alloc` and `micro-mem` ([`ALLOC_BENCHES`], no
//! Valgrind) with a counting allocator: `micro-alloc` counts the heap
//! allocations of the receive path, `micro-mem` the allocations and bytes
//! a filled cache keeps live. Those counts are exact, so any additional
//! allocation fails the gate; the bytes fail beyond the same percentage
//! tolerance.
//!
//! Instruction counts are deterministic for a given binary up to the
//! randomly seeded hash maps (the cache benchmarks vary by up to about 50
//! instructions between runs, hence the noise floor), but they
//! depend on the compiler and, through the C library's allocator and
//! `memcpy`, on the system. The baseline therefore records the environment
//! it was measured in (Rust, Valgrind and C library versions) and the gate
//! warns when the current one differs. CI runs the gate in that
//! environment.
//!
//! `cargo xtask bench-gate --update` measures and rewrites the baseline.
//! Every run also writes its counts, in the baseline's format, to
//! `target/bench-gate/current.json`.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

/// The committed baseline, relative to the workspace root.
pub(crate) const BASELINE: &str = "benches/micro/baseline.json";

/// Where every run writes its counts, relative to the workspace root.
pub(crate) const CURRENT: &str = "target/bench-gate/current.json";

/// The allowed change of a benchmark's instruction count, in percent.
pub(crate) const TOLERANCE_PERCENT: f64 = 3.0;

/// A regression must also exceed this many instructions: run-to-run noise
/// from randomly seeded hash maps, which matters for the smallest
/// benchmarks (a few thousand instructions).
pub(crate) const NOISE_FLOOR_INSTRUCTIONS: u64 = 100;

/// The instruction-count benchmark targets the gate runs.
const BENCHES: [&str; 5] = [
    "micro-gateway",
    "micro-cache",
    "micro-http",
    "micro-pipeline",
    "micro-store",
];

/// The allocation and memory benchmark targets the gate runs.
const ALLOC_BENCHES: [&str; 2] = ["micro-alloc", "micro-mem"];

/// Instruction counts by benchmark name (`<module path>::<id>`).
pub(crate) type Counts = BTreeMap<String, u64>;

/// The heap use of one allocation benchmark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Allocated {
    /// How many allocations it made.
    pub(crate) count: u64,
    /// Their bytes together.
    pub(crate) bytes: u64,
}

/// Allocation counts by benchmark name (`micro_alloc::<group>::<id>`,
/// `micro_mem::<group>::<id>`).
pub(crate) type Allocations = BTreeMap<String, Allocated>;

/// A baseline file: counts and where they were measured.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Baseline {
    /// The allowed change, in percent.
    pub(crate) tolerance_percent: f64,
    /// The smallest increase, in instructions, that counts as a regression.
    pub(crate) noise_floor_instructions: u64,
    /// Tool versions, by name (`rustc`, `valgrind`, `libc`).
    pub(crate) environment: BTreeMap<String, String>,
    /// The instruction count of every benchmark.
    pub(crate) instructions: Counts,
    /// The heap use of every allocation benchmark.
    pub(crate) allocations: Allocations,
}

impl Baseline {
    /// Reads a baseline from its JSON text.
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        let value: Value =
            serde_json::from_str(text).map_err(|e| format!("the baseline is not JSON: {e}"))?;
        let tolerance_percent = value["tolerance_percent"]
            .as_f64()
            .ok_or("the baseline has no `tolerance_percent`")?;
        let noise_floor_instructions = value["noise_floor_instructions"]
            .as_u64()
            .ok_or("the baseline has no `noise_floor_instructions`")?;
        let environment = value["environment"]
            .as_object()
            .ok_or("the baseline has no `environment`")?
            .iter()
            .map(|(name, version)| (name.clone(), version.as_str().unwrap_or("").to_owned()))
            .collect();
        let instructions = value["instructions"]
            .as_object()
            .ok_or("the baseline has no `instructions`")?
            .iter()
            .map(|(name, count)| {
                count
                    .as_u64()
                    .map(|count| (name.clone(), count))
                    .ok_or_else(|| format!("the baseline count of `{name}` is not a number"))
            })
            .collect::<Result<_, _>>()?;
        // Older baselines have no allocation counts: every allocation
        // benchmark then shows up as missing from the baseline.
        let allocations = match value.get("allocations") {
            None => Allocations::new(),
            Some(section) => section
                .as_object()
                .ok_or("the baseline's `allocations` is not an object")?
                .iter()
                .map(|(name, entry)| {
                    allocated(entry)
                        .map(|counts| (name.clone(), counts))
                        .ok_or_else(|| {
                            format!("the baseline allocations of `{name}` need `count` and `bytes`")
                        })
                })
                .collect::<Result<_, _>>()?,
        };
        Ok(Self {
            tolerance_percent,
            noise_floor_instructions,
            environment,
            instructions,
            allocations,
        })
    }

    /// The baseline as pretty JSON with sorted keys, ending in a newline.
    pub(crate) fn to_json(&self) -> String {
        let allocations: BTreeMap<&String, Value> = self
            .allocations
            .iter()
            .map(|(name, used)| (name, json!({"count": used.count, "bytes": used.bytes})))
            .collect();
        let value = json!({
            "about": "Instruction counts (Callgrind `Ir`) of the micro-gateway, \
                      micro-cache, micro-http, micro-pipeline and micro-store benchmarks, and heap \
                      allocations of the micro-alloc and micro-mem benchmarks. Checked by `cargo xtask bench-gate`; \
                      rewritten by `cargo xtask bench-gate --update`.",
            "tolerance_percent": self.tolerance_percent,
            "noise_floor_instructions": self.noise_floor_instructions,
            "environment": self.environment,
            "instructions": self.instructions,
            "allocations": allocations,
        });
        let mut text = serde_json::to_string_pretty(&value).unwrap_or_default();
        text.push('\n');
        text
    }
}

/// Reads `count` and `bytes` from a JSON object.
fn allocated(entry: &Value) -> Option<Allocated> {
    Some(Allocated {
        count: entry["count"].as_u64()?,
        bytes: entry["bytes"].as_u64()?,
    })
}

/// Reads the output of `micro-alloc` and `micro-mem`: one JSON object per
/// line and benchmark, with `name`, `allocations` and `bytes` (other
/// fields, such as derived per-entry sizes, are ignored).
pub(crate) fn parse_alloc_output(output: &str) -> Result<Allocations, String> {
    let mut allocations = Allocations::new();
    for line in output.lines().filter(|line| line.starts_with('{')) {
        let entry: Value = serde_json::from_str(line)
            .map_err(|e| format!("an allocation benchmark printed a line that is not JSON: {e}"))?;
        let name = entry["name"]
            .as_str()
            .ok_or("an allocation benchmark has no `name`")?;
        let used = Allocated {
            count: entry["allocations"]
                .as_u64()
                .ok_or_else(|| format!("`{name}` has no allocation count"))?,
            bytes: entry["bytes"]
                .as_u64()
                .ok_or_else(|| format!("`{name}` has no byte count"))?,
        };
        if allocations.insert(name.to_owned(), used).is_some() {
            return Err(format!("`{name}` was reported twice"));
        }
    }
    if allocations.is_empty() {
        return Err("the allocation benchmarks reported nothing".to_owned());
    }
    Ok(allocations)
}

/// Reads the instruction counts from gungraun's `--output-format=json`
/// output: one JSON object per line and benchmark.
pub(crate) fn parse_runner_output(output: &str) -> Result<Counts, String> {
    let mut counts = Counts::new();
    for line in output.lines().filter(|line| line.starts_with('{')) {
        let summary: Value = serde_json::from_str(line)
            .map_err(|e| format!("gungraun printed a line that is not JSON: {e}"))?;
        let module = summary["module_path"]
            .as_str()
            .ok_or("a benchmark summary has no `module_path`")?;
        let name = match summary["id"].as_str() {
            Some(id) => format!("{module}::{id}"),
            None => module.to_owned(),
        };
        let count = summary["profiles"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|profile| profile["tool"].as_str() == Some("Callgrind"))
            .and_then(|profile| profile["data"]["total"]["metrics"]["Ir"]["values"]["new"].as_u64())
            .ok_or_else(|| format!("`{name}` has no Callgrind instruction count"))?;
        if counts.insert(name.clone(), count).is_some() {
            return Err(format!("`{name}` was reported twice"));
        }
    }
    if counts.is_empty() {
        return Err("gungraun reported no benchmarks".to_owned());
    }
    Ok(counts)
}

/// The outcome of comparing counts with a baseline.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Comparison {
    /// One line per benchmark, for the report.
    pub(crate) lines: Vec<String>,
    /// What fails the gate.
    pub(crate) violations: Vec<String>,
    /// Benchmarks that improved beyond the tolerance.
    pub(crate) improved: usize,
}

/// Compares `current` with `baseline`; every regression beyond the
/// tolerance and the noise floor, and every benchmark missing on either
/// side, is a violation.
pub(crate) fn compare(baseline: &Baseline, current: &Counts) -> Comparison {
    let tolerance = baseline.tolerance_percent;
    let floor = baseline.noise_floor_instructions;
    let mut comparison = Comparison::default();
    for (name, &old) in &baseline.instructions {
        let Some(&new) = current.get(name) else {
            comparison.violations.push(format!(
                "`{name}` is in the baseline but was not run; if it was removed or \
                 renamed, run `cargo xtask bench-gate --update`"
            ));
            continue;
        };
        let change = percent_change(old, new);
        let verdict = if change > tolerance && new.saturating_sub(old) > floor {
            comparison.violations.push(format!(
                "`{name}` regressed by {change:+.2}% ({old} -> {new} instructions, \
                 tolerance {tolerance}%)"
            ));
            "REGRESSED"
        } else if change < -tolerance {
            comparison.improved += 1;
            "improved"
        } else {
            "ok"
        };
        comparison.lines.push(format!(
            "{verdict:>9}  {change:>+8.2}%  {old:>12} -> {new:>12}  {name}"
        ));
    }
    for name in current.keys() {
        if !baseline.instructions.contains_key(name) {
            comparison.violations.push(format!(
                "`{name}` is not in the baseline; run `cargo xtask bench-gate --update` \
                 and commit the baseline"
            ));
        }
    }
    comparison
}

/// Compares the allocation benchmarks of `current` with `baseline` and adds
/// the result to `comparison`: one more allocation than the baseline fails,
/// and so do bytes beyond the tolerance; a missing benchmark on either side
/// fails as for instruction counts. Fewer allocations, or bytes below the
/// tolerance, count as improved.
pub(crate) fn compare_allocations(
    baseline: &Baseline,
    current: &Allocations,
    comparison: &mut Comparison,
) {
    let tolerance = baseline.tolerance_percent;
    for (name, old) in &baseline.allocations {
        let Some(new) = current.get(name) else {
            comparison.violations.push(format!(
                "`{name}` is in the baseline but was not run; if it was removed or \
                 renamed, run `cargo xtask bench-gate --update`"
            ));
            continue;
        };
        let bytes_change = percent_change(old.bytes, new.bytes);
        let mut verdict = "ok";
        if new.count > old.count {
            comparison.violations.push(format!(
                "`{name}` allocates more often: {} -> {} allocations",
                old.count, new.count
            ));
            verdict = "REGRESSED";
        }
        if bytes_change > tolerance {
            comparison.violations.push(format!(
                "`{name}` allocates {bytes_change:+.2}% more bytes ({} -> {}, tolerance \
                 {tolerance}%)",
                old.bytes, new.bytes
            ));
            verdict = "REGRESSED";
        }
        if verdict == "ok" && (new.count < old.count || bytes_change < -tolerance) {
            comparison.improved += 1;
            verdict = "improved";
        }
        comparison.lines.push(format!(
            "{verdict:>9}  {:>5} -> {:>5} allocations, {:>8} -> {:>8} bytes  {name}",
            old.count, new.count, old.bytes, new.bytes
        ));
    }
    for name in current.keys() {
        if !baseline.allocations.contains_key(name) {
            comparison.violations.push(format!(
                "`{name}` is not in the baseline; run `cargo xtask bench-gate --update` \
                 and commit the baseline"
            ));
        }
    }
}

/// The change from `old` to `new` in percent (an `old` of zero counts any
/// increase as 100%).
fn percent_change(old: u64, new: u64) -> f64 {
    if old == 0 {
        return if new == 0 { 0.0 } else { 100.0 };
    }
    // Instruction counts stay far below 2^52, so the conversion is exact.
    #[allow(clippy::cast_precision_loss)]
    let (old, new) = (old as f64, new as f64);
    (new - old) / old * 100.0
}

/// The versions of the tools the counts depend on.
fn environment() -> BTreeMap<String, String> {
    let first_line = |program: &str, args: &[&str]| {
        Command::new(program)
            .args(args)
            .output()
            .ok()
            .map(|output| {
                // `ldd --version` prints to stdout, some tools to stderr.
                let text = if output.stdout.is_empty() {
                    output.stderr
                } else {
                    output.stdout
                };
                String::from_utf8_lossy(&text)
                    .lines()
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_owned()
            })
            .unwrap_or_else(|| "unknown".to_owned())
    };
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    BTreeMap::from([
        ("rustc".to_owned(), first_line(&rustc, &["--version"])),
        (
            "valgrind".to_owned(),
            first_line("valgrind", &["--version"]),
        ),
        ("libc".to_owned(), first_line("ldd", &["--version"])),
    ])
}

/// Runs the bench targets `benches` (with `args` for them) and returns
/// their standard output.
fn run_benches(
    cargo: &str,
    root: &Path,
    benches: &[&str],
    args: &[&str],
) -> Result<String, String> {
    let mut command = Command::new(cargo);
    command
        .current_dir(root)
        .args(["bench", "--package", "rda-bench"]);
    for bench in benches {
        command.args(["--bench", bench]);
    }
    let output = command
        .arg("--")
        .args(args)
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("failed to run `cargo bench`: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "`cargo bench` failed ({}); the gate needs Valgrind and `gungraun-runner` \
             of the same version as the `gungraun` crate (see benches/README.md)",
            output.status
        ));
    }
    String::from_utf8(output.stdout).map_err(|_| "`cargo bench` printed invalid UTF-8".to_owned())
}

/// Runs the gate: measures, writes [`CURRENT`], then rewrites the baseline
/// (`update`) or compares against it.
pub(crate) fn run(cargo: &str, root: &Path, update: bool) -> Result<Vec<String>, String> {
    if !cfg!(target_os = "linux") {
        return Err("the bench gate runs on Linux only (Valgrind); on Windows, use WSL".to_owned());
    }
    let counts = parse_runner_output(&run_benches(
        cargo,
        root,
        &BENCHES,
        &["--output-format=json"],
    )?)?;
    let allocations = parse_alloc_output(&run_benches(cargo, root, &ALLOC_BENCHES, &[])?)?;
    let measured = Baseline {
        tolerance_percent: TOLERANCE_PERCENT,
        noise_floor_instructions: NOISE_FLOOR_INSTRUCTIONS,
        environment: environment(),
        instructions: counts,
        allocations,
    };
    let write = |relative: &str, baseline: &Baseline| {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        }
        std::fs::write(&path, baseline.to_json())
            .map_err(|e| format!("failed to write {}: {e}", path.display()))
    };
    write(CURRENT, &measured)?;
    if update {
        write(BASELINE, &measured)?;
        println!(
            "wrote {} instruction counts and {} allocation counts to {BASELINE}",
            measured.instructions.len(),
            measured.allocations.len()
        );
        return Ok(Vec::new());
    }

    let path = root.join(BASELINE);
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let baseline = Baseline::parse(&text)?;
    for (tool, version) in &baseline.environment {
        let current = measured
            .environment
            .get(tool)
            .map_or("unknown", String::as_str);
        if current != version {
            eprintln!(
                "warning: the baseline was measured with {tool} `{version}`, this run uses \
                 `{current}`; counts may differ for that reason alone"
            );
        }
    }
    let mut comparison = compare(&baseline, &measured.instructions);
    println!("  verdict    change      baseline ->      current  benchmark");
    for line in &comparison.lines {
        println!("{line}");
    }
    let instruction_lines = comparison.lines.len();
    compare_allocations(&baseline, &measured.allocations, &mut comparison);
    println!("  verdict  allocations (baseline -> current)  benchmark");
    for line in &comparison.lines[instruction_lines..] {
        println!("{line}");
    }
    if comparison.improved > 0 && comparison.violations.is_empty() {
        println!(
            "{} benchmark(s) improved by more than {}%: run `cargo xtask bench-gate --update` \
             and commit the baseline to keep the gate tight",
            comparison.improved, baseline.tolerance_percent
        );
    }
    Ok(comparison.violations)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(module: &str, id: &str, ir: u64) -> String {
        json!({
            "module_path": module,
            "id": id,
            "profiles": [{
                "tool": "Callgrind",
                "data": {"total": {"metrics": {"Ir": {"values": {"new": ir, "old": null}}}}},
            }],
        })
        .to_string()
    }

    fn baseline(counts: &[(&str, u64)]) -> Baseline {
        Baseline {
            tolerance_percent: 3.0,
            noise_floor_instructions: 20,
            environment: BTreeMap::from([("rustc".to_owned(), "rustc 1.95.0".to_owned())]),
            instructions: counts.iter().map(|&(n, c)| (n.to_owned(), c)).collect(),
            allocations: Allocations::new(),
        }
    }

    fn used(count: u64, bytes: u64) -> Allocated {
        Allocated { count, bytes }
    }

    #[test]
    fn runner_output_is_read_by_module_path_and_id() {
        let output = format!(
            "{}\nnot json, ignored\n{}\n",
            summary("micro_cache::cache::member", "insert", 4569),
            summary("micro_gateway::gateway::parse", "message_create", 187_535),
        );
        let counts = parse_runner_output(&output).unwrap();
        assert_eq!(counts["micro_cache::cache::member::insert"], 4569);
        assert_eq!(
            counts["micro_gateway::gateway::parse::message_create"],
            187_535
        );
        assert!(parse_runner_output("").is_err());
        let twice = format!("{}\n{}", summary("a", "b", 1), summary("a", "b", 2));
        assert!(parse_runner_output(&twice).is_err());
    }

    #[test]
    fn regressions_beyond_the_tolerance_fail() {
        let baseline = baseline(&[("steady", 1000), ("slower", 1000), ("faster", 1000)]);
        let current: Counts = [("steady", 1029), ("slower", 1031), ("faster", 900)]
            .into_iter()
            .map(|(n, c)| (n.to_owned(), c))
            .collect();
        let comparison = compare(&baseline, &current);
        assert_eq!(comparison.violations.len(), 1, "{comparison:?}");
        assert!(comparison.violations[0].contains("`slower` regressed by +3.10%"));
        assert_eq!(comparison.improved, 1);
        assert_eq!(comparison.lines.len(), 3);
    }

    #[test]
    fn small_increases_below_the_noise_floor_pass() {
        // +5%, but only 15 instructions (floor 20).
        let baseline = baseline(&[("tiny", 300)]);
        let current: Counts = [("tiny".to_owned(), 315)].into();
        assert!(compare(&baseline, &current).violations.is_empty());
        let current: Counts = [("tiny".to_owned(), 321)].into();
        assert_eq!(compare(&baseline, &current).violations.len(), 1);
    }

    #[test]
    fn added_and_removed_benchmarks_fail() {
        let baseline = baseline(&[("old", 10)]);
        let current: Counts = [("new".to_owned(), 10)].into();
        let comparison = compare(&baseline, &current);
        assert_eq!(comparison.violations.len(), 2, "{comparison:?}");
        assert!(comparison.violations[0].contains("`old` is in the baseline"));
        assert!(comparison.violations[1].contains("`new` is not in the baseline"));
    }

    #[test]
    fn baselines_round_trip_through_json() {
        let baseline = baseline(&[("b", 2), ("a", 1)]);
        let text = baseline.to_json();
        assert!(text.ends_with('\n'));
        assert!(
            text.find("\"a\"").unwrap() < text.find("\"b\"").unwrap(),
            "sorted"
        );
        assert_eq!(Baseline::parse(&text).unwrap(), baseline);
        assert!(Baseline::parse("{}").is_err());
    }

    #[test]
    fn alloc_output_is_read_by_name() {
        let output = "{\"name\":\"micro_alloc::member::insert\",\"allocations\":3,\"bytes\":96}\n\
                      ignored\n";
        let allocations = parse_alloc_output(output).unwrap();
        assert_eq!(allocations["micro_alloc::member::insert"], used(3, 96));
        assert!(parse_alloc_output("").is_err());
        assert!(parse_alloc_output("{\"name\":\"a\",\"allocations\":1}").is_err());
    }

    #[test]
    fn one_more_allocation_fails() {
        let mut baseline = baseline(&[]);
        baseline.allocations = [
            ("steady", used(8, 1000)),
            ("more", used(8, 1000)),
            ("bigger", used(8, 1000)),
            ("fewer", used(8, 1000)),
            ("gone", used(1, 10)),
        ]
        .into_iter()
        .map(|(n, u)| (n.to_owned(), u))
        .collect();
        let current: Allocations = [
            ("steady", used(8, 1030)),
            ("more", used(9, 1000)),
            ("bigger", used(8, 1031)),
            ("fewer", used(7, 990)),
            ("new", used(1, 10)),
        ]
        .into_iter()
        .map(|(n, u)| (n.to_owned(), u))
        .collect();
        let mut comparison = Comparison::default();
        compare_allocations(&baseline, &current, &mut comparison);
        let violations = comparison.violations.join("\n");
        assert_eq!(comparison.violations.len(), 4, "{violations}");
        assert!(violations.contains("`more` allocates more often: 8 -> 9"));
        assert!(violations.contains("`bigger` allocates +3.10% more bytes"));
        assert!(violations.contains("`gone` is in the baseline"));
        assert!(violations.contains("`new` is not in the baseline"));
        assert_eq!(comparison.improved, 1);
        assert_eq!(comparison.lines.len(), 4);
    }

    #[test]
    fn baselines_without_allocations_still_parse() {
        let mut with = baseline(&[("a", 1)]);
        with.allocations
            .insert("micro_alloc::x".to_owned(), used(2, 64));
        assert_eq!(Baseline::parse(&with.to_json()).unwrap(), with);
        let without = baseline(&[("a", 1)]);
        let text = without.to_json().replace(",\n  \"allocations\": {}", "");
        assert!(!text.contains("\"allocations\""), "{text}");
        assert_eq!(Baseline::parse(&text).unwrap(), without);
    }

    #[test]
    fn changes_are_relative_to_the_baseline() {
        assert!((percent_change(200, 206) - 3.0).abs() < 1e-9);
        assert!((percent_change(200, 100) + 50.0).abs() < 1e-9);
        assert!(percent_change(0, 0).abs() < 1e-9);
        assert!((percent_change(0, 5) - 100.0).abs() < 1e-9);
    }
}
