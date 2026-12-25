//! The log of a Worker: a `tracing` subscriber that writes one line per
//! event to a function, which on Workers is the JavaScript console.
//!
//! `tracing-subscriber` is not used for this: its formatter reads the
//! system time, which panics on `wasm32-unknown-unknown` (the platform
//! stamps each console line itself), and its filters would make every
//! Worker module larger.

use std::collections::HashMap;
use std::fmt::{self, Write as _};
use std::sync::{Mutex, MutexGuard, PoisonError};

use tracing::field::{Field, Visit};
use tracing::level_filters::LevelFilter;
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

/// What is written when `RUST_LOG` does not say otherwise: warnings and
/// errors from everything, and RDA's own messages at INFO.
pub(crate) const DEFAULT_FILTER: &str = "warn,rda=info";

/// Which events are written: levels by target prefix, in the common part
/// of the `RUST_LOG` syntax (`level` and `target=level`, separated by
/// commas).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Filter {
    /// For targets no rule names.
    default: LevelFilter,
    rules: Vec<(String, LevelFilter)>,
}

impl Filter {
    /// Reads `directives`.
    ///
    /// # Errors
    ///
    /// The directive that is not understood.
    pub(crate) fn parse(directives: &str) -> Result<Self, String> {
        let mut filter = Self {
            default: LevelFilter::OFF,
            rules: Vec::new(),
        };
        for directive in directives.split(',').map(str::trim) {
            if directive.is_empty() {
                continue;
            }
            let (target, level) = match directive.split_once('=') {
                Some((target, level)) => (Some(target.trim()), level.trim()),
                None => (None, directive),
            };
            let level = level
                .parse::<LevelFilter>()
                .map_err(|_| directive.to_owned())?;
            match target {
                Some(target) => filter.rules.push((target.to_owned(), level)),
                None => filter.default = level,
            }
        }
        Ok(filter)
    }

    /// The filter for the value of `RUST_LOG`, or the default when there is
    /// none; also the part of the value that is not understood, in which
    /// case the default is used too.
    pub(crate) fn from_variable(value: Option<&str>) -> (Self, Option<String>) {
        let default = Self {
            default: LevelFilter::WARN,
            rules: vec![("rda".to_owned(), LevelFilter::INFO)],
        };
        match value.map(Self::parse) {
            None => (default, None),
            Some(Ok(filter)) => (filter, None),
            Some(Err(unknown)) => (default, Some(unknown)),
        }
    }

    /// The level of `target`: of the longest rule that is the target or a
    /// module above it. `rda` also stands for RDA's other crates
    /// (`rda_http`), as a prefix does in `RUST_LOG`.
    fn level(&self, target: &str) -> LevelFilter {
        self.rules
            .iter()
            .filter(|(prefix, _)| target.starts_with(prefix.as_str()))
            .max_by_key(|(prefix, _)| prefix.len())
            .map_or(self.default, |(_, level)| *level)
    }

    /// The most detailed level any target has.
    fn most(&self) -> LevelFilter {
        self.rules
            .iter()
            .map(|(_, level)| *level)
            .fold(self.default, LevelFilter::max)
    }
}

/// An open span: its name with its fields, and how many handles it has.
struct Span {
    text: String,
    handles: usize,
}

#[derive(Default)]
struct Spans {
    next: u64,
    open: HashMap<u64, Span>,
    /// The spans entered now, outermost first.
    entered: Vec<u64>,
}

/// Writes each event the filter lets through as one line to `write`, with
/// the spans it happened in:
/// `ERROR rda::interaction: handler{name="ban"}: the message key=value`.
///
/// Made for one thread, as on wasm32: the spans entered are kept once, not
/// per thread.
pub(crate) struct Lines<W> {
    filter: Filter,
    write: W,
    spans: Mutex<Spans>,
}

impl<W> Lines<W>
where
    W: Fn(&Level, &str) + Send + Sync + 'static,
{
    pub(crate) fn new(filter: Filter, write: W) -> Self {
        Self {
            filter,
            write,
            spans: Mutex::default(),
        }
    }

    fn spans(&self) -> MutexGuard<'_, Spans> {
        self.spans.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Collects fields as ` name=value`, and the message apart from them.
#[derive(Default)]
struct Fields {
    message: String,
    rest: String,
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message.push_str(value);
        } else {
            self.record_debug(field, &value);
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        let _ = if field.name() == "message" {
            write!(self.message, "{value:?}")
        } else {
            write!(self.rest, " {}={value:?}", field.name())
        };
    }
}

