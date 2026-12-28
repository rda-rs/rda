//! Oracles: properties every simulation run must keep, checked on its
//! [`Trace`] after the run.
//!
//! Each check reads only what the trace records: the REST requests with
//! their outcomes, the gateway dispatches, and what the scenario reports
//! with [`Sim::handled`](super::Sim::handled),
//! [`Sim::filtered`](super::Sim::filtered) and
//! [`Sim::shutdown_complete`](super::Sim::shutdown_complete). A check
//! whose input is missing from the trace passes: a scenario without
//! interactions trivially answers each one once. The one exception is
//! [`Trace::check_no_lost_events`]: events dispatched with no report at
//! all fail it, since that is also what handlers that never run look like.

use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::time::Duration;

use super::trace::{Trace, TraceEntry, TraceKind};

/// One broken oracle: which property, where in the trace, and what went
/// wrong.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OracleFailure {
    oracle: &'static str,
    entry: Option<TraceEntry>,
    message: String,
}

impl OracleFailure {
    fn new(oracle: &'static str, entry: Option<&TraceEntry>, message: String) -> Self {
        Self {
            oracle,
            entry: entry.cloned(),
            message,
        }
    }

    /// The name of the broken oracle, such as `interactions answered once`.
    pub fn oracle(&self) -> &'static str {
        self.oracle
    }

    /// The trace entry where the property broke, if one entry shows it.
    pub fn entry(&self) -> Option<&TraceEntry> {
        self.entry.as_ref()
    }

    /// What went wrong.
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for OracleFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.oracle, self.message)?;
        if let Some(entry) = &self.entry {
            write!(f, " (at `{entry}`)")?;
        }
        Ok(())
    }
}

impl Error for OracleFailure {}

/// Every oracle [`Trace::check_all`] found broken in one run, with the
/// run's seed. Its text names the seed and how to reproduce the run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OracleFailures {
    seed: u64,
    failures: Vec<OracleFailure>,
}

impl OracleFailures {
    /// The seed of the failed run.
    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// The broken oracles, in the order [`Trace::check_all`] runs them.
    pub fn failures(&self) -> &[OracleFailure] {
        &self.failures
    }
}

impl fmt::Display for OracleFailures {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let seed = self.seed;
        write!(
            f,
            "{} oracle(s) failed with seed {seed}; reproduce it with `Sim::new({seed})`",
            self.failures.len()
        )?;
        for failure in &self.failures {
            write!(f, "\n  {failure}")?;
        }
        Ok(())
    }
}

impl Error for OracleFailures {}

/// A REST request entry, split into its parts.
struct Request<'a> {
    method: &'a str,
    /// The path without the query.
    path: &'a str,
    outcome: &'a str,
    latency: Duration,
}

/// Splits a request entry's text, `METHOD /path?query -> outcome after Nms`.
fn request(entry: &TraceEntry) -> Option<Request<'_>> {
    if entry.kind() != TraceKind::Request {
        return None;
    }
    let (method, rest) = entry.text().split_once(' ')?;
    let (target, rest) = rest.split_once(" -> ")?;
    let (outcome, latency) = rest.rsplit_once(" after ")?;
    let latency = latency.strip_suffix("ms")?.parse().ok()?;
    let path = target.split_once('?').map_or(target, |(path, _)| path);
    Some(Request {
        method,
        path,
        outcome,
        latency: Duration::from_millis(latency),
    })
}

/// The interaction ID of an initial response request
/// (`POST /interactions/{id}/{token}/callback`).
// discord: discord-api-docs developers/interactions/receiving-and-responding.mdx
// ("Create Interaction Response").
fn callback_of<'a>(request: &Request<'a>) -> Option<&'a str> {
    if request.method != "POST" {
        return None;
    }
    let (_, rest) = request.path.split_once("/interactions/")?;
    let mut parts = rest.split('/');
    let id = parts.next()?;
    let _token = parts.next()?;
    (parts.next()? == "callback" && parts.next().is_none()).then_some(id)
}

