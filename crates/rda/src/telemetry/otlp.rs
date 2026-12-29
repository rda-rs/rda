//! OTLP export (feature `otel-033`): the pipeline `init_with` installs
//! when `Telemetry::otlp` is set, built by `rda_http::otlp`.

use std::sync::OnceLock;

use opentelemetry::metrics::MeterProvider as _;
use opentelemetry_sdk::propagation::TraceContextPropagator;
use rda_base::metrics::OtelMeterSink;
use rda_http::otlp::{OtlpConfig, OtlpPipeline, Sampler};
use tracing_subscriber::{EnvFilter, Layer as _, Registry};

use super::{BoxedLayer, Kind, TelemetryError};

/// The name of the instrumentation scope RDA's metrics and spans are
/// reported under.
pub(super) const SCOPE: &str = "rda";

/// The OTLP settings of a [`Telemetry`](super::Telemetry).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct OtlpSettings {
    /// The collector's base URL, such as `http://localhost:4318`; no
    /// export without one.
    pub(super) endpoint: Option<String>,
    /// The `service.name` resource attribute, if set.
    pub(super) service_name: Option<String>,
    /// Further resource attributes, in the order they were added.
    pub(super) attributes: Vec<(String, String)>,
    /// Whether metrics are exported.
    pub(super) metrics: bool,
    /// Whether spans are exported.
    pub(super) traces: bool,
    /// Whether log records are exported.
    pub(super) logs: bool,
    /// The full URL log records are posted to, if not
    /// `{endpoint}/v1/logs`.
    pub(super) logs_endpoint: Option<String>,
    /// The filter of the exported spans, if not the default.
    pub(super) trace_filter: Option<String>,
    /// How traces are sampled.
    pub(super) sampler: Sampler,
}

impl OtlpSettings {
    /// Settings that export to nothing yet, with metrics, spans and log
    /// records on.
    pub(super) fn new() -> Self {
        Self {
            metrics: true,
            traces: true,
            logs: true,
            ..Self::default()
        }
    }

    /// The pipeline's configuration; `None` without an endpoint.
    fn config(&self) -> Option<OtlpConfig> {
        let mut config = OtlpConfig::new(self.endpoint.clone()?)
            .without_metrics_if(!self.metrics)
            .without_traces_if(!self.traces)
            .without_logs_if(!self.logs)
            .sampler(self.sampler);
        if let Some(url) = &self.logs_endpoint {
            config = config.logs_endpoint(url.clone());
        }
        if let Some(name) = &self.service_name {
            config = config.service_name(name.clone());
        }
        for (key, value) in &self.attributes {
            config = config.resource_attribute(key.clone(), value.clone());
        }
        Some(config)
    }
}

/// The pipeline `init_with` installed.
#[derive(Debug)]
pub(super) struct Pipeline(OtlpPipeline);

/// The installed pipeline: process-wide, like the subscriber it belongs
/// to, and set only by `init_with`.
static INSTALLED: OnceLock<Pipeline> = OnceLock::new();

impl Pipeline {
    /// Builds the providers of `settings`; nothing is installed yet.
    /// `None` without an endpoint.
    pub(super) fn start(settings: &OtlpSettings) -> Result<Option<Self>, TelemetryError> {
        let Some(config) = settings.config() else {
            return Ok(None);
        };
        OtlpPipeline::start(&config)
            .map(|pipeline| Some(Self(pipeline)))
            .map_err(|error| TelemetryError(Kind::Otlp(error.to_string())))
    }

    /// The layer that turns `tracing` spans into OpenTelemetry spans for
    /// export, limited to the spans `filter` passes; `None` without span
    /// export.
    pub(super) fn layer(&self, filter: EnvFilter) -> Option<BoxedLayer> {
        Some(self.0.layer::<Registry>(SCOPE)?.with_filter(filter).boxed())
    }

    /// The layer that turns `tracing` events into OTLP log records,
    /// limited to the events `filter` passes; `None` without log export.
    pub(super) fn log_layer(&self, filter: EnvFilter) -> Option<BoxedLayer> {
        Some(self.0.log_layer()?.with_filter(filter).boxed())
    }

    /// Installs the pipeline: the global meter and tracer providers, the
    /// W3C trace context propagator, and the pipeline itself for
    /// [`flush`] and [`shutdown`].
    pub(super) fn install(self) {
        if let Some(meter) = self.0.meter_provider() {
            opentelemetry::global::set_meter_provider(meter.clone());
        }
        if let Some(tracer) = self.0.tracer_provider() {
            opentelemetry::global::set_tracer_provider(tracer.clone());
            opentelemetry::global::set_text_map_propagator(TraceContextPropagator::new());
        }
        // `init_with` installs a subscriber once, so this is the first.
        let _ = INSTALLED.set(self);
    }

