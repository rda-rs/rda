//! One-call log setup (feature `telemetry`).
//!
//! RDA logs through the [`tracing`](https://docs.rs/tracing) facade: every
//! event handler, command and REST request runs in a span, and problems are
//! logged with their error reference. Nothing is printed until the program
//! installs a subscriber. [`init`] installs one that writes to standard
//! error, filtered by `RUST_LOG`:
//!
//! ```no_run
//! # fn main() -> rda::Result {
//! rda::telemetry::init()?;
//! # Ok(()) }
//! ```
//!
//! [`init_with`] takes a [`Telemetry`] for other settings, such as JSON
//! lines for a log collector:
//!
//! ```no_run
//! # fn main() -> rda::Result {
//! use rda::telemetry::{self, Telemetry};
//!
//! telemetry::init_with(Telemetry::json().filter("info,rda=debug"))?;
//! # Ok(()) }
//! ```
//!
//! The subscriber is process-wide, so call one of them once, at the start
//! of `main`, before anything logs. A program that sets up `tracing` itself
//! (with its own layers or exporters) does not need this module at all.

use std::fmt;

use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;

/// The filter used when neither [`Telemetry::filter`] nor `RUST_LOG` sets
/// one: warnings and errors from everything, and RDA's own lifecycle
/// messages (connections, command sync) at INFO.
pub const DEFAULT_FILTER: &str = "warn,rda=info";

/// How log lines are written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum LogFormat {
    /// One readable line per event, with the span context and fields.
    #[default]
    Text,
    /// Several indented lines per event, easier to read while developing.
    Pretty,
    /// One JSON object per line, for log collectors.
    Json,
}

/// Settings for [`init_with`]. Start from [`text`](Self::text),
/// [`pretty`](Self::pretty), [`json`](Self::json) or
/// [`from_env`](Self::from_env), then adjust.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use]
pub struct Telemetry {
    format: LogFormat,
    filter: Option<String>,
    ansi: Option<bool>,
    targets: bool,
}

impl Default for Telemetry {
    fn default() -> Self {
        Self::text()
    }
}

impl Telemetry {
    /// One readable line per event.
    pub fn text() -> Self {
        Self {
            format: LogFormat::Text,
            filter: None,
            ansi: None,
            targets: true,
        }
    }

    /// Several indented lines per event, for development.
    pub fn pretty() -> Self {
        Self {
            format: LogFormat::Pretty,
            ..Self::text()
        }
    }

    /// One JSON object per line, with the span context, for log
    /// collectors. Colors are off.
    pub fn json() -> Self {
        Self {
            format: LogFormat::Json,
            ansi: Some(false),
            ..Self::text()
        }
    }

    /// The format named by the `RDA_LOG_FORMAT` environment variable:
    /// `text` (the default when it is unset), `pretty` or `json`.
    ///
    /// # Errors
    ///
    /// [`TelemetryError`] when `RDA_LOG_FORMAT` holds another value.
    pub fn from_env() -> Result<Self, TelemetryError> {
        match std::env::var("RDA_LOG_FORMAT") {
            Err(_) => Ok(Self::text()),
            Ok(value) => match value.trim().to_ascii_lowercase().as_str() {
                "" | "text" => Ok(Self::text()),
                "pretty" => Ok(Self::pretty()),
                "json" => Ok(Self::json()),
                _ => Err(TelemetryError(Kind::Format(value))),
            },
        }
    }

    /// The format and filter of a [`Config`](crate::config::Config):
    /// `log_format` (`RDA_LOG_FORMAT`, `--log-format`; text when unset) and
    /// `log_filter` (`RUST_LOG`, `--log-filter`; when unset, `RUST_LOG`
    /// and then [`DEFAULT_FILTER`] as usual). The configuration already
    /// checked the format.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::config::Config;
    /// use rda::telemetry::{self, Telemetry};
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let config = Config::load()?;
    /// telemetry::init_with(Telemetry::from_config(&config))?;
    /// # Ok(())
    /// # }
    /// ```
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn from_config(config: &crate::config::Config) -> Self {
        let telemetry = match config.log_format() {
            Some("pretty") => Self::pretty(),
            Some("json") => Self::json(),
            _ => Self::text(),
        };
        match config.log_filter() {
            Some(filter) => telemetry.filter(filter),
            None => telemetry,
        }
    }

    /// Which events are written, in `RUST_LOG` syntax such as
    /// `"info,rda=debug"`. Set here, it wins over `RUST_LOG`; without it,
    /// `RUST_LOG` is used, and [`DEFAULT_FILTER`] when that is unset.
    pub fn filter(mut self, directives: impl Into<String>) -> Self {
        self.filter = Some(directives.into());
        self
    }

    /// Whether lines are colored. By default text output is colored when
    /// standard error is a terminal; JSON is never colored.
    pub fn ansi(mut self, colored: bool) -> Self {
        self.ansi = Some(colored);
        self
    }

    /// Whether each line names the module that logged it (on by default).
    pub fn targets(mut self, shown: bool) -> Self {
        self.targets = shown;
        self
    }