/// The text [`Sim::expect_interaction_reports`](super::Sim::expect_interaction_reports)
/// records.
pub(super) const INTERACTIONS_REPORTED: &str = "interactions reported";

/// A dispatch sent with [`Sim::dispatch`](super::Sim::dispatch).
struct Dispatch<'a> {
    epoch: u64,
    seq: u64,
    interaction: bool,
    entry: &'a TraceEntry,
}

/// A [`Sim::handled`](super::Sim::handled) or
/// [`Sim::filtered`](super::Sim::filtered) report, with the position of the
/// dispatch it answers.
struct Report<'a> {
    /// The epoch and sequence number.
    position: (u64, u64),
    /// The key; `None` for a filtered event.
    key: Option<&'a str>,
    entry: &'a TraceEntry,
}

/// The reports of a trace matched with the dispatches.
struct Reports<'a> {
    /// Every report, in order.
    matched: Vec<Report<'a>>,
    /// The dispatches no report answered, in order.
    unreported: Vec<Dispatch<'a>>,
    /// Whether the scenario reports its interactions too.
    interactions_reported: bool,
}

/// A number after `word ` in a space-separated text.
fn number(text: &str, word: &str) -> Option<u64> {
    field(text, word)?.parse().ok()
}

/// A value after `word ` in a space-separated text.
fn field<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let mut words = text.split(' ');
    words.by_ref().find(|candidate| *candidate == word)?;
    words.next()
}

impl Trace {
    /// Every interaction gets exactly one successful (2xx) initial
    /// response: none is answered twice, and each `INTERACTION_CREATE`
    /// sent with [`Sim::dispatch`](super::Sim::dispatch) is answered.
    /// Failed attempts (an injected `429` or `5xx` followed by a retry)
    /// do not count.
    ///
    /// # Errors
    ///
    /// The first interaction answered twice, or one never answered.
    pub fn check_interactions_answered_once(&self) -> Result<(), OracleFailure> {
        const ORACLE: &str = "interactions answered once";
        let mut answered: HashMap<&str, &TraceEntry> = HashMap::new();
        for entry in self.entries() {
            let Some(request) = request(entry) else {
                continue;
            };
            let Some(id) = callback_of(&request) else {
                continue;
            };
            if !request.outcome.starts_with('2') {
                continue;
            }
            if let Some(first) = answered.insert(id, entry) {
                return Err(OracleFailure::new(
                    ORACLE,
                    Some(entry),
                    format!("interaction {id} was answered a second time (first at `{first}`)"),
                ));
            }
        }
        for entry in self.of_kind(TraceKind::Gateway) {
            if let Some(id) = field(entry.text(), "interaction")
                && !answered.contains_key(id)
            {
                return Err(OracleFailure::new(
                    ORACLE,
                    Some(entry),
                    format!("interaction {id} was never answered"),
                ));
            }
        }
        Ok(())
    }

    /// No REST request is sent after the bot finished shutting down
    /// ([`Sim::shutdown_complete`](super::Sim::shutdown_complete)).
    ///
    /// # Errors
    ///
    /// The first request after the shutdown.
    pub fn check_no_requests_after_shutdown(&self) -> Result<(), OracleFailure> {
        let mut entries = self.entries().iter();
        let Some(shutdown) = entries.find(|entry| entry.kind() == TraceKind::Shutdown) else {
            return Ok(());
        };
        match entries.find(|entry| entry.kind() == TraceKind::Request) {
            Some(late) => Err(OracleFailure::new(
                "no requests after shutdown",
                Some(late),
                format!("a request was sent after the shutdown at {shutdown}"),
            )),
            None => Ok(()),
        }
    }

