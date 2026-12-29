# Traces and OpenTelemetry

You need this when you already run an OpenTelemetry collector and want
to follow one request through several processes.

Every event dispatch and interaction handler runs in a trace. The
`event.dispatch` and `handler` spans record its ID as `trace_id`, so
every log line of one piece of work, including those of your own code
and of the REST requests it makes, carries the same ID. The error
reference a user sees ("Something went wrong (ref `4bf92f`).") is
the first six hex digits of that trace ID: search the logs for
`trace_id=4bf92f` to find what happened.

The trace crosses processes in a split deployment, as a W3C
`traceparent`:

- `rda-proxy gateway` starts a trace for every event it receives (its
  `gateway.receive` span) and puts it in the event's envelope. The NATS
  and Kafka brokers also carry it as a `traceparent` message header, and
  the Redis broker as a `traceparent` field of the stream entry, for
  tools that read the stream; workers take it from there and fall back
  to the envelope's copy.
- A worker continues that trace: its `event.dispatch` or `handler` span
  is a child of the proxy's.
- A REST request a handler makes through `rda-proxy rest` sends the
  trace in a `traceparent` header, and the proxy logs it as `trace_id` on
  its `proxy.request` span. The header is never forwarded to Discord.

This works without any OpenTelemetry dependency. With the `otel-033`
feature, `Telemetry::otlp` also exports metrics, spans and logs to an
OpenTelemetry collector over OTLP/HTTP (protobuf), through RDA's own HTTP
client and TLS settings:

```rust
use rda::telemetry::{self, Telemetry};

telemetry::init_with(
    Telemetry::json()
        .otlp("http://otel-collector:4318")
        .service_name("music-bot")
        .resource_attribute("deployment.environment", "production"),
)?;
// ... build and run the client ...
telemetry::shutdown(); // send what is left before the process exits
```

`telemetry::init()` does the same from the standard
`OTEL_EXPORTER_OTLP_ENDPOINT`, `OTEL_SERVICE_NAME`, `OTEL_TRACES_SAMPLER`,
`OTEL_TRACES_SAMPLER_ARG`, `OTEL_TRACES_EXPORTER`,
`OTEL_METRICS_EXPORTER`, `OTEL_LOGS_EXPORTER` and
`OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` variables. The three exporter
variables accept `otlp` (the default) or `none`, which turns that
signal's export off; any other value (`console`, `zipkin`,
`prometheus`, ...) makes `init` fail with an error naming the variable.
A hosted collector asks for an API key: put it into
`OTEL_EXPORTER_OTLP_HEADERS`, as `name=value`.

- Metrics: the `rda_*` catalog, every 60 seconds, to
  `{endpoint}/v1/metrics`. A client built after `init_with` sends them on
  its own (besides serving `/metrics`); `.without_otlp_metrics()` or
  `OTEL_METRICS_EXPORTER=none` turns this off when Prometheus scrapes the
  bot instead.
- Spans: to `{endpoint}/v1/traces`, the spans `DEFAULT_TRACE_FILTER`
  passes (event dispatch, handlers, REST requests and your own INFO
  spans). Change it with `.trace_filter("warn,rda=debug,my_bot=info")`,
  independently of the log filter, or turn span export off with
  `.without_otlp_traces()` or `OTEL_TRACES_EXPORTER=none`. The exported trace IDs are the ones the log
  lines and error references show.
- Logs: to `{endpoint}/v1/logs` (or the full URL in
  `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` / `.otlp_logs_endpoint(...)`), every
  event the log filter passes, as an OTLP log record with its message,
  level, target and fields. An event inside an exported span carries the
  span's trace and span ID, so the backend (Loki, Elasticsearch, ...)
  links it to the trace. Records go out in batches (the standard
  `OTEL_BLRP_SCHEDULE_DELAY`, `OTEL_BLRP_MAX_QUEUE_SIZE`,
  `OTEL_BLRP_MAX_EXPORT_BATCH_SIZE` and `OTEL_BLRP_EXPORT_TIMEOUT`
  variables tune them) and on `telemetry::shutdown()`. Turn log export
  off with `.without_otlp_logs()` or `OTEL_LOGS_EXPORTER=none` when a log
  shipper already collects standard error; the log lines are written
  either way.

## Sampling

By default every trace is exported. To export a share of the traffic,
choose a sampler:

