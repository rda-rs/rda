//! OpenTelemetry export over OTLP/HTTP (feature `otel-033`, native targets).
//!
//! The building blocks behind `rda::telemetry`'s OTLP export and the
//! `rda-proxy` binaries' export: an [`OtlpPipeline`] holds the
//! OpenTelemetry 0.33 meter, tracer and logger providers that send
//! metrics, spans and log records to a collector, as protobuf over HTTP,
//! through this crate's own
//! [`ReqwestTransport`] (so with RDA's TLS settings and no second HTTP
//! client). A bot does not use this module directly: `rda::telemetry`
//! sets it up in one call.
//!
//! ```no_run
//! use rda_http::otlp::{OtlpConfig, OtlpPipeline, Sampler};
//! use tracing_subscriber::layer::SubscriberExt as _;
//!
//! # fn main() -> Result<(), rda_http::otlp::OtlpError> {
//! let config = OtlpConfig::new("http://localhost:4318")
//!     .service_name("my-service")
//!     .sampler(Sampler::parent_based_ratio(0.25));
//! let pipeline = OtlpPipeline::start(&config)?;
//! let subscriber = tracing_subscriber::registry()
//!     .with(pipeline.layer("my-service"))
//!     .with(pipeline.log_layer());
//! tracing::subscriber::with_default(subscriber, || {
//!     let _span = tracing::info_span!("work").entered();
//!     // Exported as a log record carrying the trace and span ID of `work`.
//!     tracing::info!(guild = 42, "joined");
//! });
//! pipeline.shutdown();
//! # Ok(()) }
//! ```
//!
//! Nothing here installs process-wide state: the providers are returned
//! to the caller, who decides whether to install them as OpenTelemetry's
//! global providers.
//!
//! The OpenTelemetry SDK runs its batch span and log processors and its
//! periodic metric reader on threads of its own; their requests are
//! driven by a small runtime on one further thread (`rda-otlp`), shared
//! by all three signals and stopped when the pipeline is dropped.
//!
//! # Logs
//!
//! [`OtlpPipeline::log_layer`] turns `tracing` events into OTLP log
//! records (through `opentelemetry-appender-tracing`): the message, the
//! level as severity, the target, and the event's fields as attributes.
//! An event inside a span that [`OtlpPipeline::layer`] exports carries
//! that span's trace and span ID, so a backend links the log record to
//! its trace; an event outside such a span carries none. Events that the
//! export itself causes (the HTTP client's own logging while it sends a
//! batch) are never exported, so the export cannot feed itself.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use opentelemetry::KeyValue;
use opentelemetry::trace::{
    SpanContext, SpanId, TraceContextExt as _, TraceFlags, TraceId, TraceState, TracerProvider as _,
};
use opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge;
use opentelemetry_http::{Bytes, HttpClient, HttpError, Request, Response};
use opentelemetry_otlp::{
    LogExporter, MetricExporter, SpanExporter, WithExportConfig as _, WithHttpConfig as _,
};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::logs::{SdkLogger, SdkLoggerProvider};
use opentelemetry_sdk::metrics::SdkMeterProvider;
use opentelemetry_sdk::trace::{SdkTracerProvider, Tracer};
use rda_base::trace::TraceContext;
use tracing_opentelemetry::{OpenTelemetryLayer, OpenTelemetrySpanExt as _};
use tracing_subscriber::registry::LookupSpan;

use crate::transport::{
    ReqwestTransport, Transport, TransportConfig, TransportError, TransportErrorKind,
};

/// How traces are sampled: which traces the tracer records and exports.
///
/// A sampler decides for every new trace (a root span); with
/// [parent-based](Self::parent_based_ratio) sampling a span that continues
/// a trace from another process follows the decision that process made,
/// carried in the sampled flag of its `traceparent`. A gateway proxy that
/// samples 10% of the events it receives thereby makes the workers export
/// exactly the spans of those events.
///
/// The default is [`parent_based_always_on`](Self::parent_based_always_on),
/// the OpenTelemetry default. [`from_env`](Self::from_env) reads the
/// standard `OTEL_TRACES_SAMPLER` and `OTEL_TRACES_SAMPLER_ARG` variables.
///
/// A trace that is not sampled still gets IDs, which are still carried to
/// other processes and written to log lines; its spans are only not
/// exported.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sampler {
    root: Root,
    parent_based: bool,
}

