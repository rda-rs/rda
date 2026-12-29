use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::Duration;

use opentelemetry::logs::{AnyValue, Severity};
use opentelemetry::metrics::MeterProvider as _;
use opentelemetry_sdk::logs::InMemoryLogExporter;
use opentelemetry_sdk::trace::InMemorySpanExporter;
use tracing_subscriber::layer::SubscriberExt as _;

use super::*;

/// One request a fake collector received: request line, content type and
/// body.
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

fn contains(body: &[u8], needle: &[u8]) -> bool {
    body.windows(needle.len()).any(|window| window == needle)
}

#[test]
fn metrics_are_posted_to_the_collector() {
    let (endpoint, received) = collector();
    let config = OtlpConfig::new(endpoint)
        .service_name("test-bot")
        .without_traces()
        .without_logs();
    let pipeline = OtlpPipeline::start(&config).unwrap();
    assert!(pipeline.tracer_provider().is_none());
    let meter = pipeline.meter_provider().unwrap().meter("test");
    meter.u64_counter("rda_test_total").build().add(1, &[]);
    pipeline.flush();
    let (line, content_type, body) = received.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_eq!(line, "POST /v1/metrics HTTP/1.1");
    assert_eq!(content_type, "application/x-protobuf");
    assert!(contains(&body, b"rda_test_total"));
    assert!(contains(&body, b"test-bot"));
    pipeline.shutdown();
}

#[test]
fn spans_are_posted_to_the_collector() {
    let (endpoint, received) = collector();
    let config = OtlpConfig::new(endpoint)
        .service_name("test-bot")
        .without_metrics()
        .without_logs();
    let pipeline = OtlpPipeline::start(&config).unwrap();
    let subscriber = tracing_subscriber::registry().with(pipeline.layer("test"));
    crate::test_logs::with_default(subscriber, || {
        let _span = tracing::info_span!("handler", name = "ping").entered();
    });
    pipeline.flush();
    let (line, content_type, body) = received.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_eq!(line, "POST /v1/traces HTTP/1.1");
    assert_eq!(content_type, "application/x-protobuf");
    assert!(contains(&body, b"handler"));
    assert!(contains(&body, b"test-bot"));
    pipeline.shutdown();
}

#[test]
fn an_invalid_endpoint_is_explained() {
    let error = OtlpPipeline::start(&OtlpConfig::new("not a url"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("OTLP export could not be set up"), "{error}");
    assert!(error.contains("http://localhost:4318"), "{error}");
}

#[test]
fn signal_urls_append_the_standard_paths() {
    assert_eq!(
        OtlpConfig::new("http://collector:4318/").signal_url("metrics"),
        "http://collector:4318/v1/metrics"
    );
    assert_eq!(
        OtlpConfig::new("https://otel.example/base").signal_url("traces"),
        "https://otel.example/base/v1/traces"
    );
}

#[test]
fn the_resource_holds_the_service_name_and_attributes() {
    let resource = OtlpConfig::new("http://localhost:4318")
        .service_name("music-bot")
        .resource_attribute("deployment.environment", "staging")
        .resource();
    let value = |key: &'static str| {
        resource
            .get(&opentelemetry::Key::from_static_str(key))
            .map(|value| value.to_string())
    };
    assert_eq!(value("service.name").as_deref(), Some("music-bot"));
    assert_eq!(value("deployment.environment").as_deref(), Some("staging"));
}

#[test]
fn sampler_settings_parse_the_standard_values() {
    let parse = |name: &str, argument: Option<&str>| Sampler::parse(name, argument).unwrap();
    assert_eq!(parse("always_on", None), Sampler::always_on());
    assert_eq!(parse(" ALWAYS_OFF ", None), Sampler::always_off());
    assert_eq!(
        parse("traceidratio", Some("0.5")),
        Sampler::trace_id_ratio(0.5)
    );
    assert_eq!(
        parse("parentbased_always_on", Some("ignored")),
        Sampler::parent_based_always_on()
    );
    assert_eq!(
        parse("parentbased_always_off", None),
        Sampler::parent_based_always_off()
    );
    let sampler = parse("parentbased_traceidratio", Some(" 0.1 "));
    assert!(sampler.is_parent_based());
    assert!((sampler.ratio() - 0.1).abs() < f64::EPSILON);
    // No argument (or a blank one) means every trace.
    assert_eq!(parse("traceidratio", None).ratio(), 1.0);
    assert_eq!(parse("parentbased_traceidratio", Some("")).ratio(), 1.0);
    assert_eq!(Sampler::default(), Sampler::parent_based_always_on());
}

