//! OTLP export (feature `otel-033`): the OpenTelemetry providers that
//! `init_with` installs when `Telemetry::otlp` is set, and their HTTP
//! client.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use opentelemetry::KeyValue;
use opentelemetry::metrics::MeterProvider as _;
use opentelemetry::trace::TracerProvider as _;
use opentelemetry_http::{Bytes, HttpClient, HttpError, Request, Response};
use opentelemetry_otlp::{
    MetricExporter, SpanExporter, WithExportConfig as _, WithHttpConfig as _,
};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::metrics::SdkMeterProvider;
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::SdkTracerProvider;
use rda_base::metrics::OtelMeterSink;
use rda_http::transport::{
    ReqwestTransport, Transport, TransportConfig, TransportError, TransportErrorKind,
};
use tracing_subscriber::{EnvFilter, Layer as _};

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
    /// The filter of the exported spans, if not the default.
    pub(super) trace_filter: Option<String>,
}

impl OtlpSettings {
    /// Settings that export to nothing yet, with metrics on.
    pub(super) fn new() -> Self {
        Self {
            metrics: true,
            traces: true,
            ..Self::default()
        }
    }

    /// The URL of one signal's endpoint: the base URL with
    /// `/v1/{signal}` appended, as the OTLP/HTTP specification names
    /// them.
    fn signal_url(&self, signal: &str) -> String {
        let base = self.endpoint.as_deref().unwrap_or_default();
        format!("{}/v1/{signal}", base.trim_end_matches('/'))
    }