// The ratio is never NaN (the constructors replace it), so `PartialEq` is
// reflexive.
impl Eq for Sampler {}

/// The decision for a span without a parent (or for every span when the
/// sampler is not parent-based).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Root {
    AlwaysOn,
    AlwaysOff,
    /// The fraction of trace IDs sampled, in `0.0..=1.0`.
    Ratio(f64),
}

impl Default for Sampler {
    fn default() -> Self {
        Self::parent_based_always_on()
    }
}

/// `ratio` limited to `0.0..=1.0`, with NaN as `1.0`.
fn clamp_ratio(ratio: f64) -> f64 {
    if ratio.is_nan() {
        1.0
    } else {
        ratio.clamp(0.0, 1.0)
    }
}

impl Sampler {
    /// Records every span, whatever the parent decided
    /// (`OTEL_TRACES_SAMPLER=always_on`).
    pub fn always_on() -> Self {
        Self {
            root: Root::AlwaysOn,
            parent_based: false,
        }
    }

    /// Records nothing, whatever the parent decided
    /// (`OTEL_TRACES_SAMPLER=always_off`).
    pub fn always_off() -> Self {
        Self {
            root: Root::AlwaysOff,
            parent_based: false,
        }
    }

    /// Records the fraction `ratio` of traces, chosen by trace ID, whatever
    /// the parent decided (`OTEL_TRACES_SAMPLER=traceidratio`). `ratio` is
    /// limited to `0.0..=1.0`; NaN counts as `1.0`.
    ///
    /// Prefer [`parent_based_ratio`](Self::parent_based_ratio) in a
    /// process that continues traces from others.
    pub fn trace_id_ratio(ratio: f64) -> Self {
        Self {
            root: Root::Ratio(clamp_ratio(ratio)),
            parent_based: false,
        }
    }

    /// Follows the parent's decision; records every new trace
    /// (`OTEL_TRACES_SAMPLER=parentbased_always_on`, the default).
    pub fn parent_based_always_on() -> Self {
        Self {
            root: Root::AlwaysOn,
            parent_based: true,
        }
    }

    /// Follows the parent's decision; records no new trace
    /// (`OTEL_TRACES_SAMPLER=parentbased_always_off`): only traces that
    /// another process sampled are exported.
    pub fn parent_based_always_off() -> Self {
        Self {
            root: Root::AlwaysOff,
            parent_based: true,
        }
    }

    /// Follows the parent's decision; records the fraction `ratio` of new
    /// traces, chosen by trace ID
    /// (`OTEL_TRACES_SAMPLER=parentbased_traceidratio`). `ratio` is limited
    /// to `0.0..=1.0`; NaN counts as `1.0`.
    ///
    /// The usual choice to export a share of the traffic: the process
    /// where a trace starts (the gateway proxy, for events) decides, and
    /// every other process follows.
    pub fn parent_based_ratio(ratio: f64) -> Self {
        Self {
            root: Root::Ratio(clamp_ratio(ratio)),
            parent_based: true,
        }
    }

