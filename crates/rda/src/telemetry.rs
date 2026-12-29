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
//!
//! # OpenTelemetry export (feature `otel-033`)
//!
//! [`Telemetry::otlp`] adds export to an OpenTelemetry collector over
//! OTLP/HTTP (protobuf), next to the log lines:
//!
//! ```no_run
//! # #[cfg(feature = "otel-033")]
//! # fn main() -> rda::Result {
//! use rda::telemetry::{self, Telemetry};
//!
//! telemetry::init_with(
//!     Telemetry::json()
//!         .otlp("http://otel-collector:4318")
//!         .service_name("music-bot"),
//! )?;
//! // ... build and run the client ...
//! telemetry::shutdown();
//! # Ok(()) }
//! # #[cfg(not(feature = "otel-033"))]
//! # fn main() {}
//! ```
//!
//! Metrics: a client built after this call sends its metrics (the
//! `rda_*` catalog) to the collector every 60 seconds, besides serving
//! them on `/metrics`; see [`meter_sink`].
//!
//! Traces: RDA's `tracing` spans become OpenTelemetry spans (through
//! `tracing-opentelemetry`), filtered by [`DEFAULT_TRACE_FILTER`] or
//! [`Telemetry::trace_filter`]: every event dispatch (`event.dispatch`),
//! interaction handler (`handler`) and REST request (`rest.request`),
//! with the spans of the bot's own code inside them. An event that came
//! through a gateway proxy and a broker continues the trace the proxy
//! started for it (the W3C `traceparent` travels in the event envelope
//! and the broker message), and REST requests through a REST proxy pass
//! the trace on in their `traceparent` header. The trace ID is the one
//! the log lines show as `trace_id`, and the first six hex digits of it
//! are the [error reference](crate::Error::reference) a user sees.
//! Without `otel-033` the same trace IDs are still made, carried and
//! logged; they are only not exported.
//!
//! Logs: every event the [log filter](Telemetry::filter) passes is also
//! exported as an OTLP log record (through
//! `opentelemetry-appender-tracing`): message, level, target and fields.
//! An event inside an exported span carries that span's trace and span
//! ID, so a backend such as Grafana Loki or Elasticsearch links the
//! record to its trace. [`Telemetry::without_otlp_logs`] (or
//! `OTEL_LOGS_EXPORTER=none`) turns log export off, for example when a
//! log shipper already collects standard error; the log lines are written
//! either way.
//!
//! Sampling: [`Telemetry::sampler`] (or the standard
//! `OTEL_TRACES_SAMPLER` and `OTEL_TRACES_SAMPLER_ARG` variables, read by
//! [`Telemetry::from_env`]) chooses which traces are exported. The default
//! follows the decision of the process that started the trace and
//! records every trace that starts here; [`Sampler::parent_based_ratio`]
//! exports a share of the traffic. In a split deployment set the ratio on
//! the gateway proxy, where an event's trace starts, and leave the
//! workers parent-based: they then export exactly the traces the proxy
//! sampled. Traces that are not sampled keep their IDs in log lines and
//! error references.
//!
//! Requests go through RDA's own HTTP client and TLS settings, on a
//! thread of their own.
//!
//! Like the subscriber, OTLP export is process-wide: `init_with` installs
//! the OpenTelemetry global meter and tracer providers and the W3C trace
//! context propagator, and nothing else in RDA installs global providers.
//! A client flushes the export when it shuts
//! down; [`shutdown`] at the end of `main` sends what is left. On wasm32
//! there is no OTLP export.

use std::fmt;

use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::{EnvFilter, Layer, Registry};

pub use crate::log_format::{LogFormat, ParseLogFormatError};

#[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
mod otlp;
#[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
pub use self::otlp::{flush, meter_sink, shutdown};
#[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
pub use rda_http::otlp::Sampler;

/// The filter used when neither [`Telemetry::filter`] nor `RUST_LOG` sets
/// one: warnings and errors from everything, and RDA's own lifecycle
/// messages (connections, command sync) at INFO.
pub const DEFAULT_FILTER: &str = "warn,rda=info";

