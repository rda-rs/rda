//! [`Trace`]: the ordered record of what happened in a simulation.

use std::error::Error;
use std::fmt;
use std::time::Duration;

/// What a [`TraceEntry`] records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TraceKind {
    /// A REST request that reached the simulated Discord, with its outcome.
    Request,
    /// Something sent to a shard on the fake gateway, or a dropped
    /// connection.
    Gateway,
    /// A line the test added with [`Sim::note`](super::Sim::note).
    Note,
    /// A dispatch that reached a handler, or was filtered on purpose,
    /// recorded with [`Sim::handled`](super::Sim::handled) or
    /// [`Sim::filtered`](super::Sim::filtered); also the marker
    /// [`Sim::expect_interaction_reports`](super::Sim::expect_interaction_reports)
    /// records.
    Handled,
    /// The bot finished shutting down, recorded with
    /// [`Sim::shutdown_complete`](super::Sim::shutdown_complete).
    Shutdown,
}

impl TraceKind {
    /// The word used for this kind in the text form of a trace.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Request => "http",
            Self::Gateway => "gateway",
            Self::Note => "note",
            Self::Handled => "handled",
            Self::Shutdown => "shutdown",
        }
    }

    fn parse(word: &str) -> Option<Self> {
        match word {
            "http" => Some(Self::Request),
            "gateway" => Some(Self::Gateway),
            "note" => Some(Self::Note),
            "handled" => Some(Self::Handled),
            "shutdown" => Some(Self::Shutdown),
            _ => None,
        }
    }
}

impl fmt::Display for TraceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One line of a [`Trace`]: when it happened, what kind of step it was and
/// a description.
///
/// Its text form is `<millis>ms <kind> <text>`, for example
/// `120ms http GET /channels/{channel_id} /api/v10/channels/10 -> 200`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TraceEntry {
    at: Duration,
    kind: TraceKind,
    text: String,
}

impl TraceEntry {
    /// An entry at simulated time `at` (since the simulation started, cut
    /// to whole milliseconds). Line breaks in `text` become spaces, so the
    /// entry stays one line of the trace's text form.
    pub fn new(at: Duration, kind: TraceKind, text: impl Into<String>) -> Self {
        let millis = u64::try_from(at.as_millis()).unwrap_or(u64::MAX);
        let mut text = text.into();
        if text.contains(['\n', '\r']) {
            text = text.replace(['\n', '\r'], " ");
        }
        Self {
            at: Duration::from_millis(millis),
            kind,
            text,
        }
    }

    /// Simulated time since the start of the simulation, in whole
    /// milliseconds.
    pub fn at(&self) -> Duration {
        self.at
    }

    /// What kind of step this was.
    pub fn kind(&self) -> TraceKind {
        self.kind
    }

    /// The description of the step.
    pub fn text(&self) -> &str {
        &self.text
    }
}

impl fmt::Display for TraceEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}ms {} {}", self.at.as_millis(), self.kind, self.text)
    }
}

/// The ordered record of a simulation run, and the seed it ran with.
///
/// [`Sim`](super::Sim) records every request, injected fault, gateway step
/// and note. Two runs of the same scenario with the same seed and faults
/// give equal traces; [`first_difference`](Self::first_difference) shows
/// where two runs part ways.
///
/// The text form ([`Display`](fmt::Display)) is a `seed <n>` line followed
/// by one line per entry. Save it from a failing run, load it with
/// [`parse`](Self::parse) and hand it to [`Sim::replay`](super::Sim::replay)
/// to check that a fix changes nothing else, or to see where it does.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// use rda_test::sim::{Trace, TraceEntry, TraceKind};
///
/// let mut trace = Trace::new(7);
/// trace.push(TraceEntry::new(Duration::from_millis(5), TraceKind::Note, "start"));
///
/// let text = trace.to_string();
/// assert_eq!(text, "seed 7\n5ms note start\n");
/// assert_eq!(Trace::parse(&text).unwrap(), trace);
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Trace {
    seed: u64,
    entries: Vec<TraceEntry>,
}

impl Trace {
    /// An empty trace of a run with `seed`.
    pub fn new(seed: u64) -> Self {
        Self {
            seed,
            entries: Vec::new(),
        }
    }

    /// The seed of the run.
    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// The entries, in the order they happened.
    pub fn entries(&self) -> &[TraceEntry] {
        &self.entries
    }

    /// Adds `entry` at the end.
    pub fn push(&mut self, entry: TraceEntry) {
        self.entries.push(entry);
    }

    /// The number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing was recorded.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The entries of one kind, in order.
    pub fn of_kind(&self, kind: TraceKind) -> impl Iterator<Item = &TraceEntry> {
        self.entries.iter().filter(move |entry| entry.kind == kind)
    }

    /// Where this trace first differs from `expected`, comparing the
    /// entries only (not the seeds), or `None` when they are equal.
    pub fn first_difference(&self, expected: &Trace) -> Option<TraceDifference> {
        let longest = self.entries.len().max(expected.entries.len());
        (0..longest).find_map(|index| {
            let actual = self.entries.get(index);
            let wanted = expected.entries.get(index);
            (actual != wanted).then(|| TraceDifference {
                index,
                expected: wanted.cloned(),
                actual: actual.cloned(),
            })
        })
    }

