# Metrics and dashboards

RDA names what it measures with stable metric names, listed in
`rda_base::metrics` (`CATALOG` holds all of them with their type and
labels): `rda_gateway_shard_status{shard,state}`,
`rda_rest_requests_total{route,method,status}`, `rda_jobs_dead{queue}`
and so on. Renaming one is a breaking change, so dashboards and alerts
keep working. Labels are kept to low
cardinality: shard numbers and route templates, never guild or user IDs.

## The bot's `/metrics` endpoint

Every client records its metrics as it runs, in a registry it owns
(`client.metrics()`), and the health server
(`ClientBuilder::health_server`, which also answers the `/healthz` and
`/readyz` probes) serves them in the Prometheus text format on
`/metrics`:

```rust
let client = Client::from_env()?
    .health_server(([127, 0, 0, 1], 9100))
    .build()?;
```

On a loopback address `/metrics` is always served. On any other address
it is not (the server answers `404` and logs a warning at start-up),
because the metrics describe the bot's traffic in detail; allow it with
`.metrics_public()` when Prometheus reaches the bot over a private
network only, such as a pod IP in Kubernetes:

```rust
let client = Client::from_env()?
    .health_server(([0, 0, 0, 0], 9100))
    .metrics_public()
    .build()?;
```

Keep that port unreachable from the internet. `client.metrics_text()`
returns the same text, for serving it from your own HTTP server instead.

[Every metric of the bot](metrics-list.md) says what there is and what it counts.

The `handler` label is the whole command (`tag add` for a subcommand), or the registered custom ID
prefix of a component or modal handler (never the whole custom ID), or
the event name for event handlers. Durations are histograms with fixed
buckets from 5 ms to 5 minutes. A metric keeps at most 1,000 series;
past that, new label values are counted in one series labelled `other`.

The runtime stalls are measured by the client's own clock. A client built
with `ClientBuilder::clock` leaves that to you: start the clock's detector
with `RealClock::watch_with`, which calls you for each stall.

A REST client you pass to `run_with_http` reports to the bot's registry
too, unless you built it with a sink of its own
(`HttpBuilder::metrics`).

To send the metrics to another metrics system as well, give the client
a second sink with `ClientBuilder::metrics_sink`: the registry passes
every value it keeps on to it (the scraped values every 15 seconds).
`rda::metrics::MetricsFacade` (feature `metrics-025`) forwards to the
recorder installed for the `metrics` 0.25 crate, and
`rda::metrics::OtelMeterSink` (feature `otel-033`) to an OpenTelemetry
`Meter`; [OTLP export](tracing.md) sets the latter up on
its own.

An [HTTP bot](http-interactions.md) has no `/metrics` page. Give it a sink with
`HttpBotBuilder::metrics_sink`: one of these two, or an `Arc<Registry>` whose
`render()` your own server answers with.

## The REST proxy

`rda-proxy` serves `rda_rest_requests_total`, `rda_rest_429_total`,
`rda_rest_invalid_requests_window`, `rda_proxy_refusals_total` and
`rda_proxy_upstream_errors_total` on its metrics port (`/metrics`).
A request is counted by the bot and by the proxy: give
the two scrape jobs different `job` names.

`rda-proxy gateway` serves the shard metrics of a bot
(`rda_gateway_reconnects_total`, `rda_gateway_latency_seconds`,
`rda_gateway_events_total`, `rda_gateway_zombie_total`,
`rda_gateway_backpressure_level{shard}`, `rda_dns_failures_total`,
`rda_tls_failures_total{kind}`,
`rda_gateway_guild_oversized_repeated_total{shard}`, counted like in a
bot across all the proxy's shards) and its own:
`rda_proxy_gateway_published_total`,
`rda_proxy_gateway_publish_failures_total`,
`rda_proxy_gateway_commands_total{outcome}` (worker commands sent,
failed, stale or rejected), `rda_proxy_gateway_shards` and
`rda_proxy_gateway_shards_connected`.

The proxies' own metrics are in `rda_base::metrics::CATALOG` too
(`PROXY_REFUSALS_TOTAL`, `PROXY_GATEWAY_PUBLISHED_TOTAL`, ...), with the
same stability promise as the bot's. With `--otlp-endpoint` a proxy
also [exports them over OTLP](tracing.md#export-from-the-proxies).

## Dashboards and alerts

The repository has a starting point under `deploy/`, built on the names
above (a workspace test keeps them to names RDA reports):

- `deploy/grafana/`: three Grafana dashboards. Import them in Grafana and
  pick the Prometheus data source.
  - **RDA / Fleet**: shards by state and shards not ready (needs the
    bot's `/metrics`), session starts left, reconnects by kind, heartbeat
    latency, fatal and degraded states, versions.
  - **RDA / REST**: requests by status and route, 429s by scope, the
    invalid request window and Cloudflare bans (from the bot or the
    proxy), proxy refusals and upstream errors (proxy only), and the state
    of the [circuit breakers](outages.md#rest-outages-and-circuit-breakers).
  - **RDA / Interactions and jobs**: acknowledgement latency, expired
    interactions, handler errors and panics (needs the bot's `/metrics`),
    and jobs due, running and dead, finished by outcome and lost claims
    (needs a bot that runs `Jobs`).
- `deploy/prometheus/rda-rules.yaml`: basic alerts as a
  `PrometheusRule` (session starts running low, a shard not ready for
  five minutes, half of the invalid request limit used, Cloudflare bans,
  slow interaction acknowledgements, a shard that used its reconnect
  budget up, a fatal state, new dead jobs).