/// The filter of the spans exported over OTLP when
/// [`Telemetry::trace_filter`] sets none: RDA's event dispatch,
/// interaction handler and REST request spans (some of them at DEBUG),
/// the INFO spans of everything RDA runs, and warnings and errors from
/// everything else as span events. Independent of the log filter.
pub const DEFAULT_TRACE_FILTER: &str = "warn,rda=info,rda::executor=debug,rda_http::client=debug";

/// A layer of the subscriber `init_with` builds.
type BoxedLayer = Box<dyn Layer<Registry> + Send + Sync>;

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
    #[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
    otlp: otlp::OtlpSettings,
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
            #[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
            otlp: otlp::OtlpSettings::new(),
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

    /// The settings of [`text`](Self::text), [`pretty`](Self::pretty) or
    /// [`json`](Self::json).
    fn formatted(format: LogFormat) -> Self {
        match format {
            LogFormat::Text => Self::text(),
            LogFormat::Pretty => Self::pretty(),
            LogFormat::Json => Self::json(),
        }
    }

    /// The format named by the `RDA_LOG_FORMAT` environment variable:
    /// `text` (the default when it is unset), `pretty` or `json`.
    ///
    /// With the `otel-033` feature it also reads the standard
    /// OpenTelemetry variables: `OTEL_EXPORTER_OTLP_ENDPOINT` turns on
    /// [OTLP export](Self::otlp) to that base URL, `OTEL_SERVICE_NAME`
    /// sets the [service name](Self::service_name),
    /// `OTEL_TRACES_SAMPLER` with `OTEL_TRACES_SAMPLER_ARG` set the
    /// [sampler](Self::sampler) (see [`Sampler::parse`] for the values),
    /// `OTEL_TRACES_EXPORTER`, `OTEL_METRICS_EXPORTER` and
    /// `OTEL_LOGS_EXPORTER` (`otlp` or `none`) turn
    /// [span](Self::without_otlp_traces), [metric](Self::without_otlp_metrics) and
    /// [log export](Self::without_otlp_logs) on or off, and
    /// `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` sets the
    /// [logs URL](Self::otlp_logs_endpoint). The exporter itself reads
    /// `OTEL_EXPORTER_OTLP_HEADERS`, `name=value` pairs separated by commas:
    /// the API key of a hosted collector goes there.
    ///
    /// # Errors
    ///
    /// [`TelemetryError`] when `RDA_LOG_FORMAT` holds another value, or
    /// (with `otel-033`) `OTEL_TRACES_SAMPLER` names a sampler that is not
    /// supported, `OTEL_TRACES_SAMPLER_ARG` is not a ratio from 0 to 1, or
    /// `OTEL_TRACES_EXPORTER`, `OTEL_METRICS_EXPORTER` or
    /// `OTEL_LOGS_EXPORTER` is neither `otlp` nor `none`.
    pub fn from_env() -> Result<Self, TelemetryError> {
        Self::from_variables(&|name| std::env::var(name).ok())
    }

    /// [`from_env`](Self::from_env) with the variables `variable` looks up.
    fn from_variables(variable: &dyn Fn(&str) -> Option<String>) -> Result<Self, TelemetryError> {
        let telemetry = match variable("RDA_LOG_FORMAT") {
            Some(value) if !value.trim().is_empty() => match value.parse() {
                Ok(format) => Self::formatted(format),
                Err(_) => return Err(TelemetryError(Kind::Format(value))),
            },
            _ => Self::text(),
        };
        #[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
        let telemetry = {
            let set = |name| variable(name).filter(|value| !value.trim().is_empty());
            let mut telemetry = telemetry;
            if let Some(endpoint) = set("OTEL_EXPORTER_OTLP_ENDPOINT") {
                telemetry = telemetry.otlp(endpoint);
            }
            if let Some(name) = set("OTEL_SERVICE_NAME") {
                telemetry = telemetry.service_name(name);
            }
            if let Some(name) = set("OTEL_TRACES_SAMPLER") {
                let argument = variable("OTEL_TRACES_SAMPLER_ARG");
                let sampler = Sampler::parse(&name, argument.as_deref())
                    .map_err(|error| TelemetryError(Kind::Otlp(error.to_string())))?;
                telemetry = telemetry.sampler(sampler);
            }
            if let Some(name) = set("OTEL_TRACES_EXPORTER") {
                telemetry = telemetry.without_otlp_traces_if(!exported(
                    "OTEL_TRACES_EXPORTER",
                    "span",
                    &name,
                )?);
            }
            if let Some(name) = set("OTEL_METRICS_EXPORTER") {
                telemetry = telemetry.without_otlp_metrics_if(!exported(
                    "OTEL_METRICS_EXPORTER",
                    "metric",
                    &name,
                )?);
            }
            if let Some(name) = set("OTEL_LOGS_EXPORTER") {
                telemetry =
                    telemetry.without_otlp_logs_if(!exported("OTEL_LOGS_EXPORTER", "log", &name)?);
            }
            if let Some(url) = set("OTEL_EXPORTER_OTLP_LOGS_ENDPOINT") {
                telemetry = telemetry.otlp_logs_endpoint(url);
            }
            telemetry
        };
        Ok(telemetry)
    }

    /// The format and filter of a [`Config`](crate::config::Config):
    /// `log_format` (`RDA_LOG_FORMAT`, `--log-format`; text when unset) and
    /// `log_filter` (`RUST_LOG`, `--log-filter`; when unset, `RUST_LOG`
    /// and then [`DEFAULT_FILTER`] as usual). The configuration already
    /// checked the format.
    ///
    /// Nothing else is read: unlike [`from_env`](Self::from_env), this does
    /// not look at the `OTEL_*` variables, so a program that exports to
    /// OpenTelemetry sets the endpoint and the rest with the methods of this
    /// type, or uses `from_env`.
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
        let telemetry = Self::formatted(config.log_format().unwrap_or_default());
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

    /// Leaves out the name of the module that logged a line. By default each
    /// line has it.
    pub fn without_targets(self) -> Self {
        self.without_targets_if(true)
    }

    /// Leaves the module names out if `condition` is true and writes them (the
    /// default) if it is false.
    pub fn without_targets_if(mut self, condition: bool) -> Self {
        self.targets = !condition;
        self
    }

    /// The format.
    pub fn format(&self) -> LogFormat {
        self.format
    }

    /// Exports to the OpenTelemetry collector at `endpoint` over
    /// OTLP/HTTP with protobuf bodies (feature `otel-033`).
    ///
    /// `endpoint` is the collector's base URL, as in the standard
    /// `OTEL_EXPORTER_OTLP_ENDPOINT` variable, such as
    /// `http://localhost:4318` (the OTLP/HTTP port): metrics go to
    /// `{endpoint}/v1/metrics`, spans to `{endpoint}/v1/traces` and log
    /// records to `{endpoint}/v1/logs`. `https://` URLs use RDA's TLS
    /// settings.
    /// The URL is checked by [`init_with`].
    ///
    /// See the [module documentation](self#opentelemetry-export-feature-otel-033)
    /// for what is exported.
    #[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
    pub fn otlp(mut self, endpoint: impl Into<String>) -> Self {
        self.otlp.endpoint = Some(endpoint.into());
        self
    }

    /// The `service.name` resource attribute of everything exported over
    /// [OTLP](Self::otlp), such as `music-bot`: how the collector and
    /// its backends name the program. Without it the OpenTelemetry SDK
    /// uses `unknown_service`.
    #[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
    pub fn service_name(mut self, name: impl Into<String>) -> Self {
        self.otlp.service_name = Some(name.into());
        self
    }

    /// Adds a resource attribute to everything exported over
    /// [OTLP](Self::otlp), such as `deployment.environment` = `staging`
    /// or `service.instance.id` = the pod name. Use the OpenTelemetry
    /// semantic convention names where one fits. A later value for the
    /// same key wins.
    #[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
    pub fn resource_attribute(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.otlp.attributes.push((key.into(), value.into()));
        self
    }

    /// Does not export RDA's metrics over [OTLP](Self::otlp), for example when
    /// Prometheus scrapes `/metrics` instead. [`from_env`](Self::from_env) does
    /// this with `OTEL_METRICS_EXPORTER=none`.
    #[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
    pub fn without_otlp_metrics(self) -> Self {
        self.without_otlp_metrics_if(true)
    }

    /// Leaves the metrics out if `condition` is true and exports them (the
    /// default) if it is false.
    #[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
    pub fn without_otlp_metrics_if(mut self, condition: bool) -> Self {
        self.otlp.metrics = !condition;
        self
    }

    /// Does not export spans over [OTLP](Self::otlp); trace IDs are still made,
    /// carried and logged. [`from_env`](Self::from_env) does this with
    /// `OTEL_TRACES_EXPORTER=none`.
    #[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
    pub fn without_otlp_traces(self) -> Self {
        self.without_otlp_traces_if(true)
    }

    /// Leaves the spans out if `condition` is true and exports them (the
    /// default) if it is false.
    #[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
    pub fn without_otlp_traces_if(mut self, condition: bool) -> Self {
        self.otlp.traces = !condition;
        self
    }

    /// Does not export log records over [OTLP](Self::otlp), for example when a
    /// log shipper already collects the log lines; they are written either way.
    ///
    /// By default the events the [log filter](Self::filter) passes are exported,
    /// with the trace and span ID of the exported span they occur in.
    /// [`from_env`](Self::from_env) turns that off with
    /// `OTEL_LOGS_EXPORTER=none`.
    #[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
    pub fn without_otlp_logs(self) -> Self {
        self.without_otlp_logs_if(true)
    }

    /// Leaves the log records out if `condition` is true and exports them (the
    /// default) if it is false.
    #[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
    pub fn without_otlp_logs_if(mut self, condition: bool) -> Self {
        self.otlp.logs = !condition;
        self
    }

    /// The full URL log records are posted to, used as it is, instead of
    /// `{endpoint}/v1/logs` (as the standard
    /// `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` variable sets it), such as
    /// `http://log-collector:4318/v1/logs`. It takes effect only with
    /// [`otlp`](Self::otlp) set; metrics and spans still go to that base
    /// URL. Checked by [`init_with`].
    #[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
    pub fn otlp_logs_endpoint(mut self, url: impl Into<String>) -> Self {
        self.otlp.logs_endpoint = Some(url.into());
        self
    }

    /// How the traces exported over [OTLP](Self::otlp) are sampled
    /// (default: [`Sampler::parent_based_always_on`], every trace). See
    /// the [module documentation](self#opentelemetry-export-feature-otel-033)
    /// for where to sample in a split deployment.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::telemetry::{self, Sampler, Telemetry};
    ///
    /// # fn main() -> rda::Result {
    /// // A tenth of the traces that start in this process, and every
    /// // trace another process sampled.
    /// telemetry::init_with(
    ///     Telemetry::json()
    ///         .otlp("http://otel-collector:4318")
    ///         .sampler(Sampler::parent_based_ratio(0.1)),
    /// )?;
    /// # Ok(()) }
    /// ```
    #[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
    pub fn sampler(mut self, sampler: Sampler) -> Self {
        self.otlp.sampler = sampler;
        self
    }

    /// The filter of the spans exported over [OTLP](Self::otlp), in
    /// `RUST_LOG` syntax, instead of [`DEFAULT_TRACE_FILTER`]: it limits
    /// which spans (and which events, as span events) are exported,
    /// independently of the [log filter](Self::filter). Checked by
    /// [`init_with`].
    #[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
    pub fn trace_filter(mut self, directives: impl Into<String>) -> Self {
        self.otlp.trace_filter = Some(directives.into());
        self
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
        parse_filter(directives)
    }

    /// Builds the subscriber: the log lines, written to `writer`, and the
    /// `extra` layers (span and log export).
    fn build<W>(
        &self,
        writer: W,
        extra: Vec<BoxedLayer>,
    ) -> Result<Box<dyn tracing::Subscriber + Send + Sync>, TelemetryError>
    where
        W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
    {
        let filter = self.effective_filter()?;
        let ansi = self
            .ansi
            .unwrap_or_else(|| std::io::IsTerminal::is_terminal(&std::io::stderr()));
        let lines = tracing_subscriber::fmt::layer()
            .with_writer(writer)
            .with_ansi(ansi)
            .with_target(self.targets);
        // Reading the system time panics on this target.
        #[cfg(target_arch = "wasm32")]
        let lines = lines.without_time();
        let lines = match self.format {
            LogFormat::Text => lines.with_filter(filter).boxed(),
            LogFormat::Pretty => lines.pretty().with_filter(filter).boxed(),
            LogFormat::Json => lines
                .json()
                .with_current_span(true)
                .with_span_list(true)
                .with_filter(filter)
                .boxed(),
        };
        let mut layers = vec![lines];
        layers.extend(extra);
        Ok(Box::new(Registry::default().with(layers)))
    }
}