    /// Reads the text form written by [`Display`](fmt::Display). Empty
    /// lines are skipped.
    ///
    /// # Errors
    ///
    /// When the first line is not `seed <n>`, or an entry line is not
    /// `<millis>ms <kind> <text>` with a known kind.
    pub fn parse(text: &str) -> Result<Self, ParseTraceError> {
        let mut lines = text
            .lines()
            .enumerate()
            .filter(|(_, line)| !line.trim().is_empty());
        let (_, first) = lines.next().ok_or(ParseTraceError::new(1, "empty trace"))?;
        let seed = first
            .trim()
            .strip_prefix("seed ")
            .and_then(|seed| seed.trim().parse().ok())
            .ok_or(ParseTraceError::new(1, "the first line must be `seed <n>`"))?;
        let mut trace = Self::new(seed);
        for (index, line) in lines {
            let error = |message| ParseTraceError::new(index + 1, message);
            let (at, rest) = line
                .split_once(' ')
                .ok_or(error("expected `<millis>ms <kind> <text>`"))?;
            let at = at
                .strip_suffix("ms")
                .and_then(|millis| millis.parse().ok())
                .ok_or(error("the time must be `<millis>ms`"))?;
            let (kind, text) = rest.split_once(' ').unwrap_or((rest, ""));
            let kind = TraceKind::parse(kind).ok_or(error("unknown entry kind"))?;
            trace.push(TraceEntry::new(Duration::from_millis(at), kind, text));
        }
        Ok(trace)
    }
}

impl fmt::Display for Trace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "seed {}", self.seed)?;
        for entry in &self.entries {
            writeln!(f, "{entry}")?;
        }
        Ok(())
    }
}

/// The first place two [`Trace`]s differ, from
/// [`Trace::first_difference`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct TraceDifference {
    /// The position of the first differing entry, from `0`.
    pub index: usize,
    /// The entry the expected trace has there, or `None` if it ended.
    pub expected: Option<TraceEntry>,
    /// The entry the actual trace has there, or `None` if it ended.
    pub actual: Option<TraceEntry>,
}

impl fmt::Display for TraceDifference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let show = |entry: &Option<TraceEntry>| {
            entry
                .as_ref()
                .map_or_else(|| "<end of trace>".to_owned(), ToString::to_string)
        };
        write!(
            f,
            "traces differ at entry {}: expected `{}`, got `{}`",
            self.index,
            show(&self.expected),
            show(&self.actual)
        )
    }
}

/// A text that is not a [`Trace`], from [`Trace::parse`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseTraceError {
    line: usize,
    message: &'static str,
}

impl ParseTraceError {
    const fn new(line: usize, message: &'static str) -> Self {
        Self { line, message }
    }

    /// The line the problem is on, from `1`.
    pub fn line(&self) -> usize {
        self.line
    }
}

impl fmt::Display for ParseTraceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid trace on line {}: {}", self.line, self.message)
    }
}

impl Error for ParseTraceError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(millis: u64, kind: TraceKind, text: &str) -> TraceEntry {
        TraceEntry::new(Duration::from_millis(millis), kind, text)
    }

    #[test]
    fn text_form_round_trips() {
        let mut trace = Trace::new(u64::MAX);
        trace.push(entry(0, TraceKind::Request, "GET /a -> 200"));
        trace.push(entry(12, TraceKind::Gateway, "dispatch READY seq 1"));
        trace.push(entry(13, TraceKind::Note, ""));
        trace.push(entry(14, TraceKind::Note, "two\nlines"));
        let parsed = Trace::parse(&trace.to_string()).unwrap();
        assert_eq!(parsed, trace);
        assert_eq!(parsed.entries()[3].text(), "two lines");
    }

    #[test]
    fn parse_reports_the_bad_line() {
        assert_eq!(Trace::parse("").unwrap_err().line(), 1);
        assert_eq!(Trace::parse("hello").unwrap_err().line(), 1);
        assert_eq!(
            Trace::parse("seed 1\n5ms http ok\nx").unwrap_err().line(),
            3
        );
        assert_eq!(Trace::parse("seed 1\n5ms what ok").unwrap_err().line(), 2);
    }

    #[test]
    fn first_difference_finds_changed_and_missing_entries() {
        let mut a = Trace::new(1);
        a.push(entry(0, TraceKind::Note, "x"));
        let mut b = a.clone();
        assert_eq!(a.first_difference(&b), None);
        b.push(entry(1, TraceKind::Note, "y"));
        let difference = a.first_difference(&b).unwrap();
        assert_eq!(difference.index, 1);
        assert_eq!(difference.actual, None);
        assert!(difference.to_string().contains("<end of trace>"));
        a.push(entry(1, TraceKind::Note, "z"));
        assert_eq!(a.first_difference(&b).unwrap().index, 1);
    }
}