    /// The sampler named by `name` and `argument`, the values of the
    /// standard `OTEL_TRACES_SAMPLER` and `OTEL_TRACES_SAMPLER_ARG`
    /// variables.
    ///
    /// `name` is one of `always_on`, `always_off`, `traceidratio`,
    /// `parentbased_always_on`, `parentbased_always_off` and
    /// `parentbased_traceidratio` (case and surrounding spaces do not
    /// matter). The ratio samplers take `argument` as their ratio, a number
    /// from `0` to `1` (`1` when it is `None` or blank); the others ignore
    /// it, as the OpenTelemetry specification says.
    ///
    /// # Errors
    ///
    /// [`OtlpError`] for another name (the remote samplers
    /// `jaeger_remote`, `parentbased_jaeger_remote` and `xray` are not
    /// supported), or for a ratio that is not a number from 0 to 1. Unlike
    /// the OpenTelemetry SDK, which falls back to its default with a
    /// warning, a wrong setting is refused, so it is noticed.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::otlp::Sampler;
    ///
    /// let sampler = Sampler::parse("parentbased_traceidratio", Some("0.1")).unwrap();
    /// assert_eq!(sampler, Sampler::parent_based_ratio(0.1));
    /// assert!(Sampler::parse("xray", None).is_err());
    /// ```
    pub fn parse(name: &str, argument: Option<&str>) -> Result<Self, OtlpError> {
        let ratio = || -> Result<f64, OtlpError> {
            let Some(text) = argument.map(str::trim).filter(|text| !text.is_empty()) else {
                return Ok(1.0);
            };
            text.parse::<f64>()
                .ok()
                .filter(|ratio| (0.0..=1.0).contains(ratio))
                .ok_or_else(|| OtlpError(Kind::SamplerArgument(text.to_owned())))
        };
        match name.trim().to_ascii_lowercase().as_str() {
            "always_on" => Ok(Self::always_on()),
            "always_off" => Ok(Self::always_off()),
            "traceidratio" => Ok(Self::trace_id_ratio(ratio()?)),
            "parentbased_always_on" => Ok(Self::parent_based_always_on()),
            "parentbased_always_off" => Ok(Self::parent_based_always_off()),
            "parentbased_traceidratio" => Ok(Self::parent_based_ratio(ratio()?)),
            _ => Err(OtlpError(Kind::Sampler(name.trim().to_owned()))),
        }
    }

    /// The sampler named by the `OTEL_TRACES_SAMPLER` and
    /// `OTEL_TRACES_SAMPLER_ARG` environment variables (see
    /// [`parse`](Self::parse)); `None` when `OTEL_TRACES_SAMPLER` is unset
    /// or blank.
    ///
    /// # Errors
    ///
    /// [`OtlpError`] as for [`parse`](Self::parse).
    pub fn from_env() -> Result<Option<Self>, OtlpError> {
        let Some(name) = std::env::var("OTEL_TRACES_SAMPLER")
            .ok()
            .filter(|name| !name.trim().is_empty())
        else {
            return Ok(None);
        };
        let argument = std::env::var("OTEL_TRACES_SAMPLER_ARG").ok();
        Self::parse(&name, argument.as_deref()).map(Some)
    }

    /// Whether a span with a parent follows the parent's decision.
    pub fn is_parent_based(&self) -> bool {
        self.parent_based
    }

    /// The fraction of new traces recorded: `1.0` for the always-on
    /// samplers, `0.0` for the always-off ones.
    pub fn ratio(&self) -> f64 {
        match self.root {
            Root::AlwaysOn => 1.0,
            Root::AlwaysOff => 0.0,
            Root::Ratio(ratio) => ratio,
        }
    }

    /// The OpenTelemetry SDK's sampler.
    fn to_sdk(self) -> opentelemetry_sdk::trace::Sampler {
        use opentelemetry_sdk::trace::Sampler as Sdk;
        let root = match self.root {
            Root::AlwaysOn => Sdk::AlwaysOn,
            Root::AlwaysOff => Sdk::AlwaysOff,
            Root::Ratio(ratio) => Sdk::TraceIdRatioBased(ratio),
        };
        if self.parent_based {
            Sdk::ParentBased(Box::new(root))
        } else {
            root
        }
    }
}

/// The settings of an [`OtlpPipeline`]: where to export, what, and the
/// resource that names the program.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use]
pub struct OtlpConfig {
    endpoint: String,
    service_name: Option<String>,
    attributes: Vec<(String, String)>,
    metrics: bool,
    traces: bool,
    logs: bool,
    logs_endpoint: Option<String>,
    sampler: Sampler,
}

