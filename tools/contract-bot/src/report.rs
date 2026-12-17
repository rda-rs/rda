//! The report: what each walk found, aggregated over a run, written as JSON
//! for machines and Markdown for people.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use rda_base::time::Wall;
use rda_model::timestamp::Timestamp;
use serde::Serialize;

use crate::drift::{Drift, DriftTally};
use crate::known::{KnownFields, baseline_line};
use crate::recorder::{BucketSnapshot, bucket_changes};
use crate::unknown::{UNTRACEABLE_TYPES, UnknownField, UnknownFieldTally};

/// How many failures the report keeps; older ones are dropped.
const FAILURE_HISTORY: usize = 50;

/// How one check ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// It did what it should.
    Pass,
    /// It failed: an error, a wrong answer or a missing event.
    Fail,
    /// It did not run because a check it needs failed.
    Skip,
}

/// The result of one check in one walk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CheckResult {
    /// The check's name, such as `rest.message.create`.
    pub name: String,
    /// How it ended.
    pub outcome: Outcome,
    /// How long it took, in milliseconds.
    pub latency_ms: u64,
    /// Why it failed or was skipped.
    pub error: Option<String>,
    /// Drift found in what Discord sent.
    pub drift: Vec<Drift>,
    /// Unknown fields in the REST responses of the check's requests,
    /// de-duplicated per response. A warning: they do not fail the check.
    pub unknown_fields: Vec<UnknownField>,
}

/// One walk over the checks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WalkReport {
    /// The walk's number in the run, from 1.
    pub index: u64,
    /// When it started (RFC 3339).
    pub started: String,
    /// How long it took, in milliseconds.
    pub duration_ms: u64,
    /// The checks in the order they ran.
    pub checks: Vec<CheckResult>,
    /// The rate limit buckets seen in this walk.
    pub buckets: BucketSnapshot,
}

impl WalkReport {
    /// Whether every check passed.
    pub fn passed(&self) -> bool {
        self.checks
            .iter()
            .all(|check| check.outcome == Outcome::Pass)
    }
}

/// Statistics of one check over a run.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct CheckStats {
    /// Walks where it passed.
    pub passed: u64,
    /// Walks where it failed.
    pub failed: u64,
    /// Walks where it was skipped.
    pub skipped: u64,
    /// The fastest run that did not skip, in milliseconds.
    pub min_ms: u64,
    /// The slowest run that did not skip, in milliseconds.
    pub max_ms: u64,
    /// The mean over runs that did not skip, in milliseconds.
    pub mean_ms: u64,
    #[serde(skip)]
    total_ms: u64,
}

/// A failure kept in the history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Failure {
    /// The walk it happened in.
    pub walk: u64,
    /// The check.
    pub check: String,
    /// What went wrong.
    pub error: String,
}

/// A distinct drift with its count.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DriftEntry {
    /// The drift, with the source of its first sighting.
    #[serde(flatten)]
    pub drift: Drift,
    /// How many times it was seen.
    pub count: u64,
}

/// A distinct unknown field with its count.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UnknownFieldEntry {
    /// The field, with the source of its first sighting.
    #[serde(flatten)]
    pub field: UnknownField,
    /// In how many responses it was seen.
    pub count: u64,
}

