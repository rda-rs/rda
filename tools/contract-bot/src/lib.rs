//! The RDA contract bot: checks RDA against the live Discord API from a
//! test guild, and as a canary keeps doing so for as long as it runs.
//!
//! An internal tool, never published. See `README.md` for the setup. The
//! binary reads its secrets from the environment ([`config`]), walks the
//! checks ([`checks`]) with a recording transport ([`recorder`]) and a
//! connected gateway client ([`gateway`]), looks for drift in every value
//! Discord sent ([`drift`]), lists the fields of REST responses the models
//! do not know ([`unknown`]) and writes a JSON and a Markdown report
//! ([`report`]).

pub mod checks;
pub mod config;
pub mod drift;
pub mod gateway;
pub mod known;
pub mod recorder;
pub mod report;
pub mod resume;
pub mod unknown;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rda_base::time::Clock;
use rda_http::client::Http;
use rda_http::transport::Transport;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};

use crate::checks::{Target, Walker};
use crate::config::{Args, Mode, Setup};
use crate::gateway::Session;
use crate::recorder::Recorder;
use crate::report::{Redactor, Report, WalkReport};
use crate::resume::ResumeCheck;

/// What a run ended with.
#[derive(Debug)]
pub struct RunOutcome {
    /// Whether every walk passed and nothing drifted. Unknown fields are
    /// warnings and do not count.
    pub passed: bool,
    /// The final report.
    pub report: Report,
}

/// Options of [`run`] that tests change.
#[derive(Clone, Debug)]
pub struct RunOptions {
    /// The REST base URL; Discord's by default.
    pub base_url: Option<String>,
    /// How long gateway checks wait for an event.
    pub event_wait: Duration,
    /// Whether the first walk runs the resume check ([`resume`]); on by
    /// default.
    pub resume_check: bool,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            base_url: None,
            event_wait: gateway::EVENT_WAIT,
            resume_check: true,
        }
    }
}

/// Runs the bot in `args.mode` against the setup, sending REST requests
/// with `transport`; writes the report into `args.out` after every walk.
/// `progress` receives a one-line summary per walk (no IDs, no secrets).
///
/// # Errors
///
/// A message when the report directory cannot be written or the clients
/// cannot be built. Check failures are not errors: they are in the report
/// and make [`RunOutcome::passed`] false.
pub async fn run(
    args: &Args,
    setup: Setup,
    transport: Arc<dyn Transport>,
    options: RunOptions,
    mut progress: impl FnMut(&str),
) -> Result<RunOutcome, String> {
    std::fs::create_dir_all(&args.out).map_err(|error| {
        format!(
            "the report directory {} cannot be created: {error}",
            args.out.display()
        )
    })?;
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let (recorder, records) = Recorder::new(transport);
    let mut builder = Http::builder(setup.token.clone())
        .transport(Arc::new(recorder))
        .user_agent_suffix("rda-contract-bot");
    if let Some(base_url) = &options.base_url {
        builder = builder.base_url(base_url.clone());
    }
    let (http, _http_task) = builder
        .build(&runtime, Arc::clone(&clock))
        .map_err(|error| format!("the HTTP client cannot be built: {error}"))?;

    let mut redactor = Redactor::new()
        .keep(setup.guild.get())
        .keep(setup.channel.get())
        .secret(setup.token.expose_secret());
    let target = Target {
        guild: setup.guild,
        channel: setup.channel,
    };
    let mut walker = Walker::new(http.clone(), records, Arc::clone(&clock), target);
    walker.event_wait = options.event_wait;
    if options.resume_check {
        walker.resume = Some(ResumeCheck {
            token: setup.token.clone(),
            dir: args.out.join("resume-store"),
        });
    }
    let mut session = Session::start(setup.token, http, Arc::clone(&clock))?;
    let mut report = Report::new(args.mode.name(), clock.wall());

    let deadline = match args.mode {
        Mode::Canary {
            duration: Some(duration),
            ..
        } => Some(clock.mono().saturating_add(duration)),
        _ => None,
    };
    loop {
        let walk = walker.walk(Some(&mut session)).await;
        progress(&summary(&walk, report.known_fields()));
        if let Some((user, application)) = walker.identity() {
            redactor = redactor.keep(user).keep(application);
        }
        report.record(walk, clock.wall());
        write_report(&args.out, &report, &redactor)?;
        let Mode::Canary { interval, .. } = args.mode else {
            break;
        };
        let next = clock.mono().saturating_add(interval);
        let stop_at = deadline.map_or(next, |deadline| deadline.min(next));
        tokio::select! {
            () = clock.sleep_until(stop_at) => {
                if deadline.is_some_and(|deadline| stop_at >= deadline) {
                    progress("canary duration reached; stopping");
                    break;
                }
            }
            _ = tokio::signal::ctrl_c() => {
                progress("stop requested; stopping");
                break;
            }
        }
    }

    let stopped = session.stop().await;
    if let Err(error) = &stopped {
        progress(&format!("warning: {error}"));
    }
    write_report(&args.out, &report, &redactor)?;
    Ok(RunOutcome {
        passed: report.passed() && stopped.is_ok(),
        report,
    })
}

/// A one-line summary of a walk; unknown fields in `known` are counted
/// apart from the drift that fails the run.
fn summary(walk: &WalkReport, known: &known::KnownFields) -> String {
    let failed: Vec<&str> = walk
        .checks
        .iter()
        .filter(|check| check.outcome != report::Outcome::Pass)
        .map(|check| check.name.as_str())
        .collect();
    let (accepted, drift) = walk.checks.iter().flat_map(|check| &check.drift).fold(
        (0_usize, 0_usize),
        |(accepted, drift), finding| {
            if known.covers(finding) {
                (accepted + 1, drift)
            } else {
                (accepted, drift + 1)
            }
        },
    );
    let unknown: usize = walk
        .checks
        .iter()
        .map(|check| check.unknown_fields.len())
        .sum();
    if failed.is_empty() {
        format!(
            "walk {}: {} checks passed in {} ms, {drift} drift finding(s), \
             {accepted} known field(s), {unknown} unknown field(s)",
            walk.index,
            walk.checks.len(),
            walk.duration_ms
        )
    } else {
        format!(
            "walk {}: {} of {} checks did not pass ({}), {drift} drift finding(s), \
             {accepted} known field(s), {unknown} unknown field(s)",
            walk.index,
            failed.len(),
            walk.checks.len(),
            failed.join(", ")
        )
    }
}

/// Writes `report.json` and `report.md` into `out`, each through a
/// temporary file so a reader never sees half a report.
///
/// # Errors
///
/// A message naming the file that could not be written.
pub fn write_report(out: &Path, report: &Report, redactor: &Redactor) -> Result<(), String> {
    for (name, text) in [
        ("report.json", report.to_json(redactor)),
        ("report.md", report.to_markdown(redactor)),
    ] {
        let path = out.join(name);
        let temporary = out.join(format!("{name}.tmp"));
        std::fs::write(&temporary, text)
            .and_then(|()| std::fs::rename(&temporary, &path))
            .map_err(|error| format!("{} cannot be written: {error}", path.display()))?;
    }
    Ok(())
}