impl OtlpConfig {
    /// Export to the collector at `endpoint`, its base URL as in the
    /// standard `OTEL_EXPORTER_OTLP_ENDPOINT` variable, such as
    /// `http://localhost:4318` (the OTLP/HTTP port): metrics go to
    /// `{endpoint}/v1/metrics`, spans to `{endpoint}/v1/traces` and log
    /// records to `{endpoint}/v1/logs`. `https://` URLs use RDA's TLS
    /// settings. All three signals are exported, spans sampled by the
    /// default [`Sampler`]. The URL is checked by [`OtlpPipeline::start`].
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            service_name: None,
            attributes: Vec::new(),
            metrics: true,
            traces: true,
            logs: true,
            logs_endpoint: None,
            sampler: Sampler::default(),
        }
    }

    /// The `service.name` resource attribute of everything exported, such
    /// as `music-bot`: how the collector and its backends name the
    /// program. Without it the OpenTelemetry SDK uses
    /// `OTEL_SERVICE_NAME`, or else `unknown_service`.
    pub fn service_name(mut self, name: impl Into<String>) -> Self {
        self.service_name = Some(name.into());
        self
    }

    /// Adds a resource attribute to everything exported, such as
    /// `deployment.environment` = `staging`. A later value for the same
    /// key wins.
    pub fn resource_attribute(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.attributes.push((key.into(), value.into()));
        self
    }

    /// Does not export metrics. By default they are exported.
    pub fn without_metrics(self) -> Self {
        self.without_metrics_if(true)
    }

    /// Leaves metrics out if `condition` is true and exports them (the default)
    /// if it is false.
    pub fn without_metrics_if(mut self, condition: bool) -> Self {
        self.metrics = !condition;
        self
    }

    /// Does not export spans. By default they are exported.
    pub fn without_traces(self) -> Self {
        self.without_traces_if(true)
    }

    /// Leaves spans out if `condition` is true and exports them (the default)
    /// if it is false.
    pub fn without_traces_if(mut self, condition: bool) -> Self {
        self.traces = !condition;
        self
    }

    /// Does not export log records. By default they are exported; see
    /// [`OtlpPipeline::log_layer`].
    pub fn without_logs(self) -> Self {
        self.without_logs_if(true)
    }

    /// Leaves log records out if `condition` is true and exports them (the default)
    /// if it is false.
    pub fn without_logs_if(mut self, condition: bool) -> Self {
        self.logs = !condition;
        self
    }

    /// Applies a value of the standard `OTEL_LOGS_EXPORTER` variable:
    /// `otlp` exports log records (the default), `none` turns their
    /// export off. Case and surrounding spaces do not matter; a blank
    /// value changes nothing.
    ///
    /// # Errors
    ///
    /// [`OtlpError`] for another value, such as `console`: RDA exports
    /// log records over OTLP only (log lines on standard error are
    /// written by the `tracing` subscriber, not by this exporter).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::otlp::OtlpConfig;
    ///
    /// let config = OtlpConfig::new("http://localhost:4318");
    /// assert_eq!(
    ///     config.clone().logs_exporter("none").unwrap(),
    ///     config.clone().without_logs()
    /// );
    /// assert!(config.logs_exporter("console").is_err());
    /// ```
    pub fn logs_exporter(self, name: &str) -> Result<Self, OtlpError> {
        Ok(match exporter(Signal::Logs, name)? {
            Some(exported) => self.without_logs_if(!exported),
            None => self,
        })
    }

    /// Applies a value of the standard `OTEL_TRACES_EXPORTER` variable:
    /// `otlp` exports spans (the default), `none` turns their export off.
    /// Case and surrounding spaces do not matter; a blank value changes
    /// nothing.
    ///
    /// # Errors
    ///
    /// [`OtlpError`] for another value, such as `console` or `zipkin`:
    /// RDA exports spans over OTLP only.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::otlp::OtlpConfig;
    ///
    /// let config = OtlpConfig::new("http://localhost:4318");
    /// assert_eq!(
    ///     config.clone().traces_exporter("none").unwrap(),
    ///     config.clone().without_traces()
    /// );
    /// assert!(config.traces_exporter("zipkin").is_err());
    /// ```
    pub fn traces_exporter(self, name: &str) -> Result<Self, OtlpError> {
        Ok(match exporter(Signal::Traces, name)? {
            Some(exported) => self.without_traces_if(!exported),
            None => self,
        })
    }

    /// Applies a value of the standard `OTEL_METRICS_EXPORTER` variable:
    /// `otlp` exports metrics (the default), `none` turns their export
    /// off, for example when Prometheus scrapes `/metrics` instead. Case
    /// and surrounding spaces do not matter; a blank value changes
    /// nothing.
    ///
    /// # Errors
    ///
    /// [`OtlpError`] for another value, such as `prometheus` or
    /// `console`: RDA exports metrics over OTLP only (Prometheus scrapes
    /// the `/metrics` endpoint, which is served either way).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::otlp::OtlpConfig;
    ///
    /// let config = OtlpConfig::new("http://localhost:4318");
    /// assert_eq!(
    ///     config.clone().metrics_exporter("none").unwrap(),
    ///     config.clone().without_metrics()
    /// );
    /// assert!(config.metrics_exporter("prometheus").is_err());
    /// ```
    pub fn metrics_exporter(self, name: &str) -> Result<Self, OtlpError> {
        Ok(match exporter(Signal::Metrics, name)? {
            Some(exported) => self.without_metrics_if(!exported),
            None => self,
        })
    }

    /// The full URL log records are posted to, used as it is, instead of
    /// `{endpoint}/v1/logs`: what the standard
    /// `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` variable sets, such as
    /// `http://log-collector:4318/v1/logs`. Metrics and spans still go to
    /// the [base URL](Self::new). Checked by [`OtlpPipeline::start`].
    pub fn logs_endpoint(mut self, url: impl Into<String>) -> Self {
        self.logs_endpoint = Some(url.into());
        self
    }

    /// How traces are sampled; see [`Sampler`].
    pub fn sampler(mut self, sampler: Sampler) -> Self {
        self.sampler = sampler;
        self
    }

    /// The collector's base URL.
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// The URL of one signal's endpoint: the base URL with `/v1/{signal}`
    /// appended, as the OTLP/HTTP specification names them (the SDK takes
    /// an endpoint given in code as it is).
    fn signal_url(&self, signal: &str) -> String {
        format!("{}/v1/{signal}", self.endpoint.trim_end_matches('/'))
    }

    /// The URL log records are posted to.
    fn logs_url(&self) -> String {
        match &self.logs_endpoint {
            Some(url) => url.trim().to_owned(),
            None => self.signal_url("logs"),
        }
    }

    /// The resource every exported metric, span and log record carries.
    fn resource(&self) -> Resource {
        let mut resource = Resource::builder();
        if let Some(name) = &self.service_name {
            resource = resource.with_service_name(name.clone());
        }
        resource
            .with_attributes(
                self.attributes
                    .iter()
                    .map(|(key, value)| KeyValue::new(key.clone(), value.clone())),
            )
            .build()
    }
}