impl<W> Subscriber for Lines<W>
where
    W: Fn(&Level, &str) + Send + Sync + 'static,
{
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        *metadata.level() <= self.filter.level(metadata.target())
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(self.filter.most())
    }

    fn new_span(&self, attributes: &Attributes<'_>) -> Id {
        let mut fields = Fields::default();
        attributes.record(&mut fields);
        let mut spans = self.spans();
        spans.next += 1;
        let id = spans.next;
        let span = Span {
            text: format!("{}{}", attributes.metadata().name(), fields.rest),
            handles: 1,
        };
        spans.open.insert(id, span);
        Id::from_u64(id)
    }

    fn record(&self, id: &Id, values: &Record<'_>) {
        let mut fields = Fields::default();
        values.record(&mut fields);
        if let Some(span) = self.spans().open.get_mut(&id.into_u64()) {
            span.text.push_str(&fields.rest);
        }
    }

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        let metadata = event.metadata();
        let mut line = format!("{} {}: ", metadata.level(), metadata.target());
        {
            let spans = self.spans();
            for span in spans.entered.iter().filter_map(|id| spans.open.get(id)) {
                let _ = match span.text.split_once(' ') {
                    Some((name, values)) => write!(line, "{name}{{{values}}}: "),
                    None => write!(line, "{}: ", span.text),
                };
            }
        }
        line.push_str(&fields.message);
        line.push_str(&fields.rest);
        (self.write)(metadata.level(), &line);
    }

    fn enter(&self, id: &Id) {
        self.spans().entered.push(id.into_u64());
    }

    fn exit(&self, id: &Id) {
        let mut spans = self.spans();
        let id = id.into_u64();
        if let Some(at) = spans.entered.iter().rposition(|entered| *entered == id) {
            spans.entered.remove(at);
        }
    }

    fn clone_span(&self, id: &Id) -> Id {
        if let Some(span) = self.spans().open.get_mut(&id.into_u64()) {
            span.handles += 1;
        }
        id.clone()
    }

    fn try_close(&self, id: Id) -> bool {
        let mut spans = self.spans();
        let id = id.into_u64();
        let Some(span) = spans.open.get_mut(&id) else {
            return false;
        };
        span.handles -= 1;
        let closed = span.handles == 0;
        if closed {
            spans.open.remove(&id);
        }
        closed
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn filter(directives: &str) -> Filter {
        Filter::parse(directives).unwrap()
    }

    #[test]
    fn the_longest_matching_rule_decides() {
        let chosen = filter("warn, rda=info,rda::interaction=trace,");
        assert_eq!(chosen.level("hyper"), LevelFilter::WARN);
        assert_eq!(chosen.level("rda::client"), LevelFilter::INFO);
        assert_eq!(chosen.level("rda_http::client"), LevelFilter::INFO);
        assert_eq!(chosen.level("rda::interaction::worker"), LevelFilter::TRACE);
        assert_eq!(chosen.most(), LevelFilter::TRACE);
        assert_eq!(filter("off").level("rda"), LevelFilter::OFF);
        assert_eq!(
            Filter::from_variable(None),
            (filter(DEFAULT_FILTER), None),
            "the default is what its text says"
        );
        assert_eq!(
            Filter::from_variable(Some("rda=loud")),
            (filter(DEFAULT_FILTER), Some("rda=loud".to_owned()))
        );
        assert_eq!(
            Filter::parse("info,rda=loud"),
            Err("rda=loud".to_owned()),
            "names the directive"
        );
    }

    #[test]
    fn a_line_has_the_level_the_spans_and_the_fields() {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let written = Arc::clone(&lines);
        let subscriber = Lines::new(filter("info"), move |level: &Level, line: &str| {
            written.lock().unwrap().push((*level, line.to_owned()));
        });
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!(
                target: "bot",
                "handler",
                name = "ban",
                trace_id = tracing::field::Empty
            );
            span.record("trace_id", 7);
            let inside = span.clone();
            inside.in_scope(|| {
                let error = "no secret";
                tracing::error!(target: "bot", %error, count = 2, "it {}", "failed");
                tracing::debug!(target: "bot", "too detailed");
            });
            drop((span, inside));
            tracing::warn!(target: "bot", "outside");
        });
        let lines = lines.lock().unwrap();
        assert_eq!(
            *lines,
            [
                (
                    Level::ERROR,
                    r#"ERROR bot: handler{name="ban" trace_id=7}: it failed error=no secret count=2"#
                        .to_owned()
                ),
                (Level::WARN, "WARN bot: outside".to_owned()),
            ]
        );
    }

    #[test]
    fn closed_spans_are_forgotten() {
        fn nothing(_: &Level, _: &str) {}
        let write: fn(&Level, &str) = nothing;
        let dispatch = tracing::Dispatch::new(Lines::new(filter("info"), write));
        let open = || {
            let lines = dispatch.downcast_ref::<Lines<fn(&Level, &str)>>();
            lines.unwrap().spans().open.len()
        };
        tracing::dispatcher::with_default(&dispatch, || {
            let span = tracing::info_span!("one");
            drop(span.clone());
            assert_eq!(open(), 1);
            drop(span);
            assert_eq!(open(), 0);
        });
    }
}