/// Whether a signal is exported, by a value of its exporter `variable`
/// (such as `OTEL_LOGS_EXPORTER`): `otlp` or `none`. `signal` names what
/// `none` turns off in the error (`span`, `metric` or `log`).
#[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
fn exported(variable: &str, signal: &str, name: &str) -> Result<bool, TelemetryError> {
    match name.trim().to_ascii_lowercase().as_str() {
        "otlp" => Ok(true),
        "none" => Ok(false),
        _ => Err(TelemetryError(Kind::Otlp(format!(
            "{variable} is `{}`; use `otlp`, or `none` to turn {signal} export off",
            name.trim()
        )))),
    }
}

/// `directives` as a filter.
fn parse_filter(directives: String) -> Result<EnvFilter, TelemetryError> {
    EnvFilter::try_new(&directives)
        .map_err(|error| TelemetryError(Kind::Filter(directives, error.to_string())))
}

/// Installs the process-wide log subscriber with the format from
/// `RDA_LOG_FORMAT` and the filter from `RUST_LOG` (see
/// [`Telemetry::from_env`] and [`DEFAULT_FILTER`]), writing to standard
/// error.
///
/// On wasm32 the lines carry no time, and standard error usually leads
/// nowhere: in a Cloudflare Worker, use `rda::workers::init_logs` instead.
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
/// With [OTLP export](Telemetry::otlp) (feature `otel-033`) it also
/// starts the exporters, adds the span and log export layers, and
/// installs the
/// OpenTelemetry global meter and tracer providers and the W3C trace
/// context propagator; see the [module documentation](self).
///
/// # Errors
///
/// [`TelemetryError`] for an invalid log or trace filter, an OTLP
/// endpoint that is not a valid URL, or when a subscriber is already
/// installed (by an earlier call or by other code). Nothing is installed
/// then.
pub fn init_with(telemetry: Telemetry) -> Result<(), TelemetryError> {
    #[cfg(not(all(feature = "otel-033", not(target_arch = "wasm32"))))]
    let subscriber = telemetry.build(std::io::stderr, Vec::new())?;
    #[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
    let (subscriber, pipeline) = {
        let trace_filter = parse_filter(
            telemetry
                .otlp
                .trace_filter
                .clone()
                .unwrap_or_else(|| DEFAULT_TRACE_FILTER.to_owned()),
        )?;
        // The exported log records follow the log lines' filter.
        let log_filter = telemetry.effective_filter()?;
        let pipeline = otlp::Pipeline::start(&telemetry.otlp)?;
        let layers = pipeline.as_ref().map_or_else(Vec::new, |pipeline| {
            let spans = pipeline.layer(trace_filter);
            let logs = pipeline.log_layer(log_filter);
            spans.into_iter().chain(logs).collect()
        });
        match telemetry.build(std::io::stderr, layers) {
            Ok(subscriber) => (subscriber, pipeline),
            Err(error) => {
                if let Some(pipeline) = pipeline {
                    pipeline.discard();
                }
                return Err(error);
            }
        }
    };
    let installed = tracing::subscriber::set_global_default(subscriber)
        .map_err(|_| TelemetryError(Kind::AlreadySet));
    #[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
    if let Some(pipeline) = pipeline {
        match installed {
            Ok(()) => pipeline.install(),
            Err(_) => pipeline.discard(),
        }
    }
    installed
}