/// The meter, tracer and logger providers of one [`OtlpConfig`],
/// exporting to its collector. Dropping it stops nothing on its own: call
/// [`shutdown`](Self::shutdown) to send what is left.
#[derive(Debug)]
pub struct OtlpPipeline {
    meter: Option<SdkMeterProvider>,
    tracer: Option<SdkTracerProvider>,
    logger: Option<SdkLoggerProvider>,
}

/// The `tracing` layer of [`OtlpPipeline::log_layer`], which turns
/// `tracing` events into OTLP log records.
pub type LogLayer = OpenTelemetryTracingBridge<SdkLoggerProvider, SdkLogger>;

impl OtlpPipeline {
    /// Builds the providers of `config` and starts their export threads.
    /// Nothing is installed globally.
    ///
    /// # Errors
    ///
    /// [`OtlpError`] when the endpoint is not a valid URL or the export
    /// threads or HTTP client cannot be started.
    pub fn start(config: &OtlpConfig) -> Result<Self, OtlpError> {
        let failed = |error: opentelemetry_otlp::ExporterBuildError| {
            OtlpError(Kind::Build(error.to_string()))
        };
        let resource = config.resource();
        // One client (and thread) for all signals.
        let client = OtlpClient::new()?;
        let meter = if config.metrics {
            let exporter = MetricExporter::builder()
                .with_http()
                .with_http_client(client.clone())
                .with_endpoint(config.signal_url("metrics"))
                .build()
                .map_err(failed)?;
            Some(
                SdkMeterProvider::builder()
                    .with_periodic_exporter(exporter)
                    .with_resource(resource.clone())
                    .build(),
            )
        } else {
            None
        };
        let tracer = if config.traces {
            let exporter = SpanExporter::builder()
                .with_http()
                .with_http_client(client.clone())
                .with_endpoint(config.signal_url("traces"))
                .build()
                .map_err(failed)?;
            Some(
                SdkTracerProvider::builder()
                    .with_batch_exporter(exporter)
                    // Set in every case: the SDK would otherwise read
                    // `OTEL_TRACES_SAMPLER` itself, with other rules.
                    .with_sampler(config.sampler.to_sdk())
                    .with_resource(resource.clone())
                    .build(),
            )
        } else {
            None
        };
        let logger = if config.logs {
            let exporter = LogExporter::builder()
                .with_http()
                .with_http_client(client)
                .with_endpoint(config.logs_url())
                .build()
                .map_err(failed)?;
            Some(
                SdkLoggerProvider::builder()
                    // The batch processor reads the standard `OTEL_BLRP_*`
                    // variables (queue size, batch size, delay, timeout).
                    .with_batch_exporter(exporter)
                    .with_resource(resource)
                    .build(),
            )
        } else {
            None
        };
        Ok(Self {
            meter,
            tracer,
            logger,
        })
    }