#[test]
fn wrong_sampler_settings_are_refused() {
    for name in [
        "jaeger_remote",
        "parentbased_jaeger_remote",
        "xray",
        "sometimes",
    ] {
        let error = Sampler::parse(name, None).unwrap_err();
        assert!(error.is_sampler());
        assert!(error.to_string().contains(name), "{error}");
        assert!(error.to_string().contains("parentbased_traceidratio"));
    }
    for argument in ["half", "1.5", "-0.1", "NaN"] {
        let error = Sampler::parse("traceidratio", Some(argument)).unwrap_err();
        assert!(error.to_string().contains(argument), "{error}");
    }
}

#[test]
fn ratios_are_limited_to_the_unit_interval() {
    assert_eq!(Sampler::trace_id_ratio(2.0).ratio(), 1.0);
    assert_eq!(Sampler::parent_based_ratio(-1.0).ratio(), 0.0);
    assert_eq!(Sampler::parent_based_ratio(f64::NAN).ratio(), 1.0);
    assert!(!Sampler::trace_id_ratio(0.3).is_parent_based());
}

/// A subscriber exporting to memory, sampled by `sampler`.
fn recording(
    sampler: Sampler,
) -> (
    impl tracing::Subscriber + Send + Sync,
    InMemorySpanExporter,
    SdkTracerProvider,
) {
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .with_sampler(sampler.to_sdk())
        .build();
    let subscriber = tracing_subscriber::registry()
        .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("test")));
    (subscriber, exporter, provider)
}

#[test]
fn adopted_spans_continue_the_carried_trace() {
    let parent =
        TraceContext::from_traceparent("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01")
            .unwrap();
    let (subscriber, exporter, _provider) = recording(Sampler::default());
    let (child, root) = crate::test_logs::with_default(subscriber, || {
        let span = tracing::info_span!("work");
        let child = adopt_span(&span, Some(parent)).unwrap();
        let other = tracing::info_span!("work");
        (child, adopt_span(&other, None).unwrap())
    });
    let spans = exporter.get_finished_spans().unwrap();
    assert_eq!(spans.len(), 2);
    let exported = |context: TraceContext| {
        spans
            .iter()
            .find(|span| {
                u64::from_be_bytes(span.span_context.span_id().to_bytes()) == context.span_id()
            })
            .expect("the context is the exported span's")
    };
    let continued = exported(child);
    assert_eq!(child.trace_id(), parent.trace_id());
    assert_eq!(
        u64::from_be_bytes(continued.parent_span_id.to_bytes()),
        parent.span_id()
    );
    assert!(continued.parent_span_is_remote);
    assert_ne!(root.trace_id(), parent.trace_id());
    assert!(root.is_sampled());
    // Without a layer there is no context to adopt.
    assert_eq!(adopt_span(&tracing::info_span!("work"), Some(parent)), None);
}

#[test]
fn linked_spans_start_a_trace_of_their_own_that_points_back() {
    let enqueuer =
        TraceContext::from_traceparent("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01")
            .unwrap();
    let (subscriber, exporter, _provider) = recording(Sampler::default());
    let run = crate::test_logs::with_default(subscriber, || {
        let span = tracing::info_span!(parent: None, "job.run");
        link_span(&span, enqueuer);
        adopt_span(&span, None).unwrap()
    });
    assert_ne!(run.trace_id(), enqueuer.trace_id(), "a trace of its own");
    let spans = exporter.get_finished_spans().unwrap();
    assert_eq!(spans.len(), 1);
    let links = &spans[0].links.links;
    assert_eq!(links.len(), 1);
    let link = &links[0].span_context;
    assert_eq!(
        u128::from_be_bytes(link.trace_id().to_bytes()),
        enqueuer.trace_id()
    );
    assert_eq!(
        u64::from_be_bytes(link.span_id().to_bytes()),
        enqueuer.span_id()
    );
    assert!(link.is_remote());
    // Without a layer it does nothing.
    link_span(&tracing::info_span!("work"), enqueuer);
}