    /// Stops the providers without installing them, after the subscriber
    /// could not be installed.
    pub(super) fn discard(self) {
        self.0.shutdown();
    }
}

/// A [`MetricsSink`](rda_base::metrics::MetricsSink) recording into the
/// meter provider [`init_with`](super::init_with) installed for OTLP
/// export, or `None` when there is none (no `Telemetry::otlp`, metrics
/// export turned off, or `init_with` not called yet).
///
/// A client built after `init_with` uses it on its own unless it was
/// given a [`metrics_sink`](crate::client::ClientBuilder::metrics_sink);
/// use it for clients built otherwise, such as before `init_with`.
pub fn meter_sink() -> Option<OtelMeterSink> {
    let meter = INSTALLED.get()?.0.meter_provider()?;
    Some(OtelMeterSink::new(meter.meter(SCOPE)))
}

/// Exports the metrics, spans and log records recorded so far, waiting
/// until the collector answered or the export timed out. Does nothing
/// without OTLP export.
///
/// A client calls it when it shuts down. It blocks the calling thread:
/// from async code, call it through `spawn_blocking`.
pub fn flush() {
    if let Some(pipeline) = INSTALLED.get() {
        pipeline.0.flush();
    }
}

/// Exports what is left and stops OTLP export for the rest of the
/// process: call it at the very end of `main`. Values recorded afterwards
/// are dropped. Does nothing without OTLP export; a second call does
/// nothing either.
///
/// It blocks the calling thread like [`flush`].
pub fn shutdown() {
    if let Some(pipeline) = INSTALLED.get() {
        pipeline.0.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::time::Duration;

    use rda_base::metrics::{self, MetricsSink};

    use super::*;

    /// A collector on a local port that answers one request with `200`
    /// and passes on its request line and body.
    fn collector() -> (String, mpsc::Receiver<(String, Vec<u8>)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (sender, received) = mpsc::channel();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut length = 0;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                let header = header.trim_end();
                if header.is_empty() {
                    break;
                }
                let (name, value) = header.split_once(':').unwrap();
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            reader
                .get_mut()
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n")
                .unwrap();
            let _ = sender.send((line.trim_end().to_owned(), body));
        });
        (format!("http://{address}"), received)
    }

    fn contains(body: &[u8], needle: &[u8]) -> bool {
        body.windows(needle.len()).any(|window| window == needle)
    }

    #[test]
    fn the_catalog_metrics_are_posted_to_the_collector() {
        let (endpoint, received) = collector();
        let mut settings = OtlpSettings::new();
        settings.endpoint = Some(endpoint);
        settings.service_name = Some("test-bot".to_owned());
        settings.traces = false;
        let pipeline = Pipeline::start(&settings).unwrap().unwrap();
        let meter = pipeline.0.meter_provider().unwrap().meter(SCOPE);
        OtelMeterSink::new(meter).increment(metrics::REST_RETRIES_TOTAL, &[]);
        pipeline.0.flush();
        let (line, body) = received.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(line, "POST /v1/metrics HTTP/1.1");
        assert!(contains(&body, metrics::REST_RETRIES_TOTAL.as_bytes()));
        assert!(contains(&body, b"test-bot"));
        pipeline.discard();
    }

    #[test]
    fn exported_spans_follow_the_trace_filter() {
        use tracing_subscriber::layer::SubscriberExt as _;

        let (endpoint, received) = collector();
        let mut settings = OtlpSettings::new();
        settings.endpoint = Some(endpoint);
        settings.metrics = false;
        let pipeline = Pipeline::start(&settings).unwrap().unwrap();
        let layer = pipeline.layer(EnvFilter::new("info")).unwrap();
        let subscriber = tracing_subscriber::registry().with(layer);
        crate::test_logs::with_default(subscriber, || {
            let _span = tracing::info_span!("handler", name = "ping").entered();
            tracing::debug_span!("filtered.out").in_scope(|| {});
        });
        pipeline.0.flush();
        let (line, body) = received.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(line, "POST /v1/traces HTTP/1.1");
        assert!(contains(&body, b"handler"));
        assert!(
            !contains(&body, b"filtered.out"),
            "the trace filter applies"
        );
        pipeline.discard();
    }

    /// Enqueueing exports a `job.enqueue` span in the enqueuer's trace,
    /// and a job run exports its `job.run` span in a trace of its own,
    /// with a link to the enqueue span.
    #[cfg(feature = "gateway")]
    #[test]
    fn job_runs_are_exported_with_a_link_to_the_enqueue_span() {
        use std::sync::Arc;

        use rda_base::trace::TraceContext;
        use tracing_subscriber::layer::SubscriberExt as _;

        use crate::jobs::{JobCtx, JobHandler, Jobs};

        struct Quick;
        impl JobHandler for Quick {
            type Payload = ();
            const NAME: &'static str = "quick";
            fn run(&self, _ctx: JobCtx, (): ()) -> rda_base::rt::BoxFuture<'static, crate::Result> {
                Box::pin(async { Ok(()) })
            }
        }

        let enqueuer = TraceContext::from_traceparent(
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
        )
        .unwrap();
        let (endpoint, received) = collector();
        let mut settings = OtlpSettings::new();
        settings.endpoint = Some(endpoint);
        settings.metrics = false;
        settings.logs = false;
        let pipeline = Pipeline::start(&settings).unwrap().unwrap();
        let layer = pipeline.layer(EnvFilter::new("info")).unwrap();
        let subscriber = tracing_subscriber::registry().with(layer);
        let stored = crate::test_logs::with_default(subscriber, || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let clock = Arc::new(rda_rt::test::TestClock::new(
                    rda_base::time::Wall::from_unix_millis(1_800_000_000_000),
                ));
                let jobs =
                    Jobs::new(crate::store::Store::in_memory_with_clock(clock)).register(Quick);
                let enqueue = std::future::IntoFuture::into_future(jobs.enqueue_as::<Quick>(()));
                enqueuer.scope(enqueue).await.unwrap();
                // Reads the context saved with the job, then puts it back.
                let queues = jobs.store().queues();
                let claimed = queues
                    .claim(crate::jobs::QUEUE, "probe", 1, Duration::from_secs(10))
                    .await
                    .unwrap();
                let stored = claimed[0].trace.unwrap();
                let now = jobs.store().kv().now().await.unwrap();
                let retry = rda_store::queue::Retry::at(now).refund();
                queues.release(&claimed[0], retry).await.unwrap();
                let http =
                    rda_http::client::Http::new(rda_model::secret::Token::new("token").unwrap());
                jobs.drain(http).run().await.unwrap();
                stored
            })
        });
        pipeline.0.flush();
        let (line, body) = received.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(line, "POST /v1/traces HTTP/1.1");
        assert!(contains(&body, b"job.run"));
        assert!(contains(&body, b"job.enqueue"));
        // The enqueue span is a child of the enqueuer (its parent span ID),
        // in the enqueuer's trace.
        assert_eq!(stored.trace_id(), enqueuer.trace_id());
        assert!(contains(&body, &enqueuer.trace_id().to_be_bytes()));
        assert!(contains(&body, &enqueuer.span_id().to_be_bytes()));
        // The saved context is the enqueue span's: its span ID is in the
        // body twice, as that span's ID and in the run's link.
        let span_id = stored.span_id().to_be_bytes();
        let count = body.windows(8).filter(|window| *window == span_id).count();
        assert_eq!(count, 2, "the enqueue span and the run's link");
        pipeline.discard();
    }

    #[test]
    fn log_records_follow_the_log_filter() {
        use tracing_subscriber::layer::SubscriberExt as _;

        let (endpoint, received) = collector();
        let mut settings = OtlpSettings::new();
        settings.endpoint = Some(endpoint);
        settings.service_name = Some("test-bot".to_owned());
        settings.metrics = false;
        settings.traces = false;
        let pipeline = Pipeline::start(&settings).unwrap().unwrap();
        let layer = pipeline.log_layer(EnvFilter::new("warn")).unwrap();
        let subscriber = tracing_subscriber::registry().with(layer);
        crate::test_logs::with_default(subscriber, || {
            tracing::warn!(shard = 3_u64, "the shard is resuming");
            tracing::info!("filtered out");
        });
        // Shutting down sends the records left.
        pipeline.discard();
        let (line, body) = received.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(line, "POST /v1/logs HTTP/1.1");
        assert!(contains(&body, b"the shard is resuming"));
        assert!(contains(&body, b"test-bot"));
        assert!(!contains(&body, b"filtered out"), "the log filter applies");
    }

    #[test]
    fn turned_off_log_export_has_no_layer() {
        let mut settings = OtlpSettings::new();
        settings.endpoint = Some("http://127.0.0.1:9".to_owned());
        settings.metrics = false;
        settings.logs = false;
        let pipeline = Pipeline::start(&settings).unwrap().unwrap();
        assert!(pipeline.log_layer(EnvFilter::new("info")).is_none());
        assert!(pipeline.layer(EnvFilter::new("info")).is_some());
        pipeline.discard();
    }

    #[test]
    fn no_endpoint_means_no_pipeline() {
        assert!(Pipeline::start(&OtlpSettings::new()).unwrap().is_none());
    }

    #[test]
    fn an_invalid_endpoint_is_explained() {
        let mut settings = OtlpSettings::new();
        settings.endpoint = Some("not a url".to_owned());
        let error = Pipeline::start(&settings).unwrap_err().to_string();
        assert!(error.contains("OTLP export could not be set up"), "{error}");
        assert!(error.contains("http://localhost:4318"), "{error}");
    }
}