    /// After an injected `429` arrives, nothing is sent to the same route
    /// (method and path) until its `retry_after` has passed. Requests sent
    /// before the `429` arrived are fine: the client could not know yet.
    /// When several requests to a route were on their way at once and more
    /// than one was limited, the `429` that arrived last counts. Times are
    /// whole milliseconds, as in the trace.
    ///
    /// # Errors
    ///
    /// The first request sent inside a route's `retry_after` window.
    pub fn check_rate_limits_respected(&self) -> Result<(), OracleFailure> {
        // Per route: when each of its 429s arrived, and when the route may be
        // used again. One that is still on its way does not end the wait of
        // an earlier one.
        type Limit<'a> = (Duration, Duration, &'a TraceEntry);
        let mut limited: HashMap<(&str, &str), Vec<Limit<'_>>> = HashMap::new();
        for entry in self.entries() {
            let Some(request) = request(entry) else {
                continue;
            };
            let route = (request.method, request.path);
            let known = limited.get(&route).into_iter().flatten();
            let newest = known
                .filter(|(arrived, ..)| entry.at() >= *arrived)
                .max_by_key(|(arrived, ..)| *arrived);
            if let Some((_, until, limit)) = newest
                && entry.at() < *until
            {
                return Err(OracleFailure::new(
                    "rate limits respected",
                    Some(entry),
                    format!(
                        "sent {}ms before the retry_after of `{limit}` ran out",
                        (*until - entry.at()).as_millis()
                    ),
                ));
            }
            let retry_after = request
                .outcome
                .strip_prefix("429 injected, retry after ")
                .and_then(|millis| millis.strip_suffix("ms")?.parse().ok());
            if let Some(retry_after) = retry_after {
                let arrived = entry.at() + request.latency;
                let until = arrived + Duration::from_millis(retry_after);
                let limits = limited.entry(route).or_default();
                limits.push((arrived, until, entry));
            }
        }
        Ok(())
    }

    /// Events with the same key reach their handlers in the order they
    /// were dispatched: the positions of the events reported with
    /// [`Sim::handled`](super::Sim::handled) for one key never go down. A
    /// repeat of the same position is allowed, as delivery is at least
    /// once.
    ///
    /// A position is the dispatch's connection epoch and sequence number
    /// (see [`Connection::epoch`](crate::gateway::Connection::epoch)), so
    /// numbers that start again on a new connection or after a new READY
    /// are ordered after the old ones. A report is matched with the
    /// earliest unreported dispatch of its sequence number; a repeat or a
    /// report of a dispatch not sent with
    /// [`Sim::dispatch`](super::Sim::dispatch) takes the epoch of the last
    /// dispatch with that number, or else of the last dispatch before it
    /// (`0` when there is none, which compares plain sequence numbers).
    ///
    /// # Errors
    ///
    /// The first event handled after a later one of its key.
    pub fn check_per_key_ordering(&self) -> Result<(), OracleFailure> {
        let mut last: HashMap<&str, ((u64, u64), &TraceEntry)> = HashMap::new();
        for report in self.reports().matched {
            let Some(key) = report.key else {
                continue;
            };
            let position = report.position;
            if let Some(&(previous, earlier)) = last.get(key)
                && position < previous
            {
                let (epoch, seq) = position;
                let (previous_epoch, previous_seq) = previous;
                return Err(OracleFailure::new(
                    "per-key ordering",
                    Some(report.entry),
                    format!(
                        "seq {seq} (epoch {epoch}) of key {key} was handled after seq \
                         {previous_seq} (epoch {previous_epoch}) (`{earlier}`)"
                    ),
                ));
            }
            last.insert(key, (position, report.entry));
        }
        Ok(())
    }

    /// No event is lost silently: every dispatch sent with
    /// [`Sim::dispatch`](super::Sim::dispatch) is later reported as
    /// handled or filtered with the same sequence number. Each report
    /// answers the earliest unreported dispatch of its number, so a
    /// session that starts its numbers again is matched correctly.
    ///
    /// The scenario's handlers must report every event: a run that
    /// dispatched events but reported none fails, as that is what a bot
    /// whose handlers never run looks like. `INTERACTION_CREATE`
    /// dispatches are left out, since
    /// [`check_interactions_answered_once`](Self::check_interactions_answered_once)
    /// already sees whether they arrived, unless the scenario called
    /// [`Sim::expect_interaction_reports`](super::Sim::expect_interaction_reports).
    ///
    /// # Errors
    ///
    /// The first dispatch nobody reported.
    pub fn check_no_lost_events(&self) -> Result<(), OracleFailure> {
        let reports = self.reports();
        let lost = reports
            .unreported
            .iter()
            .find(|dispatch| !dispatch.interaction || reports.interactions_reported);
        match lost {
            Some(dispatch) => {
                let seq = dispatch.seq;
                let message = if reports.matched.is_empty() {
                    format!(
                        "seq {seq} was dispatched but no event was reported at all; \
                         call Sim::handled or Sim::filtered in every handler"
                    )
                } else {
                    format!("seq {seq} was dispatched but never handled or filtered")
                };
                Err(OracleFailure::new(
                    "no lost events",
                    Some(dispatch.entry),
                    message,
                ))
            }
            None => Ok(()),
        }
    }

    /// Matches each report in the trace with the dispatch it answers.
    fn reports(&self) -> Reports<'_> {
        let mut reports = Reports {
            matched: Vec::new(),
            unreported: Vec::new(),
            interactions_reported: false,
        };
        // The epoch of the last dispatch of each sequence number, and of
        // the last dispatch at all.
        let mut epoch_of: HashMap<u64, u64> = HashMap::new();
        let mut last_epoch = 0;
        for entry in self.entries() {
            let text = entry.text();
            match entry.kind() {
                TraceKind::Gateway => {
                    let Some(seq) = number(text, "seq") else {
                        continue;
                    };
                    let epoch = number(text, "epoch").unwrap_or(0);
                    epoch_of.insert(seq, epoch);
                    last_epoch = epoch;
                    reports.unreported.push(Dispatch {
                        epoch,
                        seq,
                        interaction: field(text, "interaction").is_some(),
                        entry,
                    });
                }
                TraceKind::Handled if text == INTERACTIONS_REPORTED => {
                    reports.interactions_reported = true;
                }
                TraceKind::Handled => {
                    let Some(seq) = number(text, "seq") else {
                        continue;
                    };
                    let answered = reports
                        .unreported
                        .iter()
                        .position(|dispatch| dispatch.seq == seq);
                    let epoch = match answered {
                        Some(index) => reports.unreported.remove(index).epoch,
                        None => epoch_of.get(&seq).copied().unwrap_or(last_epoch),
                    };
                    reports.matched.push(Report {
                        position: (epoch, seq),
                        key: field(text, "key"),
                        entry,
                    });
                }
                _ => {}
            }
        }
        reports
    }

    /// Runs every oracle: [interactions answered
    /// once](Self::check_interactions_answered_once), [no requests after
    /// shutdown](Self::check_no_requests_after_shutdown), [rate limits
    /// respected](Self::check_rate_limits_respected), [per-key
    /// ordering](Self::check_per_key_ordering) and [no lost
    /// events](Self::check_no_lost_events).
    ///
    /// # Errors
    ///
    /// Every broken oracle, with the seed to reproduce the run.
    pub fn check_all(&self) -> Result<(), OracleFailures> {
        let failures: Vec<_> = [
            self.check_interactions_answered_once(),
            self.check_no_requests_after_shutdown(),
            self.check_rate_limits_respected(),
            self.check_per_key_ordering(),
            self.check_no_lost_events(),
        ]
        .into_iter()
        .filter_map(Result::err)
        .collect();
        if failures.is_empty() {
            Ok(())
        } else {
            Err(OracleFailures {
                seed: self.seed(),
                failures,
            })
        }
    }
}
