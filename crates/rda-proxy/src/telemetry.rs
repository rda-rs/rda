//! Logs, span export and metric export of the proxy binaries.
//!
//! Logs go to standard error, filtered by `RUST_LOG`. With
//! `--otlp-endpoint` (or `OTEL_EXPORTER_OTLP_ENDPOINT`; feature
//! `otel-033`, on by default) the proxy's spans, metrics and logs also go
//! to an OpenTelemetry collector over OTLP/HTTP: the one endpoint turns
//! on all three signals, as the standard variable does for other
//! OpenTelemetry programs.
//!
//! The exported log records are the log lines (the same `RUST_LOG`
//! filter) as OTLP records; one written inside an exported span carries
//! its trace and span ID. `OTEL_LOGS_EXPORTER=none` turns log export off
//! (when a log shipper already collects standard error), and
//! `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` sends them to another URL.
//! `OTEL_TRACES_EXPORTER=none` and `OTEL_METRICS_EXPORTER=none` turn span
//! and metric export off the same way (metrics, for example, when
//! Prometheus scrapes `/metrics` instead). Each of the three variables
//! accepts `otlp` or `none`; another value stops the proxy at start-up.
//!
//! The metrics are the ones served on `/metrics`, under the same names
//! and labels: the proxy's registry forwards every value to the meter of
//! [`Logs::metrics_sink`]. They are sent every 60 seconds
//! (`OTEL_METRIC_EXPORT_INTERVAL` in milliseconds changes it) and once
//! more on shutdown.
//!
//! The spans are the `gateway.receive` span that
//! starts the trace of every event `rda-proxy gateway` publishes, and the
//! `proxy.request` span of every request `rda-proxy rest` forwards, below
//! the client's `rest.request` span. Their IDs are the ones carried on in
//! the `traceparent` of the envelope and logged, so a worker's spans hang
//! below a parent the collector actually receives.

use rda_base::metrics::MetricsSink;
use rda_base::trace::TraceContext;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::{EnvFilter, Layer as _, Registry};

use crate::config::ConfigError;

/// The option that turns span, metric and log export on: flag,
/// environment variable, help text. Part of the options of both commands.
pub(crate) const OTLP_OPTION: (&str, &str, &str) = (
    "--otlp-endpoint",
    "OTEL_EXPORTER_OTLP_ENDPOINT",
    "OpenTelemetry collector base URL to export spans, metrics and logs to over OTLP/HTTP, \
     such as http://localhost:4318; also reads OTEL_SERVICE_NAME, OTEL_TRACES_SAMPLER, \
     OTEL_TRACES_SAMPLER_ARG, OTEL_METRIC_EXPORT_INTERVAL, OTEL_TRACES_EXPORTER, \
     OTEL_METRICS_EXPORTER and OTEL_LOGS_EXPORTER (none turns that signal's export off) and \
     OTEL_EXPORTER_OTLP_LOGS_ENDPOINT",
);

/// The log filter when `RUST_LOG` sets none. h2 and hyper traces can
/// show header contents; keep them quiet.
const DEFAULT_LOG_FILTER: &str = "info,hyper=warn,h2=warn,reqwest=warn,rustls=warn";

/// The filter of the exported spans: the proxy's own spans, and warnings
/// and errors from everything as span events.
#[cfg(feature = "otel-033")]
const TRACE_FILTER: &str = "warn,rda_proxy=info";

/// The span, metric and log export settings of one command.
#[cfg(feature = "otel-033")]
pub(crate) type Otlp = rda_http::otlp::OtlpConfig;

/// Without the `otel-033` feature there are no export settings.
#[cfg(not(feature = "otel-033"))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Otlp {}

