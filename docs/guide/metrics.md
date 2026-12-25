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

What the bot exports, and where each value comes from:

| Area | Metrics | Recorded |
|---|---|---|
| Shards | `rda_gateway_shard_status{shard,state}` | from the client's health on each scrape |
| | `rda_gateway_latency_seconds{shard}` | on each acknowledged heartbeat |
| | `rda_gateway_reconnects_total{shard,code,kind}`, `rda_gateway_zombie_total{shard}`, `rda_gateway_reconnect_budget_exhausted_total{shard}` | when a connection ends |
| | `rda_gateway_session_lease_lost_total{shard,reason}` | when a shard with a persisted session loses its lease and stops |
| | `rda_gateway_events_total{event}` | per dispatch Discord sends |
| | `rda_gateway_oversized_total{event}` | per gateway message dropped for being larger than the message limit; the event is lost |
| | `rda_gateway_identify_queue_wait_seconds` | per IDENTIFY: how long the shard waited for its turn |
| | `rda_gateway_backpressure_resumes_total{shard}` | per connection closed because the handlers fell behind; Discord sends the missed events again |
| | `rda_gateway_backpressure_level{shard}` | `0` while the shard keeps up, `4` while it is offline because the handlers fell behind, `5` once they caught up and it resumes, `6` when it resumes after a minute although they did not |
| | `rda_gateway_decompress_errors_total{shard}`, `rda_gateway_seq_gaps_total{shard}`, `rda_gateway_seq_duplicates_total{shard}` | per message that could not be decompressed, and per event whose sequence number skipped ahead or came twice |
| | `rda_events_dropped_total{reason}`, `rda_events_quarantined_total` | per event that reached no handler: `oversized`, `interactions_full`, `low_priority` (too many presence and typing events waited), or set aside after it made the pipeline panic twice |
| | `rda_events_abandoned_total{reason}` | per queued event given up on: `key_cap` when one channel, server or member had more than 8 MiB of events waiting (the oldest go first), `budget` when the memory for received events was nearly full and the fullest queue was emptied |
| | `rda_gateway_guild_oversized_repeated_total{shard}` | once each time a guild's `GUILD_CREATE` is lost for the third time in a row; the guild is fetched over REST each time |
| | `rda_gateway_session_starts_remaining` | from `GET /gateway/bot`, then on every IDENTIFY and refresh |
| | `rda_gateway_shard_generation` | the shard generation the process serves, when several processes reshard together |
| | `rda_gateway_reshards_total{outcome}` | resharding across processes: `requested` (this process asked for a new generation), `cut_over`, `aborted` (a generation it prepared was given up) |
| Process | `rda_build_info{version,features}`, `rda_fatal_state{reason}`, `rda_degraded_mode{mode}`, `rda_clock_skew_seconds` | at start-up, on a fatal stop, on each scrape |
| | `rda_runtime_stall_seconds` | each time the async runtime was blocked for more than two seconds, how long: a handler does blocking work, which also delays heartbeats and answers. The log has a warning. Move the work into `tokio::task::spawn_blocking`. On Windows, waking up from standby counts too |
| | `rda_memory_pressure_level` | on each scrape, on Linux: `1` when some task of the container or service waited for memory for at least 10% of the last ten seconds, `2` when all of them did at once, else `0`. Read from the kernel's pressure stall information; without it there is no series |
| | `rda_task_restarts_total{task}` | per task of RDA that panicked and was started again, such as `event_lane`, which runs the events of one channel. A panic in a handler is in `rda_handler_panics_total` instead |
| | `rda_dns_failures_total`, `rda_tls_failures_total{kind}` | per failed name lookup and TLS handshake, of REST requests, the gateway and voice servers together. The kinds are `certificate` (not accepted: expired, wrong name, unknown issuer), `alert` (the server refused), `incompatible` (no common version or cipher), `protocol` (the answer was not TLS, as from a proxy in between), `setup` and `other` |
| REST | `rda_rest_requests_total{route,method,status}`, `rda_rest_request_duration_seconds{route}`, `rda_rest_ratelimit_wait_seconds{priority}`, `rda_rest_429_total{scope}`, `rda_cloudflare_ban_total`, `rda_rest_retries_total`, `rda_rest_timeouts_total` | per request |
| | `rda_rest_invalid_requests_window` | on each scrape |
| | `rda_rest_auth_mismatch_total{route}` | per request that Discord answered with 401 although the bot token works: the route needs other credentials, such as a user's OAuth2 token |
| | `rda_rest_coalesced_total{route}` | per `GET` that joined an identical one already in flight instead of being sent |
| | `rda_rest_pagination_pages_total{route}` | per page a pager fetched |
| | `rda_rest_circuit_state{class}` | when a [circuit breaker](outages.md#rest-outages-and-circuit-breakers) changes state |
| | `rda_rest_gateway_only_queued`, `rda_rest_gateway_only_dropped_total{reason}` | when a message send, edit or reaction starts or stops [waiting for the breakers](outages.md#rest-outages-and-circuit-breakers) while the bot is gateway-only, and per one given up (`expired`, `queue_full`) |
| Executor | `rda_executor_active_keys` | on each scrape |
| | `rda_executor_key_queue_depth` | per event queued: how many events of its key (channel, guild, member) wait |
| | `rda_executor_key_stuck_total` | per event handler that held its key longer than 3 seconds; move slow work into a task |
| | `rda_rest_dry_run_blocked_total{method}` | per request a [dry run](debugging.md#dry-runs) refused |
| Tooling | `rda_dry_run`, `rda_recording_active`, `rda_recording_dropped_total` | at start-up and on each scrape |
| Handlers | `rda_handler_duration_seconds{handler}`, `rda_handler_errors_total{handler,kind}`, `rda_handler_panics_total{handler}`, `rda_events_unknown_total`, `rda_events_parse_failed_total{event}` | per handler run or event |
| | `rda_handler_circuit_open{handler}` | `1` when an interaction handler's panic breaker opens (20 panics within a minute), `0` once its cooldown is over; read again on each scrape. Only handlers whose breaker opened have a series |
| Payload drift | `rda_model_missing_field_total{type,field}` | per field a received message, guild, channel, member, user, role, emoji or sticker lacked although RDA expects it; the field has its default then |
| | `rda_model_elements_degraded_total{type,reason}` | per list element left out because it did not parse (`dropped`), and per enum value or object shape this version does not know (`unknown_value`, `unknown_variant`). Rising counts: update RDA |
| Interactions | `rda_interaction_ack_latency_seconds{kind}`, `rda_interactions_expired_total`, `rda_interaction_callback_failures_total`, `rda_interactions_autodeferred_total`, `rda_interaction_claims_lost_total` | per interaction |
| | `rda_interaction_parse_partial_total` | per interaction with a part RDA could not read; its handler ran all the same |
| | `rda_edits_skipped_total{reason}` | per message that kept its buttons because it could not be edited when its View closed, its prompt finished or its flow timed out: `token_expired` (an ephemeral answer, 15 minutes after the interaction), `message_gone` (deleted, or ephemeral), `failed` |
| | `rda_collectors_active`, `rda_views_active`, `rda_collectors_rejected_total` | on each scrape: open waits and Views, and waits refused because too many were open |
| Monetization | `rda_entitlement_duplicates_total`, `rda_entitlement_reconciled_total` | per entitlement change that arrived a second time, and per change no event reported that reconciliation found |
| Jobs | `rda_jobs_enqueued_total{kind}` | per enqueue that saved a job |
| | `rda_jobs_claimed_total{queue}`, `rda_jobs_finished_total{kind,outcome}`, `rda_job_lease_lost_total{kind}` | as workers run jobs |
| | `rda_job_schedule_lag_seconds{queue}` | per claimed job: how long after it became due it was picked up |
| | `rda_job_duration_seconds{kind}`, `rda_job_attempts{kind}` | per run, and per finished or dead job: how many attempts it used |
| | `rda_jobs_due{queue}`, `rda_jobs_running{queue}`, `rda_jobs_dead{queue}` | from the store on each scrape |
| | `rda_jobs_catch_up{queue}` | `1` while a worker of the queue is behind and catching up at a paced rate, `0` once it has caught up |
| Tasks | `rda_task_runs_total{task,outcome}`, `rda_task_overruns_total{task}` | per run or tick |
| Voice | `rda_voice_dave_transitions_total`, `rda_voice_dave_failures_total{kind}`, `rda_voice_dave_required_total` | per DAVE transition executed; per failure (`encrypt`, `decrypt`, `commit`, `transition`, `recovery`); per connection refused with close code 4017 |
| Cache | `rda_cache_entities{resource}`; with the `memstats` feature `rda_cache_bytes_estimate{resource}` | on each scrape |
| | `rda_cache_guilds{state}` | on each scrape: the cached guilds in each [state](cache-states.md#cache-states-and-repairs) (`loading`, `ready`, `stale`, `suspect`, `unavailable`, `partial`) |
| | `rda_channel_visibility_changes_total{direction}` | per channel the bot can see again (`revealed`) or no longer (`hidden`) |
| | `rda_cache_evictions_total{resource}` | on each scrape: what the sweepers, the byte budget and the per-channel limits removed |
| | `rda_cache_refresh_total{outcome}` | per REST refresh of a [suspect guild](cache-states.md#cache-states-and-repairs) (`fetched`, `failed`, or `gone` when the bot is no longer in the guild and it was removed) |

The `handler` label is the command name, or the registered custom ID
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