    /// The resource every exported metric and span carries.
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

/// The providers `init_with` installed.
#[derive(Debug)]
pub(super) struct Pipeline {
    meter: Option<SdkMeterProvider>,
    tracer: Option<SdkTracerProvider>,
}

/// The installed pipeline: process-wide, like the subscriber it belongs
/// to, and set only by `init_with`.
static INSTALLED: OnceLock<Pipeline> = OnceLock::new();

impl Pipeline {
    /// Builds the providers of `settings`; nothing is installed yet.
    pub(super) fn start(settings: &OtlpSettings) -> Result<Self, TelemetryError> {
        let failed = |error: opentelemetry_otlp::ExporterBuildError| {
            TelemetryError(Kind::Otlp(error.to_string()))
        };
        let resource = settings.resource();
        // One client (and thread) for both signals.
        let client = OtlpClient::new()?;
        let meter = if settings.metrics {
            let exporter = MetricExporter::builder()
                .with_http()
                .with_http_client(client.clone())
                .with_endpoint(settings.signal_url("metrics"))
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
        let tracer = if settings.traces {
            let exporter = SpanExporter::builder()
                .with_http()
                .with_http_client(client)
                .with_endpoint(settings.signal_url("traces"))
                .build()
                .map_err(failed)?;
            Some(
                SdkTracerProvider::builder()
                    .with_batch_exporter(exporter)
                    .with_resource(resource)
                    .build(),
            )
        } else {
            None
        };
        Ok(Self { meter, tracer })
    }

    /// The layer that turns `tracing` spans into OpenTelemetry spans for
    /// export, limited to the spans `filter` passes; `None` without span
    /// export.
    pub(super) fn layer(&self, filter: EnvFilter) -> Option<BoxedLayer> {
        let tracer = self.tracer.as_ref()?.tracer(SCOPE);
        Some(
            tracing_opentelemetry::layer()
                .with_tracer(tracer)
                .with_filter(filter)
                .boxed(),
        )
    }

    /// Installs the pipeline: the global meter and tracer providers, the
    /// W3C trace context propagator, and the pipeline itself for
    /// [`flush`] and [`shutdown`].
    pub(super) fn install(self) {
        if let Some(meter) = &self.meter {
            opentelemetry::global::set_meter_provider(meter.clone());
        }
        if let Some(tracer) = &self.tracer {
            opentelemetry::global::set_tracer_provider(tracer.clone());
            opentelemetry::global::set_text_map_propagator(TraceContextPropagator::new());
        }
        // `init_with` installs a subscriber once, so this is the first.
        let _ = INSTALLED.set(self);
    }

    /// Stops the providers without installing them, after the subscriber
    /// could not be installed.
    pub(super) fn discard(self) {
        self.shutdown();
    }

    fn flush(&self) {
        if let Some(tracer) = &self.tracer {
            let _ = tracer.force_flush();
        }
        if let Some(meter) = &self.meter {
            let _ = meter.force_flush();
        }
    }

    fn shutdown(&self) {
        if let Some(tracer) = &self.tracer {
            let _ = tracer.shutdown();
        }
        if let Some(meter) = &self.meter {
            let _ = meter.shutdown();
        }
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
    let meter = INSTALLED.get()?.meter.as_ref()?;
    Some(OtelMeterSink::new(meter.meter(SCOPE)))
}

/// Exports the metrics and spans recorded so far, waiting until the
/// collector answered or the export timed out. Does nothing without
/// OTLP export.
///
/// A client calls it when it shuts down. It blocks the calling thread:
/// from async code, call it through `spawn_blocking`.
pub fn flush() {
    if let Some(pipeline) = INSTALLED.get() {
        pipeline.flush();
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
        pipeline.shutdown();
    }
}

/// The OTLP exporters' HTTP client: rda-http's transport (with RDA's TLS
/// configuration), driven by a runtime on a thread of its own, since the
/// exporters run on the OpenTelemetry SDK's threads, outside any runtime.
/// Clones share the transport and the thread.
#[derive(Clone)]
struct OtlpClient {
    transport: Arc<ReqwestTransport>,
    runtime: tokio::runtime::Handle,
    /// Stops the runtime's thread when the last clone is dropped.
    _stop: Arc<tokio::sync::oneshot::Sender<()>>,
}

impl OtlpClient {
    fn new() -> Result<Self, TelemetryError> {
        let transport = ReqwestTransport::new(&TransportConfig::default())
            .map_err(|error| TelemetryError(Kind::Otlp(error.to_string())))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| TelemetryError(Kind::Otlp(error.to_string())))?;
        let handle = runtime.handle().clone();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        std::thread::Builder::new()
            .name("rda-otlp".to_owned())
            // The requests spawned on the handle run while this blocks.
            .spawn(move || {
                let _ = runtime.block_on(stopped);
            })
            .map_err(|error| TelemetryError(Kind::Otlp(error.to_string())))?;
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
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::time::Duration;

    use rda_base::metrics::{self, MetricsSink};

    use super::*;

    /// One request a fake collector received: request line, content type
    /// and body.
    type Received = (String, String, Vec<u8>);

    /// A collector on a local port that answers one request with `200`.
    fn collector() -> (String, mpsc::Receiver<Received>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (sender, received) = mpsc::channel();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let (mut content_type, mut length) = (String::new(), 0);
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                let header = header.trim_end();
                if header.is_empty() {
                    break;
                }
                let (name, value) = header.split_once(':').unwrap();
                match name.to_ascii_lowercase().as_str() {
                    "content-type" => value.trim().clone_into(&mut content_type),
                    "content-length" => length = value.trim().parse().unwrap(),
                    _ => {}
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            reader
                .get_mut()
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n")
                .unwrap();
            let _ = sender.send((line.trim_end().to_owned(), content_type, body));
        });
        (format!("http://{address}"), received)
    }

    #[test]
    fn metrics_are_posted_to_the_collector() {
        let (endpoint, received) = collector();
        let mut settings = OtlpSettings::new();
        settings.endpoint = Some(endpoint);
        settings.service_name = Some("test-bot".to_owned());
        let pipeline = Pipeline::start(&settings).unwrap();
        let meter = pipeline.meter.as_ref().unwrap().meter(SCOPE);
        OtelMeterSink::new(meter).increment(metrics::REST_RETRIES_TOTAL, &[]);
        pipeline.flush();
        let (line, content_type, body) = received.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(line, "POST /v1/metrics HTTP/1.1");
        assert_eq!(content_type, "application/x-protobuf");
        let contains = |needle: &[u8]| body.windows(needle.len()).any(|window| window == needle);
        assert!(contains(metrics::REST_RETRIES_TOTAL.as_bytes()));
        assert!(contains(b"test-bot"));
        pipeline.discard();
    }

    #[test]
    fn spans_are_posted_to_the_collector() {
        use tracing_subscriber::layer::SubscriberExt as _;

        let (endpoint, received) = collector();
        let mut settings = OtlpSettings::new();
        settings.endpoint = Some(endpoint);
        settings.service_name = Some("test-bot".to_owned());
        settings.metrics = false;
        let pipeline = Pipeline::start(&settings).unwrap();
        let layer = pipeline.layer(EnvFilter::new("info")).unwrap();
        let subscriber = tracing_subscriber::registry().with(layer);
        tracing::subscriber::with_default(subscriber, || {
            let _span = tracing::info_span!("handler", name = "ping").entered();
            tracing::debug_span!("filtered.out").in_scope(|| {});
        });
        pipeline.flush();
        let (line, content_type, body) = received.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(line, "POST /v1/traces HTTP/1.1");
        assert_eq!(content_type, "application/x-protobuf");
        let contains = |needle: &[u8]| body.windows(needle.len()).any(|window| window == needle);
        assert!(contains(b"handler"));
        assert!(contains(b"test-bot"));
        assert!(!contains(b"filtered.out"), "the trace filter applies");
        pipeline.discard();
    }

    #[test]
    fn an_invalid_endpoint_is_explained() {
        let mut settings = OtlpSettings::new();
        settings.endpoint = Some("not a url".to_owned());
        let error = Pipeline::start(&settings).unwrap_err().to_string();
        assert!(error.contains("OTLP export could not be set up"), "{error}");
        assert!(error.contains("http://localhost:4318"), "{error}");
    }

    #[test]
    fn signal_urls_append_the_standard_paths() {
        let mut settings = OtlpSettings::new();
        settings.endpoint = Some("http://collector:4318/".to_owned());
        assert_eq!(
            settings.signal_url("metrics"),
            "http://collector:4318/v1/metrics"
        );
        settings.endpoint = Some("https://otel.example/base".to_owned());
        assert_eq!(
            settings.signal_url("traces"),
            "https://otel.example/base/v1/traces"
        );
    }

    #[test]
    fn the_resource_holds_the_service_name_and_attributes() {
        let mut settings = OtlpSettings::new();
        settings.service_name = Some("music-bot".to_owned());
        settings
            .attributes
            .push(("deployment.environment".to_owned(), "staging".to_owned()));
        let resource = settings.resource();
        let value = |key: &'static str| {
            resource
                .get(&opentelemetry::Key::from_static_str(key))
                .map(|value| value.to_string())
        };
        assert_eq!(value("service.name").as_deref(), Some("music-bot"));
        assert_eq!(value("deployment.environment").as_deref(), Some("staging"));
    }
}