/// The span, metric and log export settings from `--otlp-endpoint` and
/// the standard OpenTelemetry variables in `env`; `None` without an
/// endpoint. `service` is the `service.name` when `OTEL_SERVICE_NAME`
/// sets none.
///
/// # Errors
///
/// [`ConfigError::Invalid`] for a sampler or traces, metrics or logs
/// exporter setting that is not supported.
#[cfg(feature = "otel-033")]
pub(crate) fn load(
    value: &dyn Fn(&str) -> Option<(String, String)>,
    env: &dyn Fn(&str) -> Option<String>,
    service: &str,
) -> Result<Option<Otlp>, ConfigError> {
    use rda_http::otlp::Sampler;

    let Some((_, endpoint)) = value(OTLP_OPTION.0) else {
        return Ok(None);
    };
    let set = |name: &str| env(name).filter(|value| !value.trim().is_empty());
    let service = set("OTEL_SERVICE_NAME").unwrap_or_else(|| service.to_owned());
    let mut otlp = Otlp::new(endpoint.trim())
        .service_name(service.trim())
        .resource_attribute("service.version", env!("CARGO_PKG_VERSION"));
    if let Some(name) = set("OTEL_TRACES_SAMPLER") {
        let argument = env("OTEL_TRACES_SAMPLER_ARG");
        let sampler = Sampler::parse(&name, argument.as_deref())
            .map_err(|error| ConfigError::Invalid(format!("`OTEL_TRACES_SAMPLER`: {error}")))?;
        otlp = otlp.sampler(sampler);
    }
    let invalid = |variable: &str, error: rda_http::otlp::OtlpError| {
        ConfigError::Invalid(format!("`{variable}`: {error}"))
    };
    if let Some(name) = set("OTEL_TRACES_EXPORTER") {
        otlp = otlp
            .traces_exporter(&name)
            .map_err(|error| invalid("OTEL_TRACES_EXPORTER", error))?;
    }
    if let Some(name) = set("OTEL_METRICS_EXPORTER") {
        otlp = otlp
            .metrics_exporter(&name)
            .map_err(|error| invalid("OTEL_METRICS_EXPORTER", error))?;
    }
    if let Some(name) = set("OTEL_LOGS_EXPORTER") {
        otlp = otlp
            .logs_exporter(&name)
            .map_err(|error| invalid("OTEL_LOGS_EXPORTER", error))?;
    }
    if let Some(url) = set("OTEL_EXPORTER_OTLP_LOGS_ENDPOINT") {
        otlp = otlp.logs_endpoint(url.trim());
    }
    Ok(Some(otlp))
}

/// See the other `load`: a build without `otel-033` refuses an endpoint.
#[cfg(not(feature = "otel-033"))]
pub(crate) fn load(
    value: &dyn Fn(&str) -> Option<(String, String)>,
    _env: &dyn Fn(&str) -> Option<String>,
    _service: &str,
) -> Result<Option<Otlp>, ConfigError> {
    match value(OTLP_OPTION.0) {
        Some((source, _)) => Err(ConfigError::Invalid(format!(
            "`{source}` needs OTLP export, which this rda-proxy was built without; build it \
             with the `otel-033` feature or unset `{source}`"
        ))),
        None => Ok(None),
    }
}

/// The installed logging; [`finish`](Self::finish) sends the spans,
/// metric values and log records that are left.
pub(crate) struct Logs {
    #[cfg(feature = "otel-033")]
    pipeline: Option<rda_http::otlp::OtlpPipeline>,
}

/// The instrumentation scope of the proxy's exported metrics and spans.
#[cfg(feature = "otel-033")]
const SCOPE: &str = "rda-proxy";

impl Logs {
    /// The sink that records into the OTLP export's meter, for the
    /// proxy's registry to forward to; `None` without metric export.
    pub(crate) fn metrics_sink(&self) -> Option<std::sync::Arc<dyn MetricsSink>> {
        #[cfg(feature = "otel-033")]
        {
            let meter = self.pipeline.as_ref()?.meter(SCOPE)?;
            Some(std::sync::Arc::new(rda_base::metrics::OtelMeterSink::new(
                meter,
            )))
        }
        #[cfg(not(feature = "otel-033"))]
        None
    }

    /// Exports the spans, metric values and log records that are left and
    /// stops the export; blocks until the collector answered or the
    /// export timed out. Call it after the runtime stopped.
    pub(crate) fn finish(self) {
        #[cfg(feature = "otel-033")]
        if let Some(pipeline) = self.pipeline {
            pipeline.shutdown();
        }
    }
}