/// The report of a run: one walk for `run-once`, many for `canary`.
///
/// A run passes when every walk passed and nothing drifted. Unknown fields
/// ([`Report::unknown_fields`]) are warnings and never fail a run, so they
/// do not change the exit code; neither do unknown fields listed in the
/// known-fields baseline ([`Report::known_drift`]).
#[derive(Clone, Debug, Serialize)]
pub struct Report {
    /// The contract bot's version (the workspace version).
    pub version: &'static str,
    /// `run-once` or `canary`.
    pub mode: String,
    /// Whether unknown object keys are reported as drift (the
    /// `retain-unknown` feature). Without it they are listed in
    /// [`Report::unknown_fields`] instead, for REST responses only.
    pub unknown_fields_detected: bool,
    /// When the run started (RFC 3339).
    pub started: String,
    /// When the report was last updated (RFC 3339).
    pub updated: String,
    /// Walks done.
    pub walks: u64,
    /// Walks with at least one check that did not pass.
    pub failed_walks: u64,
    /// Per-check statistics, by name.
    pub checks: BTreeMap<String, CheckStats>,
    /// Distinct drift over the run that fails it.
    pub drift: Vec<DriftEntry>,
    /// Distinct unknown fields over the run that the known-fields baseline
    /// lists: information, not a failure.
    pub known_drift: Vec<DriftEntry>,
    /// Distinct unknown fields in REST responses over the run, by type and
    /// path: a warning that does not fail the run.
    pub unknown_fields: Vec<UnknownFieldEntry>,
    /// Rate limit buckets per route template over the run.
    pub buckets: BucketSnapshot,
    /// Bucket changes between walks (merges and splits).
    pub bucket_changes: Vec<String>,
    /// The most recent failures, oldest first.
    pub failures: Vec<Failure>,
    /// What this run cannot see; read before trusting a clean report.
    pub limits: Vec<String>,
    /// The latest walk in full.
    pub last_walk: Option<WalkReport>,
    #[serde(skip)]
    tally: DriftTally,
    #[serde(skip)]
    known_tally: DriftTally,
    #[serde(skip)]
    known: KnownFields,
    #[serde(skip)]
    unknown_tally: UnknownFieldTally,
    #[serde(skip)]
    previous_buckets: Option<BucketSnapshot>,
}

/// The distinct entries of `tally` with their counts.
fn entries(tally: &DriftTally) -> Vec<DriftEntry> {
    tally
        .entries()
        .map(|(drift, count)| DriftEntry {
            drift: drift.clone(),
            count,
        })
        .collect()
}

/// An RFC 3339 rendering of `wall`.
pub fn format_wall(wall: Wall) -> String {
    Timestamp::from_wall(wall).map_or_else(|| wall.as_unix_millis().to_string(), |t| t.to_string())
}

impl Report {
    /// An empty report for a run in `mode` that started at `started`,
    /// with the shipped known-fields baseline
    /// ([`KnownFields::builtin`]).
    pub fn new(mode: &str, started: Wall) -> Self {
        Self::with_known_fields(mode, started, KnownFields::builtin())
    }

    /// An empty report like [`Report::new`] that accepts the unknown fields
    /// in `known` instead of the shipped baseline.
    pub fn with_known_fields(mode: &str, started: Wall, known: KnownFields) -> Self {
        let unknown_fields_detected = cfg!(feature = "retain-unknown");
        let mut limits = vec![
            "Missing optional fields are not detected: they parse as absent.".to_owned(),
            "Gateway dispatches that fail to parse are dropped by RDA and not seen here."
                .to_owned(),
            "Resuming is checked across a restart only (`gateway.resume`, once per run): \
             RDA has no public way to force a reconnect within a running client."
                .to_owned(),
        ];
        if unknown_fields_detected {
            limits.insert(
                0,
                "Unknown fields are reported as drift; the `unknown_fields` list stays empty \
                 because the model keeps those keys."
                    .to_owned(),
            );
        } else {
            limits.insert(
                0,
                "Unknown fields are listed for REST responses only (a warning), not for \
                 gateway dispatches: build with `--features retain-unknown` to report them \
                 as drift everywhere."
                    .to_owned(),
            );
            limits.insert(
                1,
                format!(
                    "Unknown fields inside union types are not listed: {}.",
                    UNTRACEABLE_TYPES.join(", ")
                ),
            );
        }
        Self {
            version: env!("CARGO_PKG_VERSION"),
            mode: mode.to_owned(),
            unknown_fields_detected,
            started: format_wall(started),
            updated: format_wall(started),
            walks: 0,
            failed_walks: 0,
            checks: BTreeMap::new(),
            drift: Vec::new(),
            known_drift: Vec::new(),
            unknown_fields: Vec::new(),
            buckets: BucketSnapshot::new(),
            bucket_changes: Vec::new(),
            failures: Vec::new(),
            limits,
            last_walk: None,
            tally: DriftTally::default(),
            known_tally: DriftTally::default(),
            known,
            unknown_tally: UnknownFieldTally::default(),
            previous_buckets: None,
        }
    }