```rust
use rda::telemetry::{self, Sampler, Telemetry};

telemetry::init_with(
    Telemetry::json()
        .otlp("http://otel-collector:4318")
        .sampler(Sampler::parent_based_ratio(0.1)),
)?;
```

or set the standard variables, `OTEL_TRACES_SAMPLER=parentbased_traceidratio`
and `OTEL_TRACES_SAMPLER_ARG=0.1`. The supported values are `always_on`,
`always_off`, `traceidratio`, `parentbased_always_on` (the default),
`parentbased_always_off` and `parentbased_traceidratio`; the ratio is a
number from 0 to 1 (1 when unset). Any other value, including the remote
samplers `jaeger_remote` and `xray`, is refused at start-up rather than
silently replaced by the default.

A parent-based sampler decides only for traces that start in its own
process and follows the sampled flag of a `traceparent` it continues. In
a split deployment, set the ratio on `rda-proxy gateway`, where every
event's trace starts, and keep the workers on the default: they then
export exactly the traces the proxy sampled, with no partial traces. A
bot in one process samples its own events. A trace that is not sampled
keeps its IDs in log lines and error references; only its spans are not
exported.

## Export from the proxies

`rda-proxy rest` and `rda-proxy gateway` export their spans, metrics and
logs too, with `--otlp-endpoint` or the same `OTEL_EXPORTER_OTLP_ENDPOINT`
variable; the one endpoint turns on all three signals:

```sh
OTEL_EXPORTER_OTLP_ENDPOINT=http://otel-collector:4318 \
OTEL_TRACES_SAMPLER=parentbased_traceidratio OTEL_TRACES_SAMPLER_ARG=0.1 \
  rda-proxy gateway --redis redis://redis:6379
```

- `rda-proxy gateway` exports one `gateway.receive` span per event it
  publishes, with the shard, event name and sequence number. Its IDs are
  the envelope's `traceparent`, so a worker's `event.dispatch` and
  `handler` spans appear below it in the tracing backend.
- `rda-proxy rest` exports a `proxy.request` span per forwarded request,
  below the `rest.request` span of the client that sent it.
- `OTEL_SERVICE_NAME` names the service (default `rda-proxy-gateway` and
  `rda-proxy-rest`); `OTEL_TRACES_SAMPLER` and `OTEL_TRACES_SAMPLER_ARG`
  choose the sampler as above.
- Metrics: everything the proxy serves on its metrics port's `/metrics`
  (the shard metrics and the `rda_proxy_*` series of the gateway proxy,
  the REST and `rda_proxy_*` series of the REST proxy), under the same
  names and labels, every 60 seconds to `{endpoint}/v1/metrics`
  (`OTEL_METRIC_EXPORT_INTERVAL`, in milliseconds, changes the interval).
  `/metrics` keeps serving them; scrape one or the other, not both into
  the same Prometheus, or each value is stored twice.
- Logs: the log lines (the same `RUST_LOG` filter) as OTLP log records
  to `{endpoint}/v1/logs`, each written inside a `gateway.receive` or
  `proxy.request` span carrying that span's trace and span ID.
  `OTEL_LOGS_EXPORTER=none` turns log export off (when a log shipper
  already collects standard error), and `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT`
  sends the records to another full URL.
- `OTEL_TRACES_EXPORTER=none` and `OTEL_METRICS_EXPORTER=none` turn span
  and metric export off the same way, for example metrics when
  Prometheus scrapes `/metrics` instead; the endpoint then serves the
  remaining signals.
- A wrong endpoint, sampler or `OTEL_TRACES_EXPORTER`,
  `OTEL_METRICS_EXPORTER` or `OTEL_LOGS_EXPORTER` value stops the
  proxy at start-up with exit code 78. The spans, metric values and log
  records left are sent when the proxy shuts down.
- The OpenTelemetry support is the binary's default `otel-033` feature;
  a proxy built without it refuses `--otlp-endpoint`.

## Process-wide setup

OTLP export is process-wide like the log subscriber: `init_with`
installs the OpenTelemetry global meter and tracer providers and the
W3C trace context propagator, and nothing else in RDA installs global
state. A client flushes the export when it shuts down.

`deploy/otel/collector.yaml` is a starting point for a collector that
serves the metrics to Prometheus, sends the spans to Tempo or Jaeger and
the log records to Loki.