    /// The meter provider, when metrics are exported.
    pub fn meter_provider(&self) -> Option<&SdkMeterProvider> {
        self.meter.as_ref()
    }

    /// A meter of the instrumentation scope `scope` (such as `rda`) from
    /// the meter provider, for recording values to export; `None` when
    /// metrics are not exported.
    ///
    /// Give it to `rda_base::metrics::OtelMeterSink` (feature `otel-033`
    /// of rda-base) to export RDA's metrics through this pipeline. Values
    /// are sent every 60 seconds by default (the SDK reads
    /// `OTEL_METRIC_EXPORT_INTERVAL`, in milliseconds), and on
    /// [`flush`](Self::flush) and [`shutdown`](Self::shutdown).
    pub fn meter(&self, scope: &'static str) -> Option<opentelemetry::metrics::Meter> {
        use opentelemetry::metrics::MeterProvider as _;

        Some(self.meter.as_ref()?.meter(scope))
    }

    /// The tracer provider, when spans are exported.
    pub fn tracer_provider(&self) -> Option<&SdkTracerProvider> {
        self.tracer.as_ref()
    }

    /// A `tracing` layer that turns `tracing` spans into OpenTelemetry
    /// spans of the instrumentation scope `scope` (such as `rda`) for
    /// export; `None` when spans are not exported. Give it a per-layer
    /// filter to limit which spans are exported.
    pub fn layer<S>(&self, scope: &'static str) -> Option<OpenTelemetryLayer<S, Tracer>>
    where
        S: tracing::Subscriber + for<'span> LookupSpan<'span>,
    {
        let tracer = self.tracer.as_ref()?.tracer(scope);
        Some(tracing_opentelemetry::layer().with_tracer(tracer))
    }

    /// The logger provider, when log records are exported.
    pub fn logger_provider(&self) -> Option<&SdkLoggerProvider> {
        self.logger.as_ref()
    }

    /// A `tracing` layer that turns `tracing` events into OTLP log
    /// records for export; `None` when log records are not exported.
    ///
    /// A record holds the event's message as its body, its level as
    /// severity (TRACE to ERROR), its target, and its other fields as
    /// attributes. An event inside a span exported by
    /// [`layer`](Self::layer) (in the same subscriber) carries that
    /// span's trace and span ID; without span export, or outside any
    /// exported span, it carries none. Records are sent in batches (the
    /// SDK reads the standard `OTEL_BLRP_SCHEDULE_DELAY`,
    /// `OTEL_BLRP_MAX_QUEUE_SIZE`, `OTEL_BLRP_MAX_EXPORT_BATCH_SIZE` and
    /// `OTEL_BLRP_EXPORT_TIMEOUT` variables), and on
    /// [`flush`](Self::flush) and [`shutdown`](Self::shutdown).
    ///
    /// Give it a per-layer filter to limit which events are exported,
    /// usually the filter of the log lines. Events emitted while a batch
    /// is being sent (by the HTTP client, on the export's own threads)
    /// are left out, so the export does not log about itself.
    pub fn log_layer(&self) -> Option<LogLayer> {
        Some(OpenTelemetryTracingBridge::new(self.logger.as_ref()?))
    }

    /// Exports the metrics, spans and log records recorded so far,
    /// waiting until the collector answered or the export timed out. It
    /// blocks the calling thread: from async code, call it through
    /// `spawn_blocking`.
    pub fn flush(&self) {
        if let Some(tracer) = &self.tracer {
            let _ = tracer.force_flush();
        }
        if let Some(meter) = &self.meter {
            let _ = meter.force_flush();
        }
        if let Some(logger) = &self.logger {
            let _ = logger.force_flush();
        }
    }

    /// Exports what is left and stops the export; values recorded
    /// afterwards are dropped and a second call does nothing. It blocks
    /// the calling thread like [`flush`](Self::flush). Log records go
    /// last, so the ones written while spans and metrics are sent are
    /// still exported.
    pub fn shutdown(&self) {
        if let Some(tracer) = &self.tracer {
            let _ = tracer.shutdown();
        }
        if let Some(meter) = &self.meter {
            let _ = meter.shutdown();
        }
        if let Some(logger) = &self.logger {
            let _ = logger.shutdown();
        }
    }
}

/// Makes `parent` (a trace context received from another process) the
/// OpenTelemetry parent of `span` and returns the span's own context, so
/// the IDs carried on, logged and exported agree.
///
/// Returns `None` when no OpenTelemetry layer records `span` (none is
/// installed, or a filter left the span out); the caller then makes IDs
/// of its own ([`TraceContext::new_root`] or
/// [`new_child`](TraceContext::new_child)). Call it before `span` is
/// first entered. Without `parent` the span starts a new trace, sampled
/// as the layer's tracer decides.
pub fn adopt_span(span: &tracing::Span, parent: Option<TraceContext>) -> Option<TraceContext> {
    if span.is_disabled() {
        return None;
    }
    if let Some(parent) = parent {
        let remote = remote_context(parent);
        // Fails only when no OpenTelemetry layer records the span.
        let _ = span.set_parent(opentelemetry::Context::new().with_remote_span_context(remote));
    }
    let context = span.context();
    let own = context.span().span_context().clone();
    if !own.is_valid() {
        return None;
    }
    TraceContext::new(
        u128::from_be_bytes(own.trace_id().to_bytes()),
        u64::from_be_bytes(own.span_id().to_bytes()),
        own.is_sampled(),
    )
}

/// Adds a link from `span` to `linked`, a trace context of earlier work
/// that `span` follows from without being part of it: what OpenTelemetry
/// recommends for deferred work such as a queued job, which runs in a
/// trace of its own and points back to the trace that enqueued it.
///
/// Call it before `span` is first entered and before [`adopt_span`], so
/// the link is there when the span starts (a sampler sees it). It does
/// nothing when no OpenTelemetry layer records `span`.
pub fn link_span(span: &tracing::Span, linked: TraceContext) {
    span.add_link(remote_context(linked));
}

/// `context` as the span context of a span in another process.
fn remote_context(context: TraceContext) -> SpanContext {
    SpanContext::new(
        TraceId::from(context.trace_id()),
        SpanId::from(context.span_id()),
        TraceFlags::new(u8::from(context.is_sampled())),
        true,
        TraceState::default(),
    )
}

/// The signals an `OTEL_*_EXPORTER` variable names an exporter for.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Signal {
    Traces,
    Metrics,
    Logs,
}