    /// Adds a finished walk, at `now`.
    pub fn record(&mut self, walk: WalkReport, now: Wall) {
        self.walks += 1;
        if !walk.passed() {
            self.failed_walks += 1;
        }
        for check in &walk.checks {
            let stats = self.checks.entry(check.name.clone()).or_default();
            match check.outcome {
                Outcome::Pass => stats.passed += 1,
                Outcome::Fail => stats.failed += 1,
                Outcome::Skip => stats.skipped += 1,
            }
            if check.outcome != Outcome::Skip {
                let runs = stats.passed + stats.failed;
                stats.min_ms = if runs == 1 {
                    check.latency_ms
                } else {
                    stats.min_ms.min(check.latency_ms)
                };
                stats.max_ms = stats.max_ms.max(check.latency_ms);
                stats.total_ms += check.latency_ms;
                stats.mean_ms = stats.total_ms / runs;
            }
            if check.outcome != Outcome::Pass {
                self.failures.push(Failure {
                    walk: walk.index,
                    check: check.name.clone(),
                    error: check.error.clone().unwrap_or_default(),
                });
            }
            for drift in &check.drift {
                if self.known.covers(drift) {
                    self.known_tally.add(drift);
                } else {
                    self.tally.add(drift);
                }
            }
            for field in &check.unknown_fields {
                self.unknown_tally.add(field);
            }
        }
        let overflow = self.failures.len().saturating_sub(FAILURE_HISTORY);
        self.failures.drain(..overflow);
        self.drift = entries(&self.tally);
        self.known_drift = entries(&self.known_tally);
        self.unknown_fields = self
            .unknown_tally
            .entries()
            .map(|(field, count)| UnknownFieldEntry {
                field: field.clone(),
                count,
            })
            .collect();
        if let Some(previous) = &self.previous_buckets {
            for change in bucket_changes(previous, &walk.buckets) {
                let line = format!("walk {}: {change}", walk.index);
                self.bucket_changes.push(line);
            }
        }
        for (route, entry) in &walk.buckets {
            let total = self.buckets.entry(route.clone()).or_default();
            total.requests += entry.requests;
            for bucket in &entry.buckets {
                if !total.buckets.contains(bucket) {
                    total.buckets.push(bucket.clone());
                }
            }
        }
        self.previous_buckets = Some(walk.buckets.clone());
        self.updated = format_wall(now);
        self.last_walk = Some(walk);
    }

    /// The known-fields baseline this report accepts.
    pub fn known_fields(&self) -> &KnownFields {
        &self.known
    }

    /// Whether the run is clean: every walk passed and nothing drifted.
    /// Unknown fields are not counted: they are warnings.
    pub fn passed(&self) -> bool {
        self.walks > 0 && self.failed_walks == 0 && self.tally.is_empty()
    }

    /// The report as pretty JSON, redacted.
    pub fn to_json(&self, redactor: &Redactor) -> String {
        let json = serde_json::to_string_pretty(self).unwrap_or_else(|error| {
            format!("{{\"error\": \"the report did not serialize: {error}\"}}")
        });
        redactor.redact(&json)
    }