    /// The format.
    pub fn format(&self) -> LogFormat {
        self.format
    }

    /// The filter the subscriber would use: the one set with
    /// [`filter`](Self::filter), else `RUST_LOG`, else [`DEFAULT_FILTER`].
    fn effective_filter(&self) -> Result<EnvFilter, TelemetryError> {
        let directives = match &self.filter {
            Some(filter) => filter.clone(),
            None => std::env::var("RUST_LOG")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_FILTER.to_owned()),
        };
        EnvFilter::try_new(&directives)
            .map_err(|error| TelemetryError(Kind::Filter(directives, error.to_string())))
    }

    /// Builds the subscriber, writing to `writer`.
    fn build<W>(
        &self,
        writer: W,
    ) -> Result<Box<dyn tracing::Subscriber + Send + Sync>, TelemetryError>
    where
        W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
    {
        let filter = self.effective_filter()?;
        let ansi = self
            .ansi
            .unwrap_or_else(|| std::io::IsTerminal::is_terminal(&std::io::stderr()));
        let builder = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(writer)
            .with_ansi(ansi)
            .with_target(self.targets);
        Ok(match self.format {
            LogFormat::Text => Box::new(builder.finish()),
            LogFormat::Pretty => Box::new(builder.pretty().finish()),
            LogFormat::Json => Box::new(
                builder
                    .json()
                    .with_current_span(true)
                    .with_span_list(true)
                    .finish(),
            ),
        })
    }
}

/// Installs the process-wide log subscriber with the format from
/// `RDA_LOG_FORMAT` and the filter from `RUST_LOG` (see
/// [`Telemetry::from_env`] and [`DEFAULT_FILTER`]), writing to standard
/// error.
///
/// # Errors
///
/// [`TelemetryError`] for an invalid `RDA_LOG_FORMAT` or `RUST_LOG`, or
/// when a subscriber is already installed.
pub fn init() -> Result<(), TelemetryError> {
    init_with(Telemetry::from_env()?)
}

/// Installs the process-wide log subscriber described by `telemetry`,
/// writing to standard error.
///
/// # Errors
///
/// [`TelemetryError`] for an invalid filter, or when a subscriber is
/// already installed (by an earlier call or by other code).
pub fn init_with(telemetry: Telemetry) -> Result<(), TelemetryError> {
    let subscriber = telemetry.build(std::io::stderr)?;
    tracing::subscriber::set_global_default(subscriber)
        .map_err(|_| TelemetryError(Kind::AlreadySet))
}

/// The log subscriber could not be installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TelemetryError(Kind);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    Format(String),
    Filter(String, String),
    AlreadySet,
}

impl fmt::Display for TelemetryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Kind::Format(value) => write!(
                f,
                "RDA_LOG_FORMAT is `{value}`; use `text`, `pretty` or `json`"
            ),
            Kind::Filter(directives, error) => write!(
                f,
                "invalid log filter `{directives}` ({error}); use RUST_LOG syntax such as `info,rda=debug`"
            ),
            Kind::AlreadySet => f.write_str(
                "a log subscriber is already installed; call telemetry::init once, at the start of main",
            ),
        }
    }
}

impl std::error::Error for TelemetryError {}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'w> MakeWriter<'w> for Buffer {
        type Writer = Self;
        fn make_writer(&'w self) -> Self {
            self.clone()
        }
    }

    fn log_with(telemetry: &Telemetry) -> String {
        let buffer = Buffer::default();
        let subscriber = telemetry.build(buffer.clone()).unwrap();
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!("handler", name = "ping");
            let _entered = span.enter();
            tracing::info!(target: "rda::test", shard = 3, "handled");
            tracing::debug!(target: "rda::test", "hidden at info");
        });
        String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap()
    }

    #[test]
    fn json_lines_carry_the_span_and_fields() {
        let output = log_with(&Telemetry::json().filter("info"));
        let line: serde_json::Value = serde_json::from_str(output.trim()).unwrap();
        assert_eq!(line["fields"]["message"], "handled");
        assert_eq!(line["fields"]["shard"], 3);
        assert_eq!(line["span"]["name"], "handler");
        assert_eq!(line["span"]["name"], line["spans"][0]["name"]);
        assert!(!output.contains("hidden at info"));
    }

    #[test]
    fn text_lines_follow_the_filter() {
        let output = log_with(&Telemetry::text().ansi(false).filter("rda=debug"));
        assert!(output.contains("handler{name=\"ping\"}"), "{output}");
        assert!(output.contains("hidden at info"));
        let quiet = log_with(&Telemetry::text().ansi(false).filter("warn"));
        assert!(quiet.is_empty(), "{quiet}");
    }

    #[test]
    fn invalid_settings_are_explained() {
        let error = Telemetry::text()
            .filter("rda=loud")
            .build(Buffer::default())
            .err()
            .unwrap();
        assert!(error.to_string().contains("invalid log filter `rda=loud`"));
        assert!(
            TelemetryError(Kind::AlreadySet)
                .to_string()
                .contains("already installed")
        );
    }
}