/// Whether a value of an `OTEL_*_EXPORTER` variable for `signal` turns
/// export on (`otlp`) or off (`none`); `None` for a blank value.
fn exporter(signal: Signal, name: &str) -> Result<Option<bool>, OtlpError> {
    match name.trim().to_ascii_lowercase().as_str() {
        "" => Ok(None),
        "otlp" => Ok(Some(true)),
        "none" => Ok(Some(false)),
        _ => Err(OtlpError(Kind::Exporter(signal, name.trim().to_owned()))),
    }
}

/// OTLP export could not be set up, or a sampler or exporter setting is
/// wrong.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OtlpError(Kind);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    Build(String),
    Sampler(String),
    SamplerArgument(String),
    Exporter(Signal, String),
}

impl OtlpError {
    /// Whether the error is about the sampler setting rather than the
    /// export itself.
    pub fn is_sampler(&self) -> bool {
        matches!(self.0, Kind::Sampler(_) | Kind::SamplerArgument(_))
    }
}

impl fmt::Display for OtlpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Kind::Build(error) => write!(
                f,
                "OTLP export could not be set up ({error}); give the collector's base URL, such \
                 as `http://localhost:4318`"
            ),
            Kind::Sampler(name) => write!(
                f,
                "the trace sampler `{name}` is not supported; use always_on, always_off, \
                 traceidratio, parentbased_always_on, parentbased_always_off or \
                 parentbased_traceidratio"
            ),
            Kind::SamplerArgument(argument) => write!(
                f,
                "the sampling ratio `{argument}` is not a number from 0 to 1, such as `0.25`"
            ),
            Kind::Exporter(signal, name) => {
                let (kind, export) = match signal {
                    Signal::Traces => ("traces", "span"),
                    Signal::Metrics => ("metrics", "metric"),
                    Signal::Logs => ("logs", "log"),
                };
                write!(
                    f,
                    "the {kind} exporter `{name}` is not supported; use otlp, or none to turn \
                     {export} export off"
                )
            }
        }
    }
}