    /// The report as a Markdown summary, redacted.
    pub fn to_markdown(&self, redactor: &Redactor) -> String {
        let mut out = String::new();
        let verdict = if self.passed() { "PASS" } else { "FAIL" };
        let _ = writeln!(out, "# RDA contract report: {verdict}\n");
        let _ = writeln!(out, "- Mode: {}", self.mode);
        let _ = writeln!(out, "- Version: {}", self.version);
        let _ = writeln!(out, "- Started: {}", self.started);
        let _ = writeln!(out, "- Updated: {}", self.updated);
        let _ = writeln!(
            out,
            "- Walks: {} ({} failed)",
            self.walks, self.failed_walks
        );
        let _ = writeln!(
            out,
            "- Unknown fields: {}\n",
            if self.unknown_fields_detected {
                "reported as drift"
            } else {
                "listed as warnings (REST responses)"
            }
        );

        let _ = writeln!(out, "## Checks\n");
        let _ = writeln!(
            out,
            "| Check | Pass | Fail | Skip | Min ms | Mean ms | Max ms |"
        );
        let _ = writeln!(out, "|---|---:|---:|---:|---:|---:|---:|");
        for (name, stats) in &self.checks {
            let _ = writeln!(
                out,
                "| `{name}` | {} | {} | {} | {} | {} | {} |",
                stats.passed,
                stats.failed,
                stats.skipped,
                stats.min_ms,
                stats.mean_ms,
                stats.max_ms
            );
        }

        let _ = writeln!(out, "\n## Drift\n");
        if self.drift.is_empty() {
            let _ = writeln!(out, "None.");
        } else {
            let _ = writeln!(
                out,
                "| Kind | Type | Path | Name | Detail | Seen | First source |"
            );
            let _ = writeln!(out, "|---|---|---|---|---|---:|---|");
            for entry in &self.drift {
                let drift = &entry.drift;
                let _ = writeln!(
                    out,
                    "| {} | `{}` | `{}` | `{}` | {} | {} | {} |",
                    drift.kind,
                    drift.type_name,
                    drift.path,
                    drift.name,
                    cell(&drift.detail),
                    entry.count,
                    cell(&drift.source)
                );
            }
            let lines: BTreeSet<String> = self
                .drift
                .iter()
                .filter(|entry| entry.drift.kind == crate::drift::DriftKind::UnknownField)
                .map(|entry| baseline_line(&entry.drift))
                .collect();
            if !lines.is_empty() {
                let _ = writeln!(
                    out,
                    "\nIf these fields are undocumented, accept them by adding these lines \
                     to `tools/contract-bot/known-fields.txt`; if Discord documents them, add \
                     them to the model instead:\n\n```"
                );
                for line in lines {
                    let _ = writeln!(out, "{line}");
                }
                let _ = writeln!(out, "```");
            }
        }

        let _ = writeln!(out, "\n## Known fields\n");
        let _ = writeln!(
            out,
            "Unknown fields listed in `known-fields.txt`: seen before and accepted, \
             information only.\n"
        );
        if self.known_drift.is_empty() {
            let _ = writeln!(out, "None.");
        } else {
            let _ = writeln!(out, "| Type | Name | Seen | First source |");
            let _ = writeln!(out, "|---|---|---:|---|");
            for entry in &self.known_drift {
                let drift = &entry.drift;
                let _ = writeln!(
                    out,
                    "| `{}` | `{}` | {} | {} |",
                    drift.type_name,
                    drift.name,
                    entry.count,
                    cell(&drift.source)
                );
            }
        }

        let _ = writeln!(out, "\n## Unknown fields\n");
        let _ = writeln!(
            out,
            "Fields Discord sent that RDA's models do not know. A warning: they do not \
             fail the run.\n"
        );
        if self.unknown_fields.is_empty() {
            let _ = writeln!(out, "None.");
        } else {
            let _ = writeln!(out, "| Type | Path | Seen | First source |");
            let _ = writeln!(out, "|---|---|---:|---|");
            for entry in &self.unknown_fields {
                let field = &entry.field;
                let _ = writeln!(
                    out,
                    "| `{}` | `{}` | {} | {} |",
                    field.type_name,
                    field.path,
                    entry.count,
                    cell(&field.source)
                );
            }
        }

        let _ = writeln!(out, "\n## Rate limit buckets\n");
        if self.buckets.is_empty() {
            let _ = writeln!(out, "None recorded.");
        } else {
            let _ = writeln!(out, "| Route | Bucket | Requests |");
            let _ = writeln!(out, "|---|---|---:|");
            for (route, entry) in &self.buckets {
                let buckets = if entry.buckets.is_empty() {
                    "(none)".to_owned()
                } else {
                    entry.buckets.join(", ")
                };
                let _ = writeln!(out, "| `{route}` | {buckets} | {} |", entry.requests);
            }
        }
        if !self.bucket_changes.is_empty() {
            let _ = writeln!(out, "\nBucket changes:\n");
            for change in &self.bucket_changes {
                let _ = writeln!(out, "- {}", cell(change));
            }
        }

        if !self.failures.is_empty() {
            let _ = writeln!(out, "\n## Recent failures\n");
            for failure in &self.failures {
                let _ = writeln!(
                    out,
                    "- walk {}, `{}`: {}",
                    failure.walk,
                    failure.check,
                    cell(&failure.error)
                );
            }
        }

        let _ = writeln!(out, "\n## Limits\n");
        for limit in &self.limits {
            let _ = writeln!(out, "- {limit}");
        }
        redactor.redact(&out)
    }
}