/// Installs the process-wide log subscriber, with span, metric and log
/// export when `otlp` is set. Only `main` calls it, once.
///
/// Also returns why the export could not be set up (an endpoint that is
/// not a URL), if it could not; the logs are installed anyway, without
/// export, so the reason can be logged.
pub(crate) fn init(otlp: Option<&Otlp>) -> (Logs, Option<String>) {
    let lines = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_filter(log_filter())
        .boxed();
    #[cfg(feature = "otel-033")]
    {
        let (pipeline, error) = match otlp.map(rda_http::otlp::OtlpPipeline::start) {
            Some(Ok(pipeline)) => (Some(pipeline), None),
            Some(Err(error)) => (None, Some(error.to_string())),
            None => (None, None),
        };
        let mut layers = vec![lines];
        layers.extend(pipeline.as_ref().and_then(span_layer));
        layers.extend(pipeline.as_ref().and_then(log_layer));
        let subscriber = Registry::default().with(layers);
        let _ = tracing::subscriber::set_global_default(subscriber);
        (Logs { pipeline }, error)
    }
    #[cfg(not(feature = "otel-033"))]
    {
        let _ = otlp;
        let _ = tracing::subscriber::set_global_default(Registry::default().with(lines));
        (Logs {}, None)
    }
}

/// The filter of the log lines and of the exported log records:
/// `RUST_LOG`, or [`DEFAULT_LOG_FILTER`] when it sets none (or none that
/// parses).
fn log_filter() -> EnvFilter {
    EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG_FILTER))
}

/// The layer that exports the events the log filter passes as OTLP log
/// records.
#[cfg(feature = "otel-033")]
fn log_layer(
    pipeline: &rda_http::otlp::OtlpPipeline,
) -> Option<Box<dyn tracing_subscriber::Layer<Registry> + Send + Sync>> {
    Some(pipeline.log_layer()?.with_filter(log_filter()).boxed())
}

/// The layer that exports the spans [`TRACE_FILTER`] passes.
#[cfg(feature = "otel-033")]
fn span_layer(
    pipeline: &rda_http::otlp::OtlpPipeline,
) -> Option<Box<dyn tracing_subscriber::Layer<Registry> + Send + Sync>> {
    Some(
        pipeline
            .layer::<Registry>(SCOPE)?
            .with_filter(EnvFilter::new(TRACE_FILTER))
            .boxed(),
    )
}

/// The trace context of the work `span` covers, below `parent` if there
/// is one (a new trace otherwise), recorded on `span` as `trace_id`
/// (which it declares empty).
///
/// With span export the context is the exported span's own, so the IDs
/// carried on, logged and exported agree; otherwise it is made here.
pub(crate) fn begin(span: &tracing::Span, parent: Option<TraceContext>) -> TraceContext {
    let context = adopt(span, parent).unwrap_or_else(|| match parent {
        Some(parent) => parent.new_child(),
        None => TraceContext::new_root(),
    });
    span.record(
        "trace_id",
        tracing::field::display(format_args!("{:032x}", context.trace_id())),
    );
    context
}

#[cfg(feature = "otel-033")]
use rda_http::otlp::adopt_span as adopt;

/// Without span export no span has a context of its own.
#[cfg(not(feature = "otel-033"))]
fn adopt(_span: &tracing::Span, _parent: Option<TraceContext>) -> Option<TraceContext> {
    None
}