#[test]
fn the_sampler_decides_for_new_traces_and_parents_for_the_rest() {
    let sampled =
        TraceContext::from_traceparent("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01")
            .unwrap();
    let unsampled =
        TraceContext::from_traceparent("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-00")
            .unwrap();
    let (subscriber, exporter, _provider) = recording(Sampler::parent_based_always_off());
    let (root, followed, dropped) = crate::test_logs::with_default(subscriber, || {
        let root = adopt_span(&tracing::info_span!("root"), None).unwrap();
        let followed = adopt_span(&tracing::info_span!("followed"), Some(sampled)).unwrap();
        let dropped = adopt_span(&tracing::info_span!("dropped"), Some(unsampled)).unwrap();
        (root, followed, dropped)
    });
    // A trace that is not sampled still has IDs to carry on.
    assert!(!root.is_sampled());
    assert!(followed.is_sampled());
    assert!(!dropped.is_sampled());
    assert_eq!(dropped.trace_id(), unsampled.trace_id());
    let names: Vec<_> = exporter
        .get_finished_spans()
        .unwrap()
        .into_iter()
        .map(|span| span.name.into_owned())
        .collect();
    assert_eq!(names, ["followed"]);
}

#[test]
fn log_records_are_posted_on_shutdown() {
    let (endpoint, received) = collector();
    let config = OtlpConfig::new(endpoint)
        .service_name("test-bot")
        .without_metrics()
        .without_traces();
    let pipeline = OtlpPipeline::start(&config).unwrap();
    assert!(pipeline.logger_provider().is_some());
    let subscriber = tracing_subscriber::registry().with(pipeline.log_layer());
    crate::test_logs::with_default(subscriber, || {
        tracing::warn!(guild = 42_u64, "the shard reconnected");
    });
    // No flush: shutting down sends what the batch still holds.
    pipeline.shutdown();
    let (line, content_type, body) = received.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_eq!(line, "POST /v1/logs HTTP/1.1");
    assert_eq!(content_type, "application/x-protobuf");
    assert!(contains(&body, b"the shard reconnected"));
    assert!(contains(&body, b"guild"));
    assert!(contains(&body, b"test-bot"));
}

#[test]
fn the_logs_endpoint_is_used_as_it_is() {
    let (endpoint, received) = collector();
    let config = OtlpConfig::new("http://127.0.0.1:9")
        .without_metrics()
        .without_traces()
        .logs_endpoint(format!(" {endpoint}/ingest/logs "));
    let pipeline = OtlpPipeline::start(&config).unwrap();
    let subscriber = tracing_subscriber::registry().with(pipeline.log_layer());
    crate::test_logs::with_default(subscriber, || tracing::info!("hello"));
    pipeline.flush();
    let (line, _, body) = received.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_eq!(line, "POST /ingest/logs HTTP/1.1");
    assert!(contains(&body, b"hello"));
    pipeline.shutdown();
}