impl std::error::Error for OtlpError {}

/// The exporters' HTTP client: [`ReqwestTransport`], driven by a runtime
/// on a thread of its own, since the exporters run on the OpenTelemetry
/// SDK's threads, outside any runtime. Clones share the transport and the
/// thread.
#[derive(Clone)]
struct OtlpClient {
    transport: Arc<ReqwestTransport>,
    runtime: tokio::runtime::Handle,
    /// Stops the runtime's thread when the last clone is dropped.
    _stop: Arc<tokio::sync::oneshot::Sender<()>>,
}

impl OtlpClient {
    fn new() -> Result<Self, OtlpError> {
        let failed = |error: &dyn fmt::Display| OtlpError(Kind::Build(error.to_string()));
        let transport =
            ReqwestTransport::new(&TransportConfig::default()).map_err(|error| failed(&error))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| failed(&error))?;
        let handle = runtime.handle().clone();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        std::thread::Builder::new()
            .name("rda-otlp".to_owned())
            // The requests spawned on the handle run while this blocks.
            .spawn(move || {
                // The export's own requests must not make telemetry: a
                // `tracing` event of the HTTP client would otherwise
                // become a log record whose export logs again.
                let _suppressed = opentelemetry::Context::enter_telemetry_suppressed_scope();
                let _ = runtime.block_on(stopped);
            })
            .map_err(|error| failed(&error))?;
        Ok(Self {
            transport: Arc::new(transport),
            runtime: handle,
            _stop: Arc::new(stop),
        })
    }
}

impl fmt::Debug for OtlpClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OtlpClient").finish_non_exhaustive()
    }
}

impl HttpClient for OtlpClient {
    // The shape `#[async_trait]` gives the trait's method.
    fn send_bytes<'life0, 'async_trait>(
        &'life0 self,
        request: Request<Bytes>,
    ) -> Pin<Box<dyn Future<Output = Result<Response<Bytes>, HttpError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        let transport = Arc::clone(&self.transport);
        let sent = self
            .runtime
            .spawn(async move { transport.send(request).await });
        Box::pin(async move {
            match sent.await {
                Ok(Ok(response)) => Ok(response),
                Ok(Err(error)) => Err(Box::new(SendError(error)) as HttpError),
                Err(_) => Err("the OTLP export task stopped before it finished".into()),
            }
        })
    }
}

/// A failed export request, worded for an OTLP collector rather than
/// Discord.
#[derive(Debug)]
struct SendError(TransportError);

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.0.kind() {
            TransportErrorKind::Connect => {
                "could not connect to the OTLP collector; check the endpoint URL and that the \
                 collector runs"
            }
            TransportErrorKind::Timeout => "the OTLP collector did not answer in time",
            TransportErrorKind::BodyTooLarge => "the OTLP collector's answer was too large",
            _ => "the request to the OTLP collector failed",
        })
    }
}

impl std::error::Error for SendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        std::error::Error::source(&self.0)
    }
}

#[cfg(test)]
mod tests;