#[cfg(all(test, feature = "otel-033"))]
pub(crate) mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    use super::*;

    /// A collector on a local port that answers every request with `200`
    /// and passes on each request line and body, over any number of
    /// connections (the exporters of different signals may each open
    /// their own, in any order). Pair it with [`wait_for`].
    pub(crate) fn collector() -> (String, mpsc::Receiver<(String, Vec<u8>)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (sender, received) = mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let sender = sender.clone();
                std::thread::spawn(move || serve(stream, &sender));
            }
        });
        (format!("http://{address}"), received)
    }

    /// Answers the requests of one keep-alive connection until it closes.
    fn serve(stream: std::net::TcpStream, sender: &mpsc::Sender<(String, Vec<u8>)>) {
        let mut reader = BufReader::new(stream);
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            let mut length = 0;
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).unwrap_or(0) == 0 {
                    return;
                }
                let header = header.trim_end();
                if header.is_empty() {
                    break;
                }
                if let Some((name, value)) = header.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0; length];
            if reader.read_exact(&mut body).is_err() {
                return;
            }
            if reader
                .get_mut()
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n")
                .is_err()
            {
                return;
            }
            if sender.send((line.trim_end().to_owned(), body)).is_err() {
                return;
            }
        }
    }

    /// Returns the first request whose request line starts with `prefix`,
    /// skipping the other signals' requests; each wait for the next
    /// request is bounded by `timeout`.
    pub(crate) fn wait_for(
        received: &mpsc::Receiver<(String, Vec<u8>)>,
        prefix: &str,
        timeout: std::time::Duration,
    ) -> (String, Vec<u8>) {
        loop {
            let (line, body) = received
                .recv_timeout(timeout)
                .unwrap_or_else(|error| panic!("no `{prefix}` request: {error}"));
            if line.starts_with(prefix) {
                return (line, body);
            }
        }
    }

    /// Whether `body` holds `needle`.
    pub(crate) fn contains(body: &[u8], needle: &[u8]) -> bool {
        body.windows(needle.len()).any(|window| window == needle)
    }

    /// A subscriber like the one [`init`] installs, exporting spans
    /// through `pipeline`, without log lines or log export.
    pub(crate) fn subscriber(
        pipeline: &rda_http::otlp::OtlpPipeline,
    ) -> impl tracing::Subscriber + Send + Sync {
        Registry::default().with(span_layer(pipeline))
    }

    fn settings(
        pairs: &'static [(&'static str, &'static str)],
    ) -> Result<Option<Otlp>, ConfigError> {
        let lookup = move |name: &str| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        };
        let value = move |flag: &str| {
            (flag == OTLP_OPTION.0)
                .then(|| lookup(OTLP_OPTION.1).map(|value| (OTLP_OPTION.1.to_owned(), value)))
                .flatten()
        };
        load(&value, &lookup, "rda-proxy-rest")
    }

    #[test]
    fn the_endpoint_turns_export_on_with_the_standard_variables() {
        use rda_http::otlp::Sampler;

        assert_eq!(settings(&[("OTEL_SERVICE_NAME", "x")]).unwrap(), None);
        let base = || {
            Otlp::new("http://collector:4318")
                .resource_attribute("service.version", env!("CARGO_PKG_VERSION"))
        };
        assert_eq!(
            settings(&[(OTLP_OPTION.1, "http://collector:4318")]).unwrap(),
            Some(base().service_name("rda-proxy-rest"))
        );
        assert_eq!(
            settings(&[
                (OTLP_OPTION.1, " http://collector:4318 "),
                ("OTEL_SERVICE_NAME", "edge-proxy"),
                ("OTEL_TRACES_SAMPLER", "parentbased_traceidratio"),
                ("OTEL_TRACES_SAMPLER_ARG", "0.2"),
            ])
            .unwrap(),
            Some(
                base()
                    .service_name("edge-proxy")
                    .sampler(Sampler::parent_based_ratio(0.2))
            )
        );
        let error = settings(&[
            (OTLP_OPTION.1, "http://collector:4318"),
            ("OTEL_TRACES_SAMPLER", "jaeger_remote"),
        ])
        .unwrap_err();
        assert!(matches!(error, ConfigError::Invalid(_)));
        assert!(error.to_string().contains("OTEL_TRACES_SAMPLER"), "{error}");
    }

    #[test]
    fn the_logs_variables_shape_log_export() {
        let base = || {
            Otlp::new("http://collector:4318")
                .service_name("rda-proxy-rest")
                .resource_attribute("service.version", env!("CARGO_PKG_VERSION"))
        };
        assert_eq!(
            settings(&[
                (OTLP_OPTION.1, "http://collector:4318"),
                ("OTEL_LOGS_EXPORTER", "none"),
            ])
            .unwrap(),
            Some(base().without_logs())
        );
        assert_eq!(
            settings(&[
                (OTLP_OPTION.1, "http://collector:4318"),
                ("OTEL_LOGS_EXPORTER", "otlp"),
                (
                    "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT",
                    " http://loki:3100/otlp/v1/logs ",
                ),
            ])
            .unwrap(),
            Some(base().logs_endpoint("http://loki:3100/otlp/v1/logs"))
        );
        let error = settings(&[
            (OTLP_OPTION.1, "http://collector:4318"),
            ("OTEL_LOGS_EXPORTER", "console"),
        ])
        .unwrap_err();
        assert!(matches!(error, ConfigError::Invalid(_)));
        assert!(error.to_string().contains("OTEL_LOGS_EXPORTER"), "{error}");
        assert!(error.to_string().contains("console"), "{error}");
    }

    #[test]
    fn the_exporter_variables_turn_span_and_metric_export_off() {
        let base = || {
            Otlp::new("http://collector:4318")
                .service_name("rda-proxy-rest")
                .resource_attribute("service.version", env!("CARGO_PKG_VERSION"))
        };
        assert_eq!(
            settings(&[
                (OTLP_OPTION.1, "http://collector:4318"),
                ("OTEL_TRACES_EXPORTER", "none"),
                ("OTEL_METRICS_EXPORTER", "None"),
            ])
            .unwrap(),
            Some(base().without_traces().without_metrics())
        );
        assert_eq!(
            settings(&[
                (OTLP_OPTION.1, "http://collector:4318"),
                ("OTEL_TRACES_EXPORTER", "otlp"),
                ("OTEL_METRICS_EXPORTER", " "),
            ])
            .unwrap(),
            Some(base())
        );
        let wrong: [&'static [(&'static str, &'static str)]; 2] = [
            &[
                (OTLP_OPTION.1, "http://collector:4318"),
                ("OTEL_TRACES_EXPORTER", "zipkin"),
            ],
            &[
                (OTLP_OPTION.1, "http://collector:4318"),
                ("OTEL_METRICS_EXPORTER", "prometheus"),
            ],
        ];
        for pairs in wrong {
            let (variable, value) = pairs[1];
            let error = settings(pairs).unwrap_err();
            assert!(matches!(error, ConfigError::Invalid(_)));
            assert!(error.to_string().contains(variable), "{error}");
            assert!(error.to_string().contains(value), "{error}");
        }
    }

    #[test]
    fn log_records_are_sent_on_finish_with_the_ids_of_their_span() {
        use rda_http::otlp::OtlpPipeline;

        let (endpoint, received) = collector();
        // No span is sampled, so the collector receives the log request
        // only; the unsampled span still has the IDs the record carries.
        let config = Otlp::new(endpoint)
            .without_metrics()
            .sampler(rda_http::otlp::Sampler::always_off());
        let pipeline = OtlpPipeline::start(&config).unwrap();
        let parent = TraceContext::from_traceparent(
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
        )
        .unwrap();
        let layers: Vec<_> = span_layer(&pipeline)
            .into_iter()
            .chain(log_layer(&pipeline))
            .collect();
        let subscriber = Registry::default().with(layers);
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!("gateway.receive", trace_id = tracing::field::Empty);
            begin(&span, Some(parent));
            span.in_scope(|| tracing::warn!(target: "rda_proxy", "the event was published late"));
        });
        // Finishing sends the records left.
        let logs = Logs {
            pipeline: Some(pipeline),
        };
        logs.finish();
        let (line, body) = wait_for(
            &received,
            "POST /v1/logs ",
            std::time::Duration::from_secs(20),
        );
        assert_eq!(line, "POST /v1/logs HTTP/1.1");
        assert!(contains(&body, b"the event was published late"));
        // The record carries the trace it was written in.
        assert!(contains(&body, &parent.trace_id().to_be_bytes()));
    }

    #[test]
    fn the_counters_are_exported_under_their_served_names() {
        use rda_http::otlp::OtlpPipeline;
        use rda_http::proxy::ProxyRefusal;

        let (endpoint, received) = collector();
        let pipeline = OtlpPipeline::start(&Otlp::new(endpoint).without_traces()).unwrap();
        let logs = Logs {
            pipeline: Some(pipeline),
        };
        let metrics = crate::metrics::Metrics::new(logs.metrics_sink());
        metrics.refusal(ProxyRefusal::Auth);
        // Shutting down sends the values left.
        logs.finish();
        let (line, body) = wait_for(
            &received,
            "POST /v1/metrics ",
            std::time::Duration::from_secs(20),
        );
        assert!(line.starts_with("POST /v1/metrics "), "{line}");
        assert!(contains(&body, b"rda_proxy_refusals_total"));
        assert!(contains(&body, b"rda_proxy_upstream_errors_total"));
        assert!(contains(&body, b"auth"));

        let spans_only = OtlpPipeline::start(&Otlp::new("http://127.0.0.1:9").without_metrics());
        let logs = Logs {
            pipeline: Some(spans_only.unwrap()),
        };
        assert!(logs.metrics_sink().is_none());
    }

    #[test]
    fn work_without_export_still_gets_ids() {
        let parent = TraceContext::from_traceparent(
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
        )
        .unwrap();
        let span = tracing::info_span!("work", trace_id = tracing::field::Empty);
        let child = begin(&span, Some(parent));
        assert_eq!(child.trace_id(), parent.trace_id());
        assert_ne!(child.span_id(), parent.span_id());
        assert_ne!(begin(&span, None).trace_id(), parent.trace_id());
    }
}