/// Text made safe for a Markdown table cell.
fn cell(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}

/// Removes what must not leave the machine from report text: IDs that are
/// not the test setup's own, and secrets.
#[derive(Clone, Default)]
pub struct Redactor {
    keep: BTreeSet<u64>,
    secrets: Vec<String>,
}

impl std::fmt::Debug for Redactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Redactor")
            .field("keep", &self.keep)
            .field("secrets", &self.secrets.len())
            .finish()
    }
}

/// The fewest digits a run needs to be treated as an ID. Discord's IDs are
/// snowflakes of 17 to 20 digits today; millisecond timestamps have 13.
const ID_DIGITS: usize = 15;

impl Redactor {
    /// A redactor that keeps nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// Keeps `id` (the test guild, channel, bot user or application).
    pub fn keep(mut self, id: u64) -> Self {
        self.keep.insert(id);
        self
    }

    /// Replaces every occurrence of `secret` with `<secret>`. Empty
    /// strings are ignored.
    pub fn secret(mut self, secret: impl Into<String>) -> Self {
        let secret = secret.into();
        if !secret.is_empty() {
            self.secrets.push(secret);
        }
        self
    }

    /// `text` with secrets and unknown IDs replaced.
    pub fn redact(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for secret in &self.secrets {
            text = text.replace(secret.as_str(), "<secret>");
        }
        let mut out = String::with_capacity(text.len());
        let mut digits = String::new();
        let flush = |digits: &mut String, out: &mut String| {
            let keep = digits.len() < ID_DIGITS
                || digits
                    .parse::<u64>()
                    .is_ok_and(|id| self.keep.contains(&id));
            if keep {
                out.push_str(digits);
            } else {
                out.push_str("<id>");
            }
            digits.clear();
        };
        for c in text.chars() {
            if c.is_ascii_digit() {
                digits.push(c);
            } else {
                if !digits.is_empty() {
                    flush(&mut digits, &mut out);
                }
                out.push(c);
            }
        }
        if !digits.is_empty() {
            flush(&mut digits, &mut out);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drift::DriftKind;
    use crate::recorder::BucketEntry;

    fn check(name: &str, outcome: Outcome, latency_ms: u64) -> CheckResult {
        CheckResult {
            name: name.to_owned(),
            outcome,
            latency_ms,
            error: (outcome != Outcome::Pass).then(|| "it broke".to_owned()),
            drift: Vec::new(),
            unknown_fields: Vec::new(),
        }
    }

    fn walk(index: u64, checks: Vec<CheckResult>, bucket: &str) -> WalkReport {
        let mut buckets = BucketSnapshot::new();
        buckets.insert(
            "GET /users/@me".to_owned(),
            BucketEntry {
                buckets: vec![bucket.to_owned()],
                requests: 1,
            },
        );
        WalkReport {
            index,
            started: format_wall(Wall::from_unix_millis(0)),
            duration_ms: 10,
            checks,
            buckets,
        }
    }

    fn drift(source: &str) -> Drift {
        Drift {
            kind: DriftKind::UnknownField,
            source: source.to_owned(),
            type_name: "User".to_owned(),
            path: String::new(),
            name: "new_field".to_owned(),
            detail: "bool".to_owned(),
        }
    }

    #[test]
    fn a_clean_walk_passes() {
        let mut report = Report::new("run-once", Wall::from_unix_millis(0));
        assert!(!report.passed(), "no walk yet");
        report.record(
            walk(1, vec![check("a", Outcome::Pass, 5)], "x"),
            Wall::from_unix_millis(1),
        );
        assert!(report.passed());
        assert_eq!(report.checks["a"].passed, 1);
        assert_eq!(report.checks["a"].mean_ms, 5);
    }

    #[test]
    fn failures_and_latency_are_aggregated() {
        let mut report = Report::new("canary", Wall::from_unix_millis(0));
        report.record(
            walk(1, vec![check("a", Outcome::Pass, 10)], "x"),
            Wall::from_unix_millis(1),
        );
        report.record(
            walk(
                2,
                vec![check("a", Outcome::Fail, 30), check("b", Outcome::Skip, 0)],
                "x",
            ),
            Wall::from_unix_millis(2),
        );
        let a = &report.checks["a"];
        assert_eq!(
            (a.passed, a.failed, a.min_ms, a.max_ms, a.mean_ms),
            (1, 1, 10, 30, 20)
        );
        assert_eq!(report.checks["b"].skipped, 1);
        assert_eq!(report.failed_walks, 1);
        assert_eq!(report.failures.len(), 2);
        assert_eq!(report.failures[0].walk, 2);
        assert!(!report.passed());
    }

    #[test]
    fn drift_is_aggregated_across_walks_and_fails_the_run() {
        let mut report = Report::new("canary", Wall::from_unix_millis(0));
        for index in 1..=3 {
            let mut result = check("a", Outcome::Pass, 1);
            result.drift.push(drift(&format!("walk {index}")));
            report.record(walk(index, vec![result], "x"), Wall::from_unix_millis(0));
        }
        assert_eq!(report.drift.len(), 1);
        assert_eq!(report.drift[0].count, 3);
        assert_eq!(report.drift[0].drift.source, "walk 1");
        assert!(!report.passed(), "drift fails the run");
    }

    #[test]
    fn known_fields_are_information_and_new_ones_fail() {
        let known = KnownFields::parse("User.clan").unwrap();
        let mut report =
            Report::with_known_fields("canary", Wall::from_unix_millis(0), known.clone());
        let mut seen = drift("walk 1");
        seen.name = "clan".to_owned();
        let mut result = check("a", Outcome::Pass, 1);
        result.drift.push(seen);
        report.record(walk(1, vec![result], "x"), Wall::from_unix_millis(0));
        assert!(report.passed(), "a known field does not fail the run");
        assert!(report.drift.is_empty());
        assert_eq!(report.known_drift.len(), 1);
        assert!(
            report
                .to_markdown(&Redactor::new())
                .contains("| `User` | `clan` | 1 |")
        );

        let mut report = Report::with_known_fields("canary", Wall::from_unix_millis(0), known);
        let mut result = check("a", Outcome::Pass, 1);
        result.drift.push(drift("walk 1"));
        report.record(walk(1, vec![result], "x"), Wall::from_unix_millis(0));
        assert!(!report.passed(), "a new field fails the run");
        let markdown = report.to_markdown(&Redactor::new());
        assert!(markdown.contains("```\nUser.new_field\n```"), "{markdown}");
    }

    #[test]
    fn unknown_fields_are_counted_but_do_not_fail_the_run() {
        let mut report = Report::new("canary", Wall::from_unix_millis(0));
        let field = |source: &str| UnknownField {
            type_name: "Message".to_owned(),
            path: "embeds[].future_field".to_owned(),
            source: source.to_owned(),
        };
        for index in 1..=2 {
            let mut result = check("a", Outcome::Pass, 1);
            result.unknown_fields.push(field(&format!("walk {index}")));
            report.record(walk(index, vec![result], "x"), Wall::from_unix_millis(0));
        }
        assert!(report.passed(), "unknown fields are warnings");
        assert_eq!(report.unknown_fields.len(), 1);
        assert_eq!(report.unknown_fields[0].count, 2);
        assert_eq!(report.unknown_fields[0].field.source, "walk 1");

        let redactor = Redactor::new();
        let value: serde_json::Value =
            serde_json::from_str(&report.to_json(&redactor)).expect("valid JSON");
        let entry = &value["unknown_fields"][0];
        assert_eq!(entry["type"], "Message");
        assert_eq!(entry["path"], "embeds[].future_field");
        assert_eq!(entry["count"], 2);
        let markdown = report.to_markdown(&redactor);
        assert!(markdown.starts_with("# RDA contract report: PASS"));
        assert!(markdown.contains("## Unknown fields"));
        assert!(markdown.contains("| `Message` | `embeds[].future_field` | 2 | walk 1 |"));
    }

    #[test]
    fn bucket_changes_between_walks_are_listed() {
        let mut report = Report::new("canary", Wall::from_unix_millis(0));
        report.record(walk(1, vec![], "x"), Wall::from_unix_millis(0));
        report.record(walk(2, vec![], "y"), Wall::from_unix_millis(0));
        assert_eq!(
            report.bucket_changes,
            ["walk 2: GET /users/@me: bucket x became y"]
        );
        assert_eq!(report.buckets["GET /users/@me"].buckets, ["x", "y"]);
        assert_eq!(report.buckets["GET /users/@me"].requests, 2);
    }

    #[test]
    fn the_failure_history_is_bounded() {
        let mut report = Report::new("canary", Wall::from_unix_millis(0));
        for index in 1..=60 {
            report.record(
                walk(index, vec![check("a", Outcome::Fail, 1)], "x"),
                Wall::from_unix_millis(0),
            );
        }
        assert_eq!(report.failures.len(), FAILURE_HISTORY);
        assert_eq!(report.failures[0].walk, 11);
    }

    #[test]
    fn redaction_keeps_known_ids_and_hides_the_rest() {
        let redactor = Redactor::new()
            .keep(111_111_111_111_111_111)
            .secret("abc.def.ghi");
        let text = "guild 111111111111111111, message 222222222222222222, \
            ms 1700000000000, token abc.def.ghi, tail 333333333333333333";
        assert_eq!(
            redactor.redact(text),
            "guild 111111111111111111, message <id>, ms 1700000000000, token <secret>, tail <id>"
        );
    }

    #[test]
    fn both_outputs_are_redacted_and_valid() {
        let redactor = Redactor::new().secret("top.secret.value");
        let mut report = Report::new("run-once", Wall::from_unix_millis(0));
        let mut result = check("rest.message.create", Outcome::Fail, 3);
        result.error =
            Some("message 999999999999999999 rejected; token top.secret.value | twice".to_owned());
        report.record(walk(1, vec![result], "x"), Wall::from_unix_millis(0));

        let json = report.to_json(&redactor);
        let value: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        assert_eq!(value["walks"], 1);
        assert_eq!(value["mode"], "run-once");
        assert!(!json.contains("999999999999999999") && !json.contains("top.secret.value"));

        let markdown = report.to_markdown(&redactor);
        assert!(markdown.starts_with("# RDA contract report: FAIL"));
        assert!(markdown.contains("`rest.message.create`"));
        assert!(markdown.contains("message <id> rejected; token <secret> \\| twice"));
        assert!(!markdown.contains("top.secret.value"));
    }
}