/// The log subscriber (or OTLP export) could not be installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TelemetryError(Kind);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    Format(String),
    Filter(String, String),
    AlreadySet,
    #[cfg_attr(
        not(all(feature = "otel-033", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    Otlp(String),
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
            Kind::Otlp(error) => f.write_str(error),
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
        let subscriber = telemetry.build(buffer.clone(), Vec::new()).unwrap();
        crate::test_logs::with_default(subscriber, || {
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

    #[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
    #[test]
    fn the_standard_variables_set_the_export_and_the_sampler() {
        let variables = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_owned())
            }
        };
        let telemetry = Telemetry::from_variables(&variables(&[
            ("RDA_LOG_FORMAT", "json"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://collector:4318"),
            ("OTEL_SERVICE_NAME", "music-bot"),
            ("OTEL_TRACES_SAMPLER", "parentbased_traceidratio"),
            ("OTEL_TRACES_SAMPLER_ARG", "0.25"),
            ("OTEL_LOGS_EXPORTER", " None "),
            (
                "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT",
                "http://log-collector:4318/v1/logs",
            ),
        ]))
        .unwrap();
        assert_eq!(
            telemetry,
            Telemetry::json()
                .otlp("http://collector:4318")
                .service_name("music-bot")
                .sampler(Sampler::parent_based_ratio(0.25))
                .without_otlp_logs()
                .otlp_logs_endpoint("http://log-collector:4318/v1/logs")
        );
        let logs = Telemetry::from_variables(&variables(&[("OTEL_LOGS_EXPORTER", "otlp")]));
        assert_eq!(logs.unwrap(), Telemetry::text());
        let error = Telemetry::from_variables(&variables(&[("OTEL_LOGS_EXPORTER", "console")]))
            .unwrap_err();
        assert!(error.to_string().contains("`console`"), "{error}");
        let off = Telemetry::from_variables(&variables(&[
            ("OTEL_TRACES_EXPORTER", "NONE"),
            ("OTEL_METRICS_EXPORTER", " none"),
        ]))
        .unwrap();
        assert_eq!(
            off,
            Telemetry::text()
                .without_otlp_traces()
                .without_otlp_metrics()
        );
        let on = Telemetry::from_variables(&variables(&[
            ("OTEL_TRACES_EXPORTER", "otlp"),
            ("OTEL_METRICS_EXPORTER", ""),
        ]));
        assert_eq!(on.unwrap(), Telemetry::text());
        let error = Telemetry::from_variables(&variables(&[("OTEL_TRACES_EXPORTER", "zipkin")]))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("OTEL_TRACES_EXPORTER is `zipkin`"),
            "{error}"
        );
        assert!(error.contains("span export off"), "{error}");
        let error =
            Telemetry::from_variables(&variables(&[("OTEL_METRICS_EXPORTER", "prometheus")]))
                .unwrap_err()
                .to_string();
        assert!(
            error.contains("OTEL_METRICS_EXPORTER is `prometheus`"),
            "{error}"
        );
        let plain = Telemetry::from_variables(&variables(&[("OTEL_TRACES_SAMPLER", " ")])).unwrap();
        assert_eq!(plain, Telemetry::text());
        let error =
            Telemetry::from_variables(&variables(&[("OTEL_TRACES_SAMPLER", "xray")])).unwrap_err();
        assert!(
            error.to_string().contains("`xray` is not supported"),
            "{error}"
        );
        let error = Telemetry::from_variables(&variables(&[
            ("OTEL_TRACES_SAMPLER", "traceidratio"),
            ("OTEL_TRACES_SAMPLER_ARG", "2"),
        ]))
        .unwrap_err();
        assert!(error.to_string().contains("from 0 to 1"), "{error}");
    }

    #[test]
    fn invalid_settings_are_explained() {
        let error = Telemetry::text()
            .filter("rda=loud")
            .build(Buffer::default(), Vec::new())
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