#[test]
fn the_traces_and_metrics_exporter_settings_turn_their_export_off() {
    let config = OtlpConfig::new("http://127.0.0.1:9");
    let no_spans = config.clone().traces_exporter(" None ").unwrap();
    assert_eq!(no_spans, config.clone().without_traces());
    assert_eq!(no_spans.clone().traces_exporter("OTLP").unwrap(), config);
    let no_metrics = config.clone().metrics_exporter("none").unwrap();
    assert_eq!(no_metrics, config.clone().without_metrics());
    assert_eq!(no_metrics.clone().metrics_exporter("otlp").unwrap(), config);
    assert_eq!(config.clone().traces_exporter("").unwrap(), config);
    assert_eq!(config.clone().metrics_exporter(" ").unwrap(), config);
    let error = config.clone().traces_exporter("zipkin").unwrap_err();
    assert!(!error.is_sampler());
    let text = error.to_string();
    assert!(text.contains("traces exporter `zipkin`"), "{text}");
    assert!(text.contains("span export off"), "{text}");
    let text = config
        .clone()
        .metrics_exporter("prometheus")
        .unwrap_err()
        .to_string();
    assert!(text.contains("metrics exporter `prometheus`"), "{text}");
    assert!(text.contains("metric export off"), "{text}");
    let pipeline = OtlpPipeline::start(&no_spans.metrics_exporter("none").unwrap()).unwrap();
    assert!(pipeline.tracer_provider().is_none());
    assert!(pipeline.meter_provider().is_none());
    assert!(pipeline.logger_provider().is_some());
    pipeline.shutdown();
}

#[test]
fn the_logs_exporter_setting_turns_log_export_off() {
    let config = OtlpConfig::new("http://127.0.0.1:9");
    let off = config.clone().logs_exporter(" NONE ").unwrap();
    assert_eq!(off, config.clone().without_logs());
    assert_eq!(off.clone().logs_exporter("otlp").unwrap(), config);
    assert_eq!(config.clone().logs_exporter(" ").unwrap(), config);
    for name in ["console", "logging"] {
        let error = config.clone().logs_exporter(name).unwrap_err();
        assert!(!error.is_sampler());
        assert!(error.to_string().contains(name), "{error}");
        assert!(error.to_string().contains("none"), "{error}");
    }
    let pipeline = OtlpPipeline::start(&off.without_metrics()).unwrap();
    assert!(pipeline.logger_provider().is_none());
    assert!(pipeline.log_layer().is_none());
    assert!(pipeline.tracer_provider().is_some());
    pipeline.shutdown();
}

#[test]
fn log_records_carry_the_ids_of_the_enclosing_span() {
    let spans = InMemorySpanExporter::default();
    let logs = InMemoryLogExporter::default();
    let pipeline = OtlpPipeline {
        meter: None,
        tracer: Some(
            SdkTracerProvider::builder()
                .with_simple_exporter(spans.clone())
                .build(),
        ),
        logger: Some(
            SdkLoggerProvider::builder()
                .with_simple_exporter(logs.clone())
                .build(),
        ),
    };
    let subscriber = tracing_subscriber::registry()
        .with(pipeline.layer("test"))
        .with(pipeline.log_layer());
    let parent =
        TraceContext::from_traceparent("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01")
            .unwrap();
    let context = crate::test_logs::with_default(subscriber, || {
        tracing::info!("outside");
        let span = tracing::info_span!("handler");
        let context = adopt_span(&span, Some(parent)).unwrap();
        span.in_scope(|| tracing::error!(attempt = 2_i64, "inside"));
        context
    });
    pipeline.flush();
    let records = logs.get_emitted_logs().unwrap();
    assert_eq!(records.len(), 2);
    let body = |index: usize| match records[index].record.body() {
        Some(AnyValue::String(text)) => text.as_str().to_owned(),
        other => panic!("unexpected body {other:?}"),
    };
    assert_eq!(body(0), "outside");
    assert!(records[0].record.trace_context().is_none());
    assert_eq!(body(1), "inside");
    let inside = &records[1].record;
    assert_eq!(inside.severity_number(), Some(Severity::Error));
    let ids = inside.trace_context().expect("the record carries the span");
    assert_eq!(
        u128::from_be_bytes(ids.trace_id.to_bytes()),
        parent.trace_id()
    );
    assert_eq!(
        u64::from_be_bytes(ids.span_id.to_bytes()),
        context.span_id()
    );
    // The IDs are the ones of the span that is exported.
    let exported = spans.get_finished_spans().unwrap();
    assert_eq!(exported.len(), 1);
    assert_eq!(exported[0].span_context.span_id(), ids.span_id);
    pipeline.shutdown();
}
