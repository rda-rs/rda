# Changelog

All notable changes to RDA are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
All crates in the workspace share one version and one changelog.

## [Unreleased]

### Highlights

The first release of RDA, an easy and reliable Discord library for Rust.

- **Commands:** slash commands from plain `async fn`s with typed options,
  choices, autocomplete, subcommand groups and context menus; prefix
  commands from the same function; checks, cooldowns, a built-in help, and
  command syncing that only sends changes (`commands.lock`).
- **Components and modals:** buttons, select menus and forms routed by
  custom ID, signed Views that keep working after a restart, Components V2
  layouts, pagination and confirmation prompts.
- **Messages and servers:** embeds, files, polls, stickers, threads,
  webhooks, scheduled events, auto moderation and more, with permission and
  role hierarchy checks before a request is sent. Types and endpoints are
  generated from Discord's OpenAPI schema.
- **Reliable core:** rate limits respected before sending, gateway
  sessions protected from reconnect storms, interactions always answered
  in time, a cache with per-resource policies, graceful shutdown.
- **Background work:** recurring tasks (fixed rate, cron with time
  zones), retried background jobs and multi-step flows that survive
  restarts.
- **Scaling out:** Redis and Postgres stores, a REST proxy, a gateway
  proxy with workers on Redis Streams, NATS JetStream or Kafka, coordinated
  resharding across processes, HTTP-mode bots and Cloudflare Workers.
- **Voice:** music through Lavalink, or voice with DAVE end-to-end
  encryption without it.
- **Operations:** metrics and OpenTelemetry adapters, stable error codes
  with an explanation page each (`rda.rs/e/<code>`), recording and replay
  of production traffic.
- **Testing:** `rda-test` runs bots against a fake Discord with a
  controllable clock.
- **Tooling:** the `rda` command-line tool (`rda new`, `rda dev`, command
  diffs and syncs, invite links) and `rda-proxy`.

The sections below list everything in detail, as it was built before
this first release.

### Added

- Error codes. Every `rda::error::ErrorKind` and
  `rda_gateway::shard::close::FatalReason` variant has a stable code
  (`code()`, such as `rate-limited` or `token-invalid`) and a link to a
  page that explains it (`docs_url()`, `https://rda.rs/v/0.1/e/<code>`,
  for the release line in use). `Error::code()` and `Error::docs_url()`
  give the most specific ones: a start-up error after a shard stopped
  for good reports the shard's reason. Log lines of failed handlers and
  of stopped shards carry the fields `error_code` and `docs`; start-up
  errors, the proxy's exit message and the report printed without a
  `tracing` subscriber end with the link.
- The guide at [rda.rs](https://rda.rs) is published per release line
  (`/v/X.Y/guide/`, plus `/dev/` for `main`) with a version menu, has a
  troubleshooting chapter and a page for every error code, and all its
  Rust examples are compiled in CI. The crates' metadata and API
  documentation link to the site.
- `#[derive(RoleConnectionMetadata)]` and `rda::linked_roles`: a struct
  whose fields are an application's linked role values. Each field is
  one role connection metadata record, marked with its comparison
  (`#[meta(integer_gte, name = "Level")]`, `integer_lte`, `integer_eq`,
  `integer_neq`, `datetime_gte`, `datetime_lte`, `boolean_eq`,
  `boolean_neq`), with an optional `key`, `name`, `description` (the
  field's doc comment by default) and translations; a
  `#[meta(platform_username)]` field is the user's name on the
  platform. Discord's limits (five records, unique keys, key
  characters, lengths, locales) are compile errors. The derived
  `RoleMetadata` gives the records to register and turns a value into
  a user's role connection (integers and timestamps as strings,
  booleans as `1`/`0`, `None` left out). `IntegerValue`,
  `BooleanValue`, `DatetimeValue` and `PlatformUsername` take custom
  field types. `rda::http::oauth::validate_records` is now public.
- `LinkedRoles` (feature `oauth`): `start` makes the verification link
  with the `identify` and `role_connections.write` scopes, `complete`
  checks the callback, stores the user's token, computes the user's
  values with the `resolve` closure and pushes them; `push`,
  `push_values` and `unlink` act later with the stored token, refreshed
  once per user; `register_metadata` registers the records. With
  `gateway`, `push_job` and `refresh_task` push every listed user again
  on a schedule as one job per user, giving up on users who must verify
  again.

- Job workers catch up after an outage without flooding Discord: when
  the oldest due job has waited longer than twice the poll interval, a
  worker enters catch-up mode, starts jobs through a token bucket (20
  per second by default, held to half of the REST budget's background
  share) and claims a window of due jobs ahead that it starts partition
  by partition in turn, so one guild's backlog does not hold back the
  others. It leaves the mode once it has caught up. Configure it with
  `Jobs::catch_up` or `Worker::catch_up` and `CatchUp` (`lag`, `rate`,
  `burst`, `window`, `follow_rest_budget`, `disabled`); watch it with
  `Jobs::is_catching_up` and the `rda_jobs_catch_up{queue}` gauge.
- `Schedule::partition` puts a job in a fairness partition; jobs
  enqueued with `Schedule::guild` are in their guild's partition. The
  partition is saved in the job's envelope as `"p"`; jobs saved
  without one read as before.
- `Http::global_limit` returns the client's share of the global rate
  limit in requests per second.
- `rda::oauth` (feature `oauth`, native targets): the OAuth2
  authorization code grant from link to self-refreshing user token, on
  top of `rda::http::oauth`. `OAuthManager::authorize` stores a random
  128-bit `state` and a PKCE verifier in the bot's store for ten
  minutes and returns the URL; `callback` takes the pending
  authorization back exactly once (`StateMismatch` for an unknown,
  expired or reused state), checks the issuer and Discord's answer and
  exchanges the code, optionally bound to the browser session
  (`Callback::session_state`). User tokens are kept in a `TokenStore`;
  `KvTokenStore` encrypts them with AES-256-GCM under a `TokenKey`
  (from base64 or an environment variable, with key rotation) and binds
  each record to its user. `OAuthManager::token` and `http` refresh a
  token 60 seconds before it expires, once at a time per user (a lock
  in the process, a lease per user across processes, the new token
  stored with compare-and-set before use); a refused refresh token
  deletes the record and returns `Reauthorize`. `revoke` ends an
  authorization at Discord and deletes the token.
- `rda_rt::crypto::fill_random` (secure random bytes) and `AeadKey`
  (AES-256-GCM with random nonces), from the TLS backend's library on
  native targets.
- Every REST pager (`guild_members`, `guild_bans`, `channel_messages`,
  the archived thread lists, `entitlements`, `scheduled_event_users`,
  `answer_voters`, `reaction_users`, `pins` and the audit log) takes
  `max_pages(n)`: the walk ends after `n` pages and its checkpoint stays
  resumable, so a job can walk a long list a few pages per run. The
  engine exposes it as `Paginator::set_max_pages`, `max_pages` and
  `pages_fetched`.
- `ClientBuilder::chunk_guilds(true)` requests the full member list of
  every guild whose `GUILD_CREATE` holds fewer members than its member
  count, and of every guild restored over REST, so the
  `GUILD_MEMBERS_CHUNK` answers fill the cache. Each shard sends one
  request at a time, at most one a second, respects the per-guild limit
  on full member lists (waiting out local and Discord rate limits),
  pauses while disconnected, cancels its requests and queue on a new
  session and drops guilds the bot leaves. `build()` fails when the
  client lacks the `GUILD_MEMBERS` intent.
- `rda_test::flow::FlowHarness` (feature `flows` of rda-test, on by
  default) drives a flow end to end: it starts the flow from a slash
  command, answers its prompts by button action or label, select or
  modal (`click`, `select`, `submit`), moves the test clock
  (`advance`) and runs the flow timeouts that became due
  (`run_due_jobs`), restarts the bot on the same store and signing key
  (`restart`, `restart_with` for changed routes, `restart_on` to reopen
  a store file) and reads where an instance stands (`instance`).
- `rda::flow::inspect` (feature `test-util`) reads the saved state of a
  flow instance from the store as a `FlowSnapshot`: its flow and
  version, its `FlowStatus` (running, finished, timed out or failed),
  its owner, the keys of the recorded steps, the prompt it waits for and
  how many prompts it has shown.
- `OTEL_TRACES_EXPORTER` and `OTEL_METRICS_EXPORTER`: like
  `OTEL_LOGS_EXPORTER`, `otlp` keeps a signal's OTLP export on and
  `none` turns it off, in `Telemetry::from_env` / `telemetry::init()`
  and in `rda-proxy rest` and `rda-proxy gateway`; a blank value changes
  nothing and any other value is refused with an error naming the
  variable (the proxies exit with code 78).
  `OtlpConfig::traces_exporter` and `OtlpConfig::metrics_exporter` apply
  the values in `rda_http::otlp`.
- Flow step spans in `rda::flow`: every step a run reaches is a
  `flow.step` span inside the interaction's span, recording the flow,
  instance, step key and kind, and whether the step was replayed or
  executed. The flow record keeps the trace context of the interaction
  that started the instance (record format 2; format 1 records are still
  read), and the steps of later turns link to it.
- Job and task spans in `rda::jobs` and `rda::tasks`: every job run is
  a `job.run` span (kind `consumer`) that starts a trace of its own with
  an OpenTelemetry link to the trace that enqueued the job, recording
  the job's name, ID, attempt, queue, store kind, the linked trace ID
  and the run's outcome (`completed`, `retry`, `dead`, `snoozed`,
  `expired`, `released`, `lost` or `interrupted`; failed runs get the
  status `ERROR`). Enqueueing is a short `job.enqueue` span (kind
  `producer`) in the enqueuer's trace, recording the job's name, queue,
  store kind, ID and outcome (`created`, `existing` or `failed`); its
  trace context is saved with the job, so every run links to the
  enqueue span. Runs of plain and singleton tasks are root `task.run` spans; an
  occurrence of a cluster task runs inside its job's `job.run` span.
  `rda_http::otlp::link_span` adds such a link to any span.
- Jobs keep the trace context of the work that enqueued them:
  `NewJob::trace` saves a W3C `traceparent` with the job and
  `ClaimedJob::trace` hands it back with every claim, also after a
  release and after a dead job is retried. Every backend stores it: the
  memory and local stores (local store format version 4, migrated on
  open), Redis (a `t` field in the job hash) and Postgres (schema
  migration 8 adds a `trace` column to `jobs` and `dead_jobs`; a
  `TransactionalJob` names it in its statement, with the same five
  parameters). Jobs saved before come back without one, and a value
  that does not parse only drops the link. The conformance suite checks
  it with `conformance::trace_contexts`.
- `RawValue::to_typed` reads a raw value as a model type without
  consuming it, copying out only what the type keeps; use it instead of
  `clone().into_typed()` when the raw value must stay available.
- `InteractionData::parse_borrowed` reads an interaction's `data` where
  it is in the payload, with the same result and drift report as
  `parse_reported` on a clone of it.
- `deploy/otel/collector.yaml` has a logs pipeline that passes the
  exported log records to Loki over OTLP/HTTP; the Helm chart's
  `values.yaml` and the Dockerfiles mention log export and
  `OTEL_LOGS_EXPORTER=none`.
- Log export from `rda-proxy rest` and `rda-proxy gateway`:
  `--otlp-endpoint` now turns on logs next to spans and metrics. The log
  lines (same `RUST_LOG` filter) go to `{endpoint}/v1/logs` as OTLP
  records carrying the trace and span ID of the `gateway.receive` or
  `proxy.request` span they are written in, and the records left are
  sent on shutdown. `OTEL_LOGS_EXPORTER=none` turns log export off and
  `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` sends the records elsewhere.
- Log export over OTLP in `rda::telemetry` (`otel-033`): with
  `Telemetry::otlp`, every event the log filter passes is also exported
  as an OTLP log record carrying the trace and span ID of its exported
  span. `Telemetry::otlp_logs(false)` or `OTEL_LOGS_EXPORTER=none` turns
  it off; `Telemetry::otlp_logs_endpoint` and
  `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` send the records elsewhere.
  `telemetry::flush` and `telemetry::shutdown` include them.
- OTLP log export in `rda_http::otlp` (feature `otel-033`):
  `OtlpPipeline::log_layer` turns `tracing` events into OTLP log records
  posted to `{endpoint}/v1/logs`, carrying the trace and span ID of the
  enclosing exported span so backends link logs to traces.
  `OtlpConfig::logs`, `OtlpConfig::logs_exporter` (the
  `OTEL_LOGS_EXPORTER` values `otlp` and `none`) and
  `OtlpConfig::logs_endpoint` (as `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT`);
  batching follows the `OTEL_BLRP_*` variables. `flush` and `shutdown`
  send the records left.
- The metric catalog (`rda_base::metrics::CATALOG`) lists the metrics
  `rda-proxy` serves on its own `/metrics`: `PROXY_REFUSALS_TOTAL`,
  `PROXY_UPSTREAM_ERRORS_TOTAL`, `PROXY_SHARED_LIMITS_UP`,
  `PROXY_SHARED_LIMIT_WAITS_TOTAL`, `PROXY_SHARED_LIMIT_ERRORS_TOTAL`,
  `PROXY_GATEWAY_PUBLISHED_TOTAL`, `PROXY_GATEWAY_PUBLISH_FAILURES_TOTAL`,
  `PROXY_GATEWAY_PROJECTION_FAILURES_TOTAL`,
  `PROXY_GATEWAY_COMMANDS_TOTAL`, `PROXY_GATEWAY_SHARDS` and
  `PROXY_GATEWAY_SHARDS_CONNECTED`, with the names, labels and help texts
  the proxies already served.
- Metric export from `rda-proxy rest` and `rda-proxy gateway`: with
  `--otlp-endpoint` the proxies also send everything they serve on
  `/metrics` to the collector, under the same names and labels, every
  60 seconds (`OTEL_METRIC_EXPORT_INTERVAL`) and once more on shutdown.
- `rda_http::otlp::OtlpPipeline::meter`: a meter of the pipeline's meter
  provider, for `rda_base::metrics::OtelMeterSink`.
- NATS and Kafka consumers take an event's trace context from the
  message's `traceparent` header when it is valid, and fall back to the
  envelope's copy, like the Redis broker's stream field; a quarantined
  event keeps the header. `rda_gateway::source::log::LogEntry` has a
  `traceparent` field (`LogEntry::with_traceparent`) for logs that read
  headers, and `MemoryLog` keeps the header too.
- Span export from `rda-proxy rest` and `rda-proxy gateway`:
  `--otlp-endpoint` (or `OTEL_EXPORTER_OTLP_ENDPOINT`), named by
  `OTEL_SERVICE_NAME` (default `rda-proxy-rest` / `rda-proxy-gateway`).
  The gateway proxy exports a `gateway.receive` span per event whose IDs
  are the envelope's `traceparent`, so workers' spans have their parent
  in the collector; the REST proxy's `proxy.request` span continues the
  client's trace. Spans left are flushed on shutdown. Default feature
  `otel-033` of the binary.
- Trace sampling: `rda::telemetry::Sampler` and `Telemetry::sampler`
  (always on/off, trace ID ratio and their parent-based forms; default
  parent-based always on), also from `OTEL_TRACES_SAMPLER` and
  `OTEL_TRACES_SAMPLER_ARG` in `Telemetry::from_env` and in the proxies.
  Unsupported values are refused instead of replaced by the default.
- `rda_http::otlp` (feature `otel-033`): the OTLP pipeline behind
  `rda::telemetry` and the proxies (`OtlpConfig`, `OtlpPipeline`,
  `Sampler`, `adopt_span`).
- The Redis Streams broker stores an event's `traceparent` in a stream
  field of its own, next to the envelope, like the NATS and Kafka
  headers; consumers prefer it and fall back to the envelope's copy.

- The Helm chart's `values.yaml`, the `rda-proxy` Dockerfile and
  `deploy/docker/bot.Dockerfile` show commented
  `OTEL_EXPORTER_OTLP_ENDPOINT`, `OTEL_SERVICE_NAME` and
  `OTEL_TRACES_SAMPLER` settings for each component, pointing at
  `deploy/otel/collector.yaml`.
- `deploy/otel/collector.yaml`: an OpenTelemetry Collector
  configuration that receives a bot's OTLP export and passes metrics to
  Prometheus and spans to Tempo or Jaeger.
- Span export over OTLP (`otel-033`): with `Telemetry::otlp`,
  `telemetry::init_with` adds a `tracing-opentelemetry` layer, so event
  dispatch, interaction handler and REST request spans (and the bot's
  own spans inside them) go to `{endpoint}/v1/traces`. Spans are
  filtered by `DEFAULT_TRACE_FILTER` or `Telemetry::trace_filter`,
  independently of the log filter; `Telemetry::otlp_traces(false)`
  exports metrics only. A handler's span continues the trace its event
  carried, and its trace ID is the one logged as `trace_id`. `init_with`
  also installs the global tracer provider and the W3C trace context
  propagator; `telemetry::flush` and `telemetry::shutdown` cover spans.
- A client set up with `HttpBuilder::rest_proxy` sends the W3C
  `traceparent` of the current trace with requests to the proxy, and
  `rda-proxy rest` records its trace ID as `trace_id` on the
  `proxy.request` span. The header is never forwarded to Discord.
- Event handlers and interaction handlers run in a trace: the one
  their event carried from the gateway proxy (a child span of it), or a
  new one. The `event.dispatch` and `handler` spans record it as
  `trace_id`, and `rda_base::trace::current` returns it inside the
  handler.
- Trace context from the gateway proxy to the worker: `rda-proxy
  gateway` starts a trace for every event it publishes and sends it in
  the envelope's `traceparent`; the log broker also hands it to the log
  (`Append::traceparent`), and the NATS and Kafka logs store it in a
  `traceparent` message header. A worker's event source passes it on in
  the new `trace` fields of `ShardEvent::Dispatch`, the dispatch
  `Envelope` and `InteractionFrame` (`Envelope::with_trace`,
  `InteractionFrame::with_trace`); a malformed value is dropped.
- `rda_base::trace`: the W3C `TraceContext` (trace ID, span ID, sampled
  flag) with `traceparent` parsing and formatting by the W3C rules,
  random roots and children, and `correlation_id` (the trace ID's first
  six hex digits). `TraceContext::scope` makes a context current while
  a future runs, on any executor and without a tracing subscriber;
  `trace::current` reads it.
- Feature `otel-033` of `rda`: OTLP export in `rda::telemetry`.
  `Telemetry::otlp(endpoint)` (with `service_name`,
  `resource_attribute` and `otlp_metrics`) makes `init_with` start an
  OpenTelemetry meter provider that sends metrics to
  `{endpoint}/v1/metrics` over OTLP/HTTP with protobuf bodies, through
  rda-http's own transport and TLS settings (no second HTTP client), and
  installs it as the global meter provider; nothing else installs
  global providers. `Telemetry::from_env` also reads
  `OTEL_EXPORTER_OTLP_ENDPOINT` and `OTEL_SERVICE_NAME`. Clients built
  afterwards send their metrics there unless given a `metrics_sink`
  (`telemetry::meter_sink`), and flush the export when they shut down;
  `telemetry::flush` and `telemetry::shutdown` do it by hand.
  `TelemetryError` explains an invalid endpoint. The export runs on
  native targets only.
- Feature `otel-033` of `rda-base`: `OtelMeterSink`, a `MetricsSink`
  that records RDA's metrics into an OpenTelemetry 0.33 `Meter`, one
  instrument per catalog metric (`u64` counters, `f64` gauges, `f64`
  histograms with the catalog's bucket bounds), with the catalog's help
  text, unit (`s`, `By`) and label names as attribute keys. It only uses
  the meter it is given.
- Feature `metrics-025` (`rda-base`, forwarded by `rda`):
  `MetricsFacade`, a `MetricsSink` that forwards RDA's metrics to the
  `metrics` 0.25 facade with their catalog names, label names, help
  texts and units, so any `metrics` exporter receives them. It never
  installs a recorder.
- `Registry::with_forward` passes every value a registry records on to
  a second sink (overflow-folded labels included; `replace_gauge`
  forwards `0` for the series it removed), and
  `ClientBuilder::metrics_sink` uses it: the client keeps serving
  `/metrics` from its registry and sends the same values to the sink,
  reading its state gauges every `METRICS_COLLECT_INTERVAL` (15 s) while
  it runs so push-based systems get them without a scrape.
- The model types written by hand now report payload drift like the
  generated ones: a `Sku` without `name`, `slug` or `flags` and an OAuth2
  `TokenResponse` without `scope` count under
  `rda_model_missing_field_total{type,field}`, and a `SkuKind` this
  version does not know, an `ActivityButton` or a `RateLimitMetadata` of
  an unknown shape under `rda_model_elements_degraded_total{type,reason}`.
  What parses and what fails is unchanged.
- `InteractionData::parse_reported`, `InteractionDetails::parse_reported`
  and `ResolvedData::from_raw_reported` read incoming interactions like
  their unreported counterparts and add what they tolerated to a
  `DecodeReport`: a field that is absent or cannot be read as a missing
  field of its type (for example `CommandData`/`name`), an option,
  modal component or resolved entry that cannot be read as a dropped
  element, unknown interaction, component, option and channel types as
  unknown values or shapes, and what the parsers of the resolved users,
  members, roles, messages and attachments tolerated.
  `DecodeReport::note` lets code that reads payloads by hand add its own
  degradations.
- The interaction worker records what the second-stage reading of each
  interaction tolerated (including unreadable entitlements, invoking
  users and members) in the REST client's metrics sink, under
  `rda_model_missing_field_total` and `rda_model_elements_degraded_total`.
- Redis Cluster support in `rda-redis` (feature `cluster`; `rda`
  feature `redis-cluster`; always on in `rda-proxy`). Connect with a
  `redis+cluster://host:port,host:port` URL (`rediss+cluster://` for
  TLS) or `RedisStore::cluster`. The store, identify queue, shared rate
  limits, cache projection, interaction claims and the event broker
  work on a cluster with the same key names as on one server: every
  script already touches the keys of one hash tag, batches across slots
  are split per slot, the job wake-ups subscribe on one seed node at a
  time, and broker consumers that hold several partitions read them
  with non-blocking reads (waiting up to 250 ms between empty rounds).
  A plain `redis://` URL that names a cluster node now fails at connect
  with an error that says to use `redis+cluster://`.
  `RedisStore::is_cluster` tells which kind of connection a store has.

- When the gateway proxy's automatic defer (`--auto-defer-after`)
  fails (Discord refuses it, it comes too late, or the request does not
  get through), the proxy now releases the interaction's claim, so a
  worker that gets there in time answers with an initial response
  instead of trying to fill in a placeholder that does not exist. The
  proxy's claim reads as being sent until Discord accepted the defer;
  `InteractionClaims::confirm` and `InteractionClaims::release` settle
  it with an atomic compare-and-set that never touches a claim someone
  else holds. A worker that finds a claim being sent waits up to 3
  seconds for it to settle. `InteractionClaims::claim` now returns a
  `ClaimOutcome` (`Taken`, `Held` or `Sending`).
- `rda_base::metrics::PROXY_GATEWAY_AUTO_DEFER_TOTAL`: the proxy's
  `rda_proxy_gateway_auto_defer_total{outcome}` is now in the metrics
  catalog.

- While the bot is gateway-only (the REST host's circuit breaker, or all
  five route groups', is open), message sends, edits and the bot's own
  reactions with the bot token wait for the breakers to close instead of
  failing at once: up to the request's `max_wait`, at most 30 seconds,
  with at most 1,000 waiting requests per client. They wake as soon as a
  probe succeeds; past either limit they fail with
  `HttpError::CircuitOpen` as before. Other routes still fail fast, and
  interaction responses still pass no breaker. New metrics
  `rda_rest_gateway_only_queued` and
  `rda_rest_gateway_only_dropped_total{reason}`.
- Shards split across processes reshard together when the processes
  share a store (Redis or PostgreSQL). A 4011 close no longer stops such
  a client: it asks for a new shard generation in the store, every
  process starts its shard range scaled to the new count while its old
  shards keep serving (the new shards fill the cache, their events and
  interactions are withheld), and all processes cut over once every new
  shard is connected, keeping their old shards five seconds longer. A
  preparation that misses its deadline is given up and asked for again.
  A process started after a reshard scales its configured range to the
  current generation. With persisted sessions (`persist`), each shard
  generation keeps its own session records and leases: a process takes
  the leases of its new shards before starting them, saves the sessions
  of its serving and its prepared shards at shutdown, and a restart
  resumes the sessions of the generation the bot runs, so a deploy
  during or after a reshard resumes the right sessions. After the
  cut-over the old shards close with code 1000 and release their leases.

- `rda reshard status` shows the shard generation of processes that
  reshard together on a shared store, and `rda reshard request --shards
  N` asks them to move to N shards ahead of a 4011. The bot's client
  answers through its store when run with `RDA_RESHARD_REQUEST` and
  `RDA_RESHARD_RESPONSE`, without connecting.

- `rda-proxy gateway` reshards together with the bot's other gateway
  processes instead of stopping on 4011 (unless `--gateway-url` is set):
  it follows the shard generation record in Redis, starts its scaled
  shard range held (events neither published nor cached, leases in the
  new generation), reports it ready, and at the cut-over publishes from
  the new shards, announces the new shard count to the workers, moves
  the worker command streams and closes the old shards with code 1000
  after 5 seconds. An event both generations of one proxy deliver is
  published once. Each generation's shards use their own session
  epochs and session records; a restart resumes the generation the bot
  runs. Metrics `rda_gateway_shard_generation` and
  `rda_gateway_reshards_total{outcome}`.

- `rda_gateway::persist::lease`: `LeaseKeeper` keeps a process's shard
  session leases renewed (every third of the TTL, retried every tenth
  while the store is unavailable) and gives a lease up when the store
  reports it lost or no renewal was confirmed for 0.6 of the TTL,
  reporting which and why (`LeaseLoss`); `acquire` takes a shard's lease,
  waiting while another process holds it. The client's persisted
  sessions and the gateway proxy use it.

- `rda_gateway::persist::generation`: the process side of resharding
  across processes. `next_total` and `preparation_lead` size the next
  shard generation and its deadline from the identify pacing, `rescale`
  derives the part of the new generation a process runs from its
  current shard range (processes splitting the old count split the new
  one the same way without talking to each other), and
  `GenerationWatch` follows the shared generation record and gives up a
  preparation past its deadline. New metrics
  `rda_gateway_shard_generation` and `rda_gateway_reshards_total{outcome}`.
  `GenerationSteps` and `steps` turn record changes into the
  `GenerationStep`s a process acts on (prepare, cut over, abandoned),
  `ReadyWatch` holds a process's new shards until the cut-over and
  tells when each received `READY` (`report_ready` then reports them),
  and `GENERATION_EPOCHS` keeps the session epochs of two generations
  apart.
- `rda reshard request` now checks the bot's shared session start
  count before writing the request: it is refused, saying how many
  starts are left and when they reset, when they do not cover the new
  shard count plus the reserve for single shards, or when no count is
  known. `--force` (or a client with `allow_mass_identify`) skips the
  check. `rda_gateway::shard::identify::default_reserve` exposes the
  default reserve.
- `rda fatal status|clear` shows and deletes the crash-loop marker a
  bot keeps in its store after a fatal error, so a start after fixing
  the cause connects at once. The bot's client answers when run with
  `RDA_FATAL_REQUEST` and `RDA_FATAL_RESPONSE`, without connecting.
- `rda-proxy fatal status|clear`, with the options of `rda-proxy
  gateway`, shows and deletes the gateway proxy's crash-loop marker
  through Redis only, so a start after fixing the cause connects at
  once.
- `rda-proxy gateway` honours and writes the client's crash-loop
  marker in its Redis: a stop with exit code 78 (a rejected token, also
  a 401 from `GET /gateway/bot`, which now exits with 78 instead of 1;
  close codes 4004, 4010, 4012 to 4014; 4011 when the proxy cannot
  reshard) makes the next start with the same token, `--intents` and
  `--shards` wait before it contacts Discord, 1 minute doubling up to
  30 minutes. Meanwhile `/healthz` answers `fatal: <reason>` and
  `/readyz` fails; the marker is deleted once every shard has a session.
- `rda_gateway::persist::fatal`: the crash-loop marker protocol of the
  client as a shared building block. `FatalMarkers` reads (`pending`),
  records, clears and, for operator tools, shows (`status`) and deletes
  (`remove`) the fatal error marker of a token in any `Kv`; `delay`,
  `FIRST_DELAY`, `MAX_DELAY` and `MARKER_TTL` describe the backoff. The
  client now uses it; its behaviour is unchanged.

- The processes of a bot that share a store (Redis or PostgreSQL) share
  one daily session start count: `rda_store::identify::SessionStartLedger`
  keeps it, and `SessionStartGate::ledger` makes the gate record every
  answer of `GET /gateway/bot`, read the shared count before a shard
  takes a start or a mass identify is checked, and spend each start
  there too. The client attaches it when its store is shared, and
  `rda-proxy gateway` always does. A process now sees the starts of the
  others at once; when the store is unreachable it counts locally as
  before.

- `rda_store::generation`: the shard generation record through which the
  processes of a bot agree on its shard count. `GenerationStore` requests
  the next generation (one compare-and-set wins when several processes
  ask at once), collects ready reports from the processes running its
  shards, cuts over in the write that makes every shard ready, and gives
  up a preparation after its deadline. It works on every `Kv` backend.
  `SessionStore::generation(g)` scopes session records and leases to one
  generation, so the shards of an old and a new generation never share a
  lease; generation 0 keeps the existing keys.

- Downloads from Discord's CDN (`Http::download` and the attachment
  helpers built on it) pass a circuit breaker of their own,
  `CircuitClass::CdnHost` (`class="cdn"` in `rda_rest_circuit_state`),
  with the same thresholds as the API's breakers. A CDN outage makes
  downloads fail fast with `HttpError::CircuitOpen` without touching the
  API's breakers, and an API outage never stops downloads or counts
  toward `gateway_only`. `CircuitClass::ALL` now has eight classes.

- `rda replay summary <FILE>` and `rda replay dump <FILE>` inspect a
  recording without the bot: the summary shows the duration, shards,
  redaction, events by name, reconnects and invalid sessions, and REST
  calls by route and outcome; the dump lists entries filtered by
  `--kind`, `--event`, `--route`, `--shard` and a `--from`/`--to` time
  window, or prints the raw lines with `--json`.

- Recordings (`rda::record`) now hold the gateway's Reconnect (opcode 7)
  and Invalid Session (opcode 9) frames as well as dispatches, in format
  version 2; version 1 files still load. `GatewayEntry::signal` tells
  them apart (`GatewaySignal::Reconnect`,
  `GatewaySignal::InvalidSession { resumable }`), and the new
  `FrameTap::control` hook (a default method) shows these frames to a
  tap. A replay (`rda_test::replay`) starts a new session epoch on every
  later `READY` of a shard, so events after a lost session are handled
  in order, and lists the frames in `ReplayReport::signals` with
  `ReplayReport::sessions(shard)`.

- `rda_postgres::PostgresLedger` (`PostgresStore::ledger()`), a
  transactional consumable ledger: `begin_credit` opens a transaction
  that holds the entitlement (an advisory lock; `CreditStart::Busy`
  while another transaction credits it) and writes its row in the new
  `consumable_ledger` table, keyed by the entitlement ID. The credit is
  given in that transaction, with `LedgerCredit::add_balance` on the new
  `balances` table or, with the `tokio-postgres-07` feature, your own
  statements on `LedgerCredit::connection()`, and `commit` commits both:
  a purchase is credited exactly when its record exists, so a crash or a
  second process can never credit it twice. `finish` records the consume
  on Discord, `unfinished` lists credits still to be consumed, and
  `balance`/`spend` read and take from balances (never below zero).
  Credit transactions left idle longer than `idle_timeout` (10 minutes)
  are ended by the server. The schema moves to version 7.
- `ConsumableLedger` is transactional on a store made with
  `Store::postgres` or `Store::from_postgres`: `ConsumableLedger::new`
  picks the Postgres ledger by itself, and the new
  `redeem_transactional(via, entitlement, async |entitlement, credit|
  ..)` runs the credit inside the transaction that writes the record
  (`credit.add_balance(..)`), so a purchase can no longer be credited
  twice by a crash between the credit and its record, a store failure
  or a second process. `ConsumableLedger::postgres()` reads and spends
  the balances. The plain `redeem` also uses the Postgres table there
  (no claim TTL; `claim_ttl` bounds an idle credit transaction).
  `ConsumableLedger::finish_pending(&http)` consumes credited purchases
  whose consume was never recorded (they would keep the user from
  buying again), and `EntitlementEvents::finish_ledger(ledger)` runs it
  with every reconciliation pass (`Reconciled::ledger`).
  `Store::as_postgres()` returns the Postgres backend of a store.
- The bot reports payload drift: every gateway event and REST response
  it parses adds what the parse tolerated to
  `rda_model_missing_field_total{type,field}` and
  `rda_model_elements_degraded_total{type,reason}` on `/metrics`
  (`rda_gateway::pipeline::process::parse_reported` and
  `RawResponse::model` with the REST client's sink). The gateway
  pipeline also no longer copies each event before parsing it with the
  default JSON backend.
- An element of a list of messages, channels, threads, members, roles,
  users, emojis or stickers that does not parse is left out instead of
  failing the whole payload, and counted as
  `Degradation::DroppedElement`, so one malformed channel no longer
  loses a `GUILD_CREATE`. Payloads that match the model parse as fast as
  before; only a payload whose first parse fails is parsed a second
  time. With the in-place `json-simd` backend, `FromJson::from_json`
  cannot parse a second time; `from_json_reported` can.
- `rda_model::decode`: `DecodeReport` counts what a parse tolerated
  instead of failing (`Degradation::MissingField` for a field a
  frequently received type lacked and read as its default,
  `UnknownValue` for an enum value and `UnknownVariant` for an object
  shape this version does not know), with the static type and field
  names involved. `FromJson::from_json_reported` and
  `DispatchEvent::from_json_reported` fill it without changing the
  buffer, and `DecodeReport::record` adds it to a metrics sink as
  `rda_model_missing_field_total{type,field}` and
  `rda_model_elements_degraded_total{type,reason}`.
- `rda::plugin::ReactionRoles`, a plugin that gives members roles for
  reacting to a message: `ReactionRoles::new().message(id).bind(emoji,
  role)`, per message in `ReactionRoleMode::Toggle` (removing the
  reaction removes the role), `AddOnly` or `Unique` (one role of the
  message at a time). It works from the raw reaction events, without the
  message in the cache, ignores bots and uses the role preflight.
- Scheduled event recurrence rules are checked before sending against
  the shapes Discord accepts from bots (weekday sets of daily events, one
  weekday for weekly and monthly events, one date for yearly events,
  `interval` 2 only for weekly events, no `count`, `end` or
  `by_year_day`); a rule outside them is a user error.
- The permission preflight covers editing and deleting scheduled events
  and soundboard sounds: Manage Events or Manage Expressions, or the
  matching Create permission for the bot's own event or sound, plus the
  event channel's permissions.
- `AutoModTrigger::member_profile(keywords)` creates auto moderation
  rules that check member profiles (with `regex` and `allow` like keyword
  rules), and `AutoModAction::block_interactions()` keeps a flagged
  member from using text, voice and other interactions.
- `rda::playback::PlaybackControl` (features `voice` or `lavalink`): the
  playback commands a voice `TrackHandle` and a Lavalink `Player` share
  (`pause`, `resume`, `stop`, `seek`, `set_volume` in percent with 100
  unchanged and 1000 the maximum, and `state()`), so a command can be
  written once for both backends.
- `rda-proxy gateway --auto-defer-after 2s` (or
  `RDA_PROXY_AUTO_DEFER_AFTER`; 500ms to 2500ms, off by default, Redis
  broker only): the proxy defers an interaction that no worker has read
  that long after it was published, with the defer the worker would
  send (type 5, ephemeral for ephemeral commands, or type 6 for a
  component), after taking the interaction's claim so it never answers
  next to a worker. Only interactions the workers' registry allows are
  deferred; autocomplete and `defer = off` commands never are. Counted
  in `rda_proxy_gateway_auto_defer_total{outcome}`.
- Workers on `Broker::redis` take each interaction's claim in Redis
  before the initial response. When the gateway proxy deferred the
  interaction first, the responder continues on the deferred path (a
  `reply` fills in the placeholder, an `update` edits the message, a
  modal returns `ModalTooLate`) and counts
  `rda_interaction_claims_lost_total`. The worker also publishes which
  commands, components and modals the proxy may defer, from their
  `defer` and `ephemeral` settings.
- `CommandSpec::has_subcommands()` tells whether a command is a group.
- `rda_redis::broker::claims` (feature `unstable-broker`): a claim key
  per interaction (`InteractionClaims::claim`, `SET NX`, kept 15
  minutes) that decides whether a worker or the gateway proxy sends the
  initial response, whether a consumer group has read a stream entry
  yet (`delivered`), and the `DeferRegistry` workers publish to tell the
  gateway proxy which commands, components and modals it may defer.
- `VoiceBuilder::calls_per_mixer_thread(n)` sets how many calls share a
  mixer thread (default 16).
- Voice metrics: `rda_voice_dave_transitions_total`,
  `rda_voice_dave_failures_total{kind}` and `rda_voice_dave_required_total`.
  `VoiceBuilder::metrics(sink)` and `Voice::attach_metrics(sink)` choose
  the sink; a voice manager given to `ClientBuilder::voice` reports to
  the bot's registry.
- While every running voice recording is limited to certain users, the
  call asks the voice server (Media Sink Wants) to send only their audio;
  other members' audio no longer reaches the bot.
- `Call::voice_privacy_code()` gives the 30-digit voice privacy code of
  an end-to-end encrypted call, and `Call::verification_code(user)` the
  45-digit verification code of the bot and a member (computed on a
  blocking thread; errors in `rda_voice::VerificationError`).
- `rda_voice::receive::writer` saves recordings to files:
  `OggOpusWriter` stores a user's received Opus frames in an Ogg Opus
  file without re-encoding, `WavWriter` their decoded audio as 16-bit
  stereo WAV, and `PerUser` keeps one writer per user. Pauses are
  filled with silence so files play in real time; `FrameWriter` is the
  trait for other formats.
- `rda_rt::tls::Identity` (a certificate chain and its private key) and
  `rda_rt::tls::TrustRoots` (private CA certificates), both read from
  PEM, for connections inside a deployment that use a private CA and
  client certificates (mutual TLS).
- `rda_http::proxy::ProxyTls` and `RestProxy::tls(..)`: reach an
  `https://` REST proxy whose certificate comes from a private CA
  (`trust`) and that requires a client certificate (`identity`). Only
  requests to the proxy use these settings; requests straight to
  Discord keep the operating system's store.
  `ReqwestTransport::with_proxy_tls` builds such a transport for other
  requests to a proxy.
- `rda-proxy rest` and `rda-proxy gateway` serve TLS with
  `--tls-cert-file` and `--tls-key-file` (the REST proxy's data port, the
  gateway proxy's management port) and accept only clients with a
  certificate from `--tls-client-ca-file` (mutual TLS). Client
  certificates count as authentication off loopback, like a proxy
  secret; the gateway proxy requires them for `/snapshot/{partition}`
  only, so health checks need none.
- `RedisSource::snapshot_tls(..)` and `LogSource::snapshot_tls(..)`: broker
  workers download partition snapshots from gateway proxies over TLS
  with a private CA and a client certificate.
- Crash-loop protection: a client with a durable `Store` records a run
  that stopped with a configuration error (rejected token, disallowed
  intents, fatal gateway close) and makes the next start with the same
  token, intents and shard range wait before contacting Discord (1
  minute, doubling up to 30 minutes, in store time). Health shows
  `Fatal` with the last reason while liveness passes; other settings
  start at once, and the record is cleared once a run is ready.

- `rda::helpers::content_safe(&cache, guild, text, &options)` writes
  mentions as names from the cache (nickname in the guild, else display
  name; role and channel names) and neutralises `@everyone` and
  `@here`. `rda::interaction::CleanContent` is a slash and prefix
  parameter (also `Option<CleanContent>` and `#[option(rest)]`) that
  delivers the user's text cleaned that way.
- Cache lookups: `cache.channel(id)` finds a guild channel without its
  guild, `cache.guild_ids()` lists the cached guilds and
  `cache.mutual_guilds(user)` the guilds where the user is a cached
  member. `GuildStructure::channel_named` and `emoji_named` find by
  exact name, `GuildStructure::display_color(roles)` gives the primary
  color of a member's highest colored role, and
  `GuildCache::member_named(name)` matches a cached member's username,
  then nickname, then global name.
- More `Color` constants besides the brand colors (`BLURPLE`, `GREEN`,
  `YELLOW`, `FUCHSIA`, `RED`): `TEAL`, `BLUE`, `PURPLE`, `MAGENTA`,
  `GOLD`, `ORANGE` and their `DARK_*` shades, `DARK_GREEN`, `DARK_RED`,
  `EMERALD` and `ALIZARIN` (the classic green and red), the greys
  `LIGHTER_GREY`, `LIGHT_GREY`, `DARK_GREY`, `DARKER_GREY`, `GREYPLE`,
  and `OLD_BLURPLE`, `NOT_QUITE_BLACK`, `DARK_BUT_NOT_BLACK`.
- `rda_model::format::MessageBuilder` assembles message text: `push`,
  `push_safe` (markdown escaped, mentions broken), `push_bold`,
  `push_italic`, `push_underline`, `push_strike`, `push_spoiler`,
  `push_code`, `push_codeblock(language, text)`, `mention(target)`,
  `quote`, `newline`, then `build()`. `format::Mentionable` covers the
  IDs, `Mention` and the model objects with a `mention()` method. Limits
  are not checked; `split_message` cuts long results.
- `rda_model::format::strip_markdown(text)` removes Discord's markdown
  markers (emphasis, spoilers, code fences and a block's language line,
  quotes, headings, subtext, list bullets, masked links, escapes) and
  keeps the text; code is kept exactly, and `10 * 5` or `snake_case`
  stay as typed. `format::content_safe(text, &ContentSafe, &names)`
  writes user, role and channel mentions as `@name` / `#name` from a
  `MentionNames` lookup (unknown IDs become `@unknown-user`,
  `@unknown-role`, `#unknown-channel`) and breaks `@everyone` and
  `@here`; names put in cannot ping either.
- Parsing mentions and invites: `Mention::parse(text)` reads `<@id>`,
  `<@!id>`, `<@&id>` and `<#id>`; `UserId::from_mention`,
  `RoleId::from_mention` and `ChannelId::from_mention` read one kind.
  `rda_model::utils::args::InviteCode::parse` takes a code or a
  `discord.gg`, `discord.com/invite` or `discordapp.com/invite` link
  and is a prefix command argument (`FromArg`). `fetch_invite` and
  `delete_invite` now refuse text that is neither a code nor an invite
  link with a user error before sending anything.
- `TaskControl` controls a recurring task while the bot runs:
  `pause()`, `resume()`, `run_now()` (one extra run that respects the
  overlap policy), `set_every(..)` and `set_cron(..)`, and `is_paused()`,
  `next_run()` and `runs()`. Get it with `tasks.get("name")` or
  `tasks.of::<my_task>()` from `ctx.tasks()` (every handler context) or
  `client.tasks()`. Control is local to the process; cluster tasks
  refuse it with `TaskControlError::Cluster`.
- `PrefixSpec::args` lists how a prefix command's parameters are typed
  (`PrefixArg`: one value, the rest of the text, a greedy list or a
  `--flag`, required or not, with a description and a hint), and
  `PrefixSpec::usage()` renders it (`ban <user> [reason...]`).
  `#[command(prefix)]` fills it in. `FromArg::USAGE_HINT` gives a type's
  hint: `CodeBlock` shows as `<code (code block)>`, `KeyValueArgs` as
  `<fields (key=value ...)>`.
- The built-in prefix help (`prefix_help`) builds its usage line and
  option list from `PrefixSpec::args`: flags show as `[--name]`, greedy
  lists and rest parameters as `<name...>`, and greedy lists (which have
  no slash form) are listed among the options too.
- `#[task(count = n)]` (`TaskOptions::count`) stops a task after `n`
  runs in the process, and `before = path` / `after = path`
  (`TaskOptions::before`, `TaskOptions::after`) run once before its first
  run and after its last one, also at shutdown and when a singleton loses
  its lease. `TaskControl::is_finished` reports a task that stopped for
  good.
- `AttachmentExt` (in the prelude) for interaction attachments and
  message attachments: `file.bytes(&ctx).await` downloads the file and
  `file.save(&ctx, path).await` writes it to disk (not on wasm32). The
  download accepts at most the attachment's declared size unless
  `.max_size(..)` says otherwise; a larger file is a user error.
- `Http::download(url, max_size)` fetches a file from Discord's CDN
  (`cdn.discordapp.com`, `media.discordapp.net`) through the client's
  transport, without the bot token and outside the API rate limiter;
  other hosts are refused before anything is sent.
- Thread helpers: `guild.active_threads(&ctx)` lists a guild's active
  threads with the bot's memberships; `thread.join_thread(&ctx)` and
  `thread.leave_thread(&ctx)` add the bot to a thread and remove it.
- `message.fetch_reference(&ctx)` returns the message a message refers
  to (a reply's original, a crosspost's source, a forwarded message):
  the copy Discord sent along when there is one, otherwise a fetch;
  `None` for no reference or a deleted original. `AsMessage` gains a
  defaulted `reference()` returning the new `Reference` enum.
- User and invite lookups: `ctx.resolve().user(id)` (`Resolver::user`)
  answers from the cache's users, else with `GET /users/{id}`;
  `user_id.fetch(&ctx)` always asks Discord; `rda::ext::fetch_invite(&ctx,
  code_or_link)` looks up an invite by code or `discord.gg` /
  `discord.com/invite` link, with `.with_counts()` and
  `.scheduled_event(id)`.
- Member shortcuts on `GuildIdExt`: `move_member`, `disconnect_member`,
  `server_mute`, `server_deafen` and `set_roles` return a pre-filled
  `EditMember`; `add_roles(&ctx, user, [..])` gives several roles at
  once, in one request computed from the cached roles when the cache
  keeps the member (none when they have every role), otherwise one Add
  Guild Member Role request per role.
- `guild.edit_member(&ctx, user)` returns an `EditMember` builder that
  changes a member's nickname (`nick`, `clear_nick`), roles (`roles`,
  replacing all), voice state (`mute`, `deafen`, `move_to`,
  `disconnect`) and timeout (`timeout`, `timeout_until`,
  `clear_timeout`) in one Modify Guild Member request, with an audit log
  reason, and resolves to the updated member. The permission preflight
  checks every change: Manage Nicknames and the role hierarchy for the
  nickname, Manage Roles and the rank of each role added or removed,
  Mute, Deafen or Move Members in the member's cached voice channel,
  Connect and Move Members in the destination, Moderate Members and the
  hierarchy for a timeout. `set_nickname` and `timeout` now run through
  the same code.
- `CodeBlock` and `KeyValueArgs` parameter types
  (`rda::interaction::prefix`): a code span or fenced block with its
  language, and `key=value` pairs with quoted values. They read the same
  text from a prefix command and from a slash command's string option.
  `Args::key_value` in `rda-model` reads one pair.

- `#[option(greedy)]` and `#[option(flag)]` for prefix commands: a
  greedy `Vec<T>` takes one argument or more while they parse (in
  `prefix_only` commands, since Discord has no list options), and a
  flag `bool` is set by `--name` anywhere in the text and is an
  optional boolean option in the slash form.

- A `Message` parameter: in prefix commands it reads a message link, a
  `channel-message` pair or a message ID in the current channel, in
  slash commands a string option with the same text, and fetches the
  message. Only messages of the server (or DM) the command was used in
  are found, in another channel only when the cache shows the user may
  read it; missing bot access is answered with the permissions it needs.

- Prefix commands take channels: `ResolvedChannel`, `TextChannel`,
  `VoiceChannel`, `Thread` and `ForumChannel` parameters read a mention,
  ID or name (cache first, then Discord), limited to the server the
  command was used in and to channels the user can see.
  `ResolvedChannel::from_guild_channel` and
  `ResolvedChannel::from_thread` build the resolved form of a channel.

- Per-server prefixes read asynchronously: `PrefixConfig::guild_config`
  takes the prefixes from each server's `GuildConfig<T>` settings
  (served from the store's cache, so a change through `update` applies
  to the next message), and `PrefixConfig::dynamic_async` runs an async
  function per message. Each lookup is bounded by
  `PrefixConfig::lookup_timeout` (two seconds by default); a lookup that
  fails or takes longer is logged and the message is matched against the
  static prefixes and the mention only. `GuildConfig<T>` is now a
  `HybridExtract`, usable in prefix commands.

- A lasting typing indicator: `ctx.typing_guard()` and
  `channel.typing_guard(&ctx)?` (`TypingExt`, in the prelude) return a
  `TypingGuard` that sends Trigger Typing Indicator every eight seconds
  (Discord shows it for ten) in a tracked task until it is dropped, the
  bot shuts down or Discord refuses the request for good.
  `#[command(prefix, typing)]` keeps it on while a prefix command runs.

- `Ctx::prefix()` (the prefix a prefix command was invoked with, as
  typed; `None` for an interaction) and `Ctx::invocation()` (the
  command as the user typed it, without options: `"!cfg put"`,
  `"<@id> roll"`, or `"/config set"` for a slash command), for usage and
  help messages.

- Moderation predicates for every member type (`ModerationExt`, in the
  prelude with `ModerationAction` and `ModerationBlock`):
  `member.bannable(&ctx, &cache)`, `kickable`, `moderatable` (timeouts)
  and `manageable` (nickname and roles) say whether the bot may act on
  the member; `member.moderation_block(&ctx, &cache, action)` says why
  not; `member.moderation_block_by(&ctx, &cache, ctx.member()?, action)`
  and `rda::helpers::moderation::can_moderate` answer for the moderator
  who used the command, whose rank Discord does not check. The cache
  gains `Cache::moderation_by_bot` and `Cache::moderation_by`, and
  `ErrorKind::PermissionsUnknown` reports a question the cache cannot
  answer (guild not loaded, the bot's membership or a role not cached).
  It is a user error: the user is asked to try again in a moment ("The
  server is not loaded yet; try again in a moment.", built in English
  and German, translatable under `rda-permissions-unknown`), and its
  culprit is `Infra` with `RetryClass::Backoff`.
- `rda_model::permissions::moderation`: `check_moderation(guild, actor,
  target, action, now)` answers whether a member (the bot or a
  moderator) may kick, ban, time out or manage another member, with the
  self, owner, permission, Administrator-timeout and role hierarchy
  rules (position, then ID on ties; the same highest role blocks). A
  refusal is a typed `ModerationBlock` (`TargetIsSelf`, `TargetIsOwner`,
  `MissingPermission(Permissions)`, `TargetIsAdministrator`,
  `RoleHierarchy { target_role, actor_role }`) that reads as a sentence.
- `ClientBuilder::views_secret_from_env("VIEW_SECRET")`: the custom ID
  signer for persistent Views and flows in one call, from the variable
  or the file `VIEW_SECRET_FILE` names. A missing, empty, unreadable or
  too short secret makes `build()` fail with a message naming the
  variable.
- `#[command(permissions = BAN_MEMBERS)]` (also on `#[group]`) and
  `CommandBuilder::permissions` / `GroupBuilder::permissions`: the
  default member permissions, the user's and the bot's requirement in
  one key. `default_permissions`, `user_permissions` and
  `bot_permissions` still set each side alone and win over the
  shorthand.
- `rda::interaction::autocomplete::filter` and `filter_by`: pick
  autocomplete suggestions from a list, case-insensitively, those
  starting with the typed text first, then those containing it, at most
  25. The autocomplete examples read sibling options typed
  (`ctx.option::<Kind>("kind")`) instead of as strings.
- `Timestamp` arithmetic with `std::time::Duration`: `+`, `-`, `+=` and
  `-=` (panicking outside the years 0000 to 9999, like `Instant`),
  `checked_add`, `checked_sub`, `saturating_add`, `saturating_sub`,
  `checked_duration_since`, and the `Timestamp::MIN`/`MAX` constants, so
  `ctx.now() + hours(2)` replaces the round trip through `Wall`.
- A shortcut on `Timestamp` for every Discord timestamp style:
  `relative()`, `short_time()`, `medium_time()`, `short_date()`,
  `long_date()`, `long_date_short_time()`, `full_date_short_time()`,
  `short_date_short_time()` and `short_date_medium_time()`.
- `#[option(default = expr)]` on `#[command]` parameters and
  `#[derive(Args)]` fields: the option is registered as optional, the
  parameter keeps its plain type, and a missing option (or a missing word
  in a prefix use) takes the expression's value.
- `#[view]` on an inherent impl block makes the type a `View`: its
  `render` moves into the impl, and each `#[action] async fn` becomes a
  variant of a generated `{Type}Action` enum whose custom ID text is the
  method name. `ui.button("+1", Self::inc)` names an action by its method
  (a method without `#[action]` fails the render with an error naming
  it), `CounterAction::Inc` by value. Parameters after the context are
  extractors, as in commands. `#[view(persistent)]` also implements
  `PersistentView`, with `name`, `version`, `state_in_kv`,
  `remove_on_expiry` and a `ttl` method in the block.
  `#[derive(ViewAction)]` implements `ViewAction` for a fieldless enum
  with `snake_case` names. `view`, `action`, `ViewAction` and (with
  `persistent-views`) `PersistentView` are in the prelude.
- The `voice` feature of `rda`: RDA's own voice client (`rda-voice`) as
  `rda::voice::Voice` and friends, and `ClientBuilder::voice(voice)`,
  which makes it the voice backend and provides it as `State<Voice>` in
  one call (instead of `.voice_connector(Arc::new(voice.clone()))
  .state(voice)`). `voice-receive` adds receiving audio.
- The `full` feature of `rda`: every stable feature with the preferred
  backends (all but `tls-ring`, `compress-zstd`, `worker-09`, the
  `unstable-*` features and `test-util`).
- The `tls-ring` feature of `rda`: TLS and signature checks through ring
  instead of aws-lc-rs, for builds without aws-lc's C library (faster
  clean builds; no post-quantum key exchange). With `default-features =
  false` and `tls-ring`, aws-lc-rs is not in the dependency tree.
  `rda::tls::TlsBackend::selected()` tells which backend a build uses.
  The lower-level crates (`rda-http`, `rda-gateway`, `rda-voice`,
  `rda-lavalink`, `rda-redis`, `rda-postgres`, `rda-nats`, `rda-kafka`,
  `rda-test`) have the same `tls-aws-lc` and `tls-ring` features.
- `rda_rt::tls`: the rustls client configuration of RDA's connections,
  with the crypto provider named explicitly instead of taken from
  rustls's process-wide default. The features `tls-aws-lc` and
  `tls-ring` of `rda-rt` pick the backend; `tls-aws-lc` wins when both
  are on (`TlsBackend::selected`). With `tls-ring` alone, `rda_rt::crypto`
  uses ring on native targets too.
- The `anyhow` feature of `rda`: `rda::Error::downcast_ref` sees through
  an `anyhow::Error` to the error it was made from, and
  `From<rda::Error> for anyhow::Error` (native targets) lets helpers that
  return `anyhow::Result` use `?` on RDA's results; an RDA error that goes
  through `anyhow` and back keeps its kind, so a user error is still
  shown to the user.
- Internal handler errors are visible without a logger: when no
  `tracing` subscriber is installed, an error that shows the user
  "Something went wrong (ref ...)" is also written to standard error,
  once, with the handler's name, the same reference and the error's
  causes. Installing a subscriber (for example `rda::telemetry::init()`)
  turns the fallback off.
- `HttpBuilder::global_limit_split(processes)` shares the bot's global
  limit evenly between processes that each run their own rate limiter
  with the same token: each allows `global_limit / processes` requests
  per second (at least 1), whichever order `global_limit` and the split
  are set in.
- The clock skew estimate is cross-checked against the `Date` header of
  Discord's REST responses: `ClockSkewTracker::record_server_date` takes
  a reading (the interaction worker feeds it the latest one), and while
  the estimate and the header disagree by more than the header's
  one-second resolution plus `rda_base::skew::DATE_TOLERANCE`,
  `ClockSkewTracker::valid` returns `None`, so interaction deadlines are
  not corrected with it; a WARN is logged once.
  `ClockSkew::agrees_with_date` is the check itself.
- `Http::server_date()` returns the `Date` header of the latest response
  that came straight from Discord (not through a REST proxy) with the
  instant it arrived, as a `ServerDate`: a coarse reading of Discord's
  clock, to within a second.
- `Priority::scope(future)` runs a future with a default request
  priority: every request it sends without its own `.priority(..)` goes
  with that priority instead of `Realtime`, and `Priority::current()`
  reads it. Scopes nest, and interaction-token routes keep the
  `Interaction` priority inside any scope. `Priority::of(route)` now
  returns the scope's priority for non-interaction routes.
- `rda new --template plugin` creates a plugin as a library crate: a
  `Plugin` that registers a command and its settings as state, refusing
  invalid settings at `build()`, with tests that set it up on a client
  and answer the command through `rda-test`'s `TestBot`. The name
  `rda-test` is now reserved for new projects.
- `rda new --template production` creates a bot set up to run sharded
  on Kubernetes: a Redis store, the shard range of each pod from
  `BOT_POD_ORDINAL`, `BOT_SHARDS_PER_POD` and `BOT_SHARD_TOTAL`, saved
  sessions, leader-only command sync, `rda::telemetry` logs and the
  health server with metrics, together with a distroless `Dockerfile`,
  a `.dockerignore` and a `k8s/statefulset.yaml` that sets those
  variables and reads the token and the Redis URL from a secret.
- `rda webhooks enable --url <URL> [--events <TYPES>]` sets the
  application's webhook events URL and event types and turns the events
  on; `rda webhooks disable` turns them off and `rda webhooks status`
  shows the settings, exiting with 1 when Discord disabled the events.
  The URL (`https://` with a host) and the event types are checked
  before anything is sent.
- `rda skus pull` writes the application's SKUs into `skus.lock` for
  `include_skus!`, keeping the names already in the file, adding new SKUs
  and removing deleted ones (subscription groups are left out).
  `--check` writes nothing and exits with 1 while the file is missing or
  names a SKU that no longer exists or changed its kind, for CI;
  `--file` picks another path.
- `TestBot::grant_entitlement(sku, user)` (`rda-test`) grants a test
  user a purchase and returns the entitlement Discord would report.
  The user's later interactions carry it, and the test bot's mock
  Discord lists it, returns it by ID and marks it consumed, so ledgers,
  entitlement streams and reconciliation can be tested end to end.
- An `HttpBot` serving webhook events gives the entitlement streams they
  feed (`WebhookEvents::entitlement_events`) its own REST client when it
  starts serving, so such a stream no longer needs
  `EntitlementEvents::http`; a client set there is kept.
  `WebhookEvents::entitlement_events` is now available without the
  `gateway` feature, for HTTP-only bots.
- Voice messages: `Reply::voice_message(VoiceMessage)` attaches a
  recording with its duration and waveform (`rda::builders::voice`) and
  sets the voice message flag. The recording is uploaded with an
  `audio/` content type (`audio/ogg` unless `content_type` says
  otherwise) and the waveform is base64-encoded. `validate` enforces
  Discord's rules (one recording and nothing else, an audio content
  type, at most 300 waveform samples) and `validate_edit` refuses voice
  messages, which cannot be edited. With the permission preflight on,
  `channel.send` checks Send Voice Messages.
- `Reply::sticker` and `Reply::stickers` add up to 3 stickers to a
  message (`MAX_STICKERS`), sent with new channel messages, replies to
  received messages and forum posts. A sticker-only reply is not
  empty. `validate` refuses more than 3 stickers and stickers in a
  Components V2 message; `validate_edit` refuses stickers, since an
  edit cannot add them.
- `Cache::member(guild, user)`: a cached member looked up from the whole
  cache, short for `cache.guild(guild)?.member(user)`.
- The guide's "Messages" page explains what a message sent through
  the bare `Http` client (`ctx.http()`) skips compared with one sent
  through a context: the outgoing middleware, the client's
  `allowed_mentions` default and the permission preflight. The
  `http()` accessors of every context say the same.
- `builtins::prefix_help()`: a prefix-only `help` command listing the
  prefix commands and group subcommands with the prefix the user typed,
  and showing one with its usage, aliases and options. New texts
  `rda-help-usage`, `rda-help-aliases` and `rda-help-empty-prefix`
  (English and German built in).
- Edit tracking for prefix commands: `PrefixConfig::edit_tracking` with
  `EditTracking` runs a command again when its message text is edited
  within a window, editing the earlier answer instead of posting a new
  one, and optionally deletes the answer with the invocation. Memory is
  bounded by the window and a capacity; time comes from the client's
  clock.
- Prefix groups: `#[group(prefix, aliases = [..])]` (and `prefix_only`)
  invokes subcommands from messages (`!config set lang de`), matching
  subcommand names and aliases, applying the groups' checks,
  permissions, middleware and error handlers, and answering a missing or
  unknown subcommand with the choices. New `Command::prefix_subcommands`,
  `Command::call_prefix_at` and `prefix::prefix_subcommand_at` for
  hand-written groups.
- Prefix-only commands: `#[command(prefix_only)]` (or
  `Command::is_prefix_only`) makes a command that answers messages only.
  It is left out of the commands synced with Discord (also by the
  `register` built-in), gets no interactions and is not listed by
  `/help`.
- Prefix commands accept `User`, `Member` and `GuildRole` parameters
  (and `Option` of them; feature `cache`), so hybrid commands can take
  the same objects as slash commands. A mention or ID is fetched; any
  other word is looked up by name, ignoring case: users and members by
  username, display name or nickname through Discord's member search,
  roles by name from the cache or Discord. Unknown IDs, names that match
  nothing and names several objects share are answered with a clear
  argument error; an optional parameter whose name matches nothing reads
  as `None` and leaves the word for the next option.
- `rda_model::utils::args::MessageLink`: a message link
  (`https://discord.com/channels/{server}/{channel}/{message}`, also on
  the `canary.`, `ptb.`, `www.` and legacy `discordapp.com` hosts, with
  `@me` for DMs) parsed into its server, channel and message IDs. It is
  a `FromArg` for prefix commands and a string `SlashOption`, so hybrid
  commands can take one.
- Role checks in `rda::interaction::checks`: `requires_role(role)` and
  `any_role(roles)` let only members with one of the roles use a
  command. They work for slash and prefix uses, as
  `check = requires_role(MODERATOR)` / `check = any_role(A, B)` in
  `#[command]` and `#[group]` (also inside `all(..)` and `any(..)`), as
  `requires_role` / `any_role` on `CommandBuilder` and `GroupBuilder`,
  and as command middleware for plugins and scopes. Uses outside a
  server are refused with "This only works in a server."; a member
  without the role gets the new `rda-missing-role` text (English and
  German). `rda-test`'s `Invocation::member_roles` sets the invoking
  member's roles.
- A Components V2 section in the guide's "Components and modals" page
  (containers, sections, text displays, thumbnails, media galleries,
  files, separators and the rules of the `IS_COMPONENTS_V2` flag), and
  the `components_v2` example.
- Component validation refuses thumbnail and media gallery alt text over
  1024 characters (`component::MAX_ALT_TEXT_CHARS`) before sending,
  naming the item by its path.
- The guide's "Guild features" page (`docs/guide/guild-features.md`):
  scheduled events, auto moderation rules, stages, the soundboard,
  onboarding and the welcome screen.
- Onboarding and welcome screen helpers on `GuildIdExt`:
  `fetch_onboarding`, `edit_onboarding` (`EditOnboarding`, with
  `enabled`, `mode`, `default_channels`, `prompts` and `reason`),
  `fetch_welcome_screen` and `edit_welcome_screen` (`EditWelcomeScreen`,
  with `enabled`, `description`, `clear_description`, `channels` and
  `reason`). Prompts are written as `PromptDraft` and
  `PromptOptionDraft`; fetched prompts convert with `From` so they can
  be kept when the list is replaced, and new prompts get placeholder IDs.
  Welcome screen channels are `WelcomeChannel`s. Titles, descriptions
  and list sizes outside their limits fail with a user error before
  anything is sent; with the permission preflight on, Manage Guild (and
  Manage Roles for onboarding) is checked first.
- Soundboard helpers. On `GuildIdExt`: `fetch_soundboard_sounds`,
  `fetch_soundboard_sound`, `create_soundboard_sound(name, sound)`
  (`CreateSoundboardSound`, with `volume`, `emoji`, `custom_emoji` and
  `reason`), `edit_soundboard_sound` (`EditSoundboardSound`, which can
  also `clear_emoji`) and `delete_soundboard_sound`
  (`DeleteSoundboardSound`). `ChannelIdExt::send_soundboard_sound`
  (`SendSoundboardSound`, with `from_guild`) plays a sound in a voice
  channel, and `rda::ext::default_soundboard_sounds` lists Discord's
  default sounds. The sound is given as the bytes of an MP3 or Ogg file
  (type read from its first bytes, sent as a data URI); names outside 2
  to 32 characters, volumes outside 0 to 1, files over 512 KiB and other
  file types fail with a user error before anything is sent. With the
  permission preflight on, uploading checks Create Expressions and
  playing checks Speak and Use Soundboard.
- Stage instance helpers on `ChannelIdExt`:
  `create_stage_instance(topic)` (`CreateStageInstance`, with
  `notify_everyone`, `scheduled_event` and `reason`),
  `fetch_stage_instance`, `edit_stage_instance` (`EditStageInstance`)
  and `delete_stage_instance` (`DeleteStageInstance`). Topics outside 1
  to 120 characters fail with a user error before anything is sent;
  with the permission preflight on, the stage moderator permissions
  (Manage Channels, Mute Members, Move Members) are checked first.
- Auto moderation helpers on `GuildIdExt`: `fetch_automod_rules`,
  `fetch_automod_rule`, `create_automod_rule(name, trigger)`
  (`CreateAutoModRule`, with `action`, `enabled`, `exempt_roles`,
  `exempt_channels` and `reason`), `edit_automod_rule`
  (`EditAutoModRule`) and `delete_automod_rule` (`DeleteAutoModRule`).
  `AutoModTrigger` describes the rule (`keywords` with `regex` and
  `allow`, `spam`, `presets`, `mention_spam` with `raid_protection`) and
  `AutoModAction` what it does (`block`, `block_with`, `alert`,
  `timeout`). Names, list sizes and entry lengths, mention limits,
  block messages, timeouts outside 28 days or on rules that cannot time
  out, and settings a kind of rule does not have fail with a user error
  before anything is sent; with the permission preflight on, Manage
  Guild (and Moderate Members for a timeout) is checked first.
- Scheduled event helpers on `GuildIdExt`: `fetch_scheduled_events`
  and `fetch_scheduled_event` (with `with_user_count`),
  `create_scheduled_event(name, start, location)` for a stage or voice
  channel or an `EventLocation::External` place (`CreateScheduledEvent`,
  with `end`, `description`, `image`, `recurrence` and `reason`),
  `edit_scheduled_event` (`EditScheduledEvent`, which can also move the
  event and `start`, `complete` or `cancel` it), `delete_scheduled_event`
  and `scheduled_event_users` (the `ScheduledEventUsers` pager). Names,
  descriptions and locations outside their lengths, external events
  without an end time and unsupported cover images fail with a user
  error before anything is sent; with the permission preflight on, the
  create permissions for the event's location are checked first.
- `Http::scheduled_event_users`, a `ScheduledEventUsers` pager over the
  users subscribed to a guild scheduled event, in ascending user ID
  order, with `with_member`, `after`, `limit`, `page_size` and
  checkpoints like the other pagers.
- The guide's "Commands" chapter documents error handlers per command,
  group and plugin (`on_error`, `App::on_error`) and the order the
  error chain runs in.
- The guide's "Coming from another library" page
  (`docs/guide/coming-from.md`): discord.js, discord.py, Serenity and
  Poise concepts mapped to their RDA counterparts.
- The guide's "Messages" page (`docs/guide/messages.md`): sending,
  editing and deleting messages, embeds, files, reactions, formatting
  helpers, allowed mentions, webhooks, threads and forum posts, and
  permission checks before a request.
- Role helpers on `GuildIdExt`: `create_role(name)` (`CreateRole`, with
  `permissions`, `color`, `hoist`, `mentionable` and `unicode_emoji`),
  `edit_role(role)` (`EditRole`, the same settings plus `name` and
  `clear_unicode_emoji`) and `delete_role(role)` (`DeleteRole`), each
  with an audit log `reason`. Names are checked for 1 to 100
  characters and `@everyone` cannot be deleted, before anything is
  sent; with the permission preflight on, Manage Roles, the role
  hierarchy and the permissions a role would grant are checked first.
- Custom emoji helpers. On `GuildIdExt`: `fetch_emojis`,
  `create_emoji(name, image)` (`CreateEmoji`, with `roles` and
  `reason`), `edit_emoji(emoji)` (`EditEmoji`, with `name`, `roles`,
  `clear_roles` and `reason`) and `delete_emoji(emoji)` (`DeleteEmoji`).
  On `ApplicationIdExt`, for the application's own emojis (usable on
  buttons everywhere): `fetch_emojis`, `create_emoji(name, image)`,
  `rename_emoji(emoji, name)` and `delete_emoji(emoji)`. The image is
  given as the file's bytes; its type (PNG, JPEG, GIF, WebP or AVIF) is
  read from its first bytes and it is sent as a data URI. Names outside
  2 to 32 characters, images over 256 KiB and other file types fail
  with a user error before anything is sent.
- Ban, invite and webhook helpers. `GuildIdExt::bans` reads the
  guild's bans as a `GuildBans` pager; `GuildIdExt::fetch_invites`,
  `delete_invite(code or link)` (`DeleteInvite`, with `reason`) and
  `fetch_webhooks`; `ChannelIdExt::create_invite` (`CreateInvite`,
  with `max_age`, `max_uses`, `temporary`, `unique` and `reason`,
  awaiting to a `GuildInvite`), `create_webhook(name)`
  (`CreateWebhook`, with `avatar` from the image's bytes and `reason`)
  and `fetch_webhooks`. More than 100 invite uses and webhook names
  Discord refuses (empty, over 80 characters, or containing `clyde` or
  `discord`) fail with a user error before anything is sent; the
  permission preflight checks Create Instant Invite and Manage
  Webhooks.
- Job histograms: `rda_job_duration_seconds{kind}` (how long each run
  took), `rda_job_schedule_lag_seconds{queue}` (how late each claimed
  job was picked up, on the store's clock) and `rda_job_attempts{kind}`
  (the attempts a job used, once per job when it completes or dies),
  recorded by `Worker` and `Drain`. Runners without a REST client sink
  now record their job metrics in the sink given to
  `Jobs::attach_metrics`.
- `rda_store::queue::ClaimedJob::last_error`: a claim carries the job's
  newest recorded error (from `QueueStore::fail`), which stays the
  newest across releases and claims until another failure is recorded.
  `Memory`, `LocalStore`, `RedisStore` and `PostgresStore` fill it in;
  `conformance::dead_jobs` checks it.
- `ChannelDelete` of a channel the bot could not see carries the
  channel's obfuscated record as the cache kept it (ID, type, position
  and parent) in the new `old_obfuscated` field (with the `cache`
  feature); `old` stays for visible channels. The cache gives the new
  `OldValue::ObfuscatedChannel` for such a `CHANNEL_DELETE`.
- `ReactionRemove`, `ReactionRemoveAll` and `ReactionRemoveEmoji` carry
  the message as the message cache had it before the removal in `old`
  (with the `cache` feature and `CachePolicy::messages`), with its
  reaction counts then: `ReactionRemove::old_reaction()` gives the
  removed emoji's reactions, `ReactionRemoveAll::removed()` every
  reaction that was cleared, and `ReactionRemoveEmoji::removed()` the
  cleared emoji's. The cache gives `OldValue::Message` for the three
  events, and `CachedMessage::reaction(emoji)` finds a message's
  reactions with one emoji. A startup warning names handlers of these
  events when the message cache is off.
- `GuildEmojisUpdate` and `GuildStickersUpdate` carry the guild's list
  as the cache had it before the change in `old` (sorted by ID), next to
  the new list in `new`, and name what changed with `added()`,
  `removed()` and `changed()` (matched by ID; `changed()` gives
  `(old, new)` pairs). The cache's new `OldValue::Emojis` and
  `OldValue::Stickers` hold the lists; a guild still loading or
  unavailable has none.
- `GuildBanAdd` carries the banned member as the cache last had it in
  `old` (with the `cache` feature and the member kept by
  `CachePolicy::members`), so a handler can see the roles and nickname
  the ban took. The cache's `Cache::old_value` gives `OldValue::Member`
  for `GUILD_BAN_ADD` too.
- The bot client reports `rda_cache_guilds{state}` (the cached guilds per
  state, `partial` included) and `rda_cache_evictions_total{resource}`
  on each scrape. `Cache::evictions(resource)` counts what the cache
  removed by itself: entities its sweepers removed, and messages its
  byte budget or per-channel limit pushed out. `CacheStats::guilds_in(state)`
  counts the guilds in one state.
- The event executor reports `rda_executor_key_queue_depth` (per queued
  event, how many events its key has waiting) and
  `rda_executor_key_stuck_total` (handlers that held their key longer
  than 3 seconds) to `ExecutorConfig::metrics`; the bot client passes its
  registry. An interaction handler's panic breaker sets
  `rda_handler_circuit_open{handler}` to `1` while it is open and back to
  `0` once its cooldown is over.
- A resolved interaction `Member` converts into an `EmbedAuthor`
  (`Embed::new().author(&member)`): its display name, server nickname
  first, with the user's avatar as the icon. `Member::embed_author(guild)`
  uses the member's server avatar when they have one.
- `Http::joined_private_archived_threads(channel)` walks the archived
  private threads of a channel that the bot has joined, newest first, as
  a `JoinedPrivateArchivedThreads` pager (limits, page sizes, priority
  and resumable checkpoints like the other pagers). It needs only
  `READ_MESSAGE_HISTORY`; its `before(thread)` takes a thread ID, as
  Discord pages this list by ID rather than by archive time.
- A guild whose `GUILD_CREATE` is lost three times in a row on a shard
  (larger than the message limit, or not parsed) is reported loudly:
  the processing task logs one `error` with the shard, guild, event and
  size, and counts it in the new
  `rda_gateway_guild_oversized_repeated_total{shard}` metric; later
  losses log a `warn`, earlier ones `debug`. The guild is still fetched
  over REST every time. A `GUILD_CREATE` of the guild that arrives
  whole, or the bot leaving it, resets the count. `Stages::metrics(sink)`
  gives the pipeline a metrics sink; the bot client passes its registry.
- `GuildCacheState::Partial` marks a cached guild restored over REST
  (its `GUILD_CREATE` did not parse or was too large): its structure
  (metadata, roles, emojis, stickers, channels), active threads and the
  bot's own member are current, while other members, voice states,
  presences, stage instances and scheduled events are unknown. Permission
  and preflight checks, the resolver and the cache-backed position edits
  treat a `Partial` guild like a `Ready` one; the new
  `GuildCacheState::has_structure()` is true for both. The guild's next
  `GUILD_CREATE` that parses and fits makes it `Ready`.
- `ChannelIdExt::create_post(name)` creates a post in a forum or media
  channel: a `CreatePost` with `.content()`, `.embed()`, `.file()` or a
  whole `.message(reply)` for the required first message, `.tag()` /
  `.tags()` (at most 5), `.auto_archive()`, `.slowmode()` and
  `.reason()`, awaited for the post's thread. A post without a message,
  with a poll or with too many tags is refused as a user error before
  anything is sent; files go into the first message.
  `EditThread::tags()` replaces (or, with an empty list, removes) the
  tags of an existing post.
- In `rda-http`, `Reply` converts into the first message of a forum or
  media post (`BaseCreateMessageCreateRequest`), keeping only the flags
  Discord takes there; `Reply::is_empty()` tells a message with nothing
  to show; and `Request::post_files()` sends files with a post's first
  message (the `attachments` list goes into its `message` object).
- `EditChannel::clear_parent()` takes a channel out of its category
  (sends `parent_id: null`). The generated
  `UpdateGuildChannelRequestPartial` body now treats its nullable fields
  as edit fields, with a `clear_` method each (`clear_parent_id`,
  `clear_topic`, `clear_rtc_region`, ...) that sends `null`.
- `rda::event::OversizedEvent`: a gateway message larger than the
  shard's message limit, which the shard dropped, now reaches handlers
  and event streams with the dropped event's name (when it was read),
  the guild of a dropped `GUILD_CREATE` and the message's size, so a bot
  can alert on lost events instead of reading only the
  `gateway_oversized_total` metric. `OversizedMessage::new` builds the
  gateway's notice for custom event sources and tests.
- The resolver chain remembers guilds, channels and threads it had to
  fetch over REST in a short-lived `RestMemo` (10 seconds and 1000 of
  each kind by default), so lookups and `permissions_in` checks in a
  guild the cache does not hold (no `GUILDS` intent, HTTP mode, cache
  turned off, a policy that skips guild structure) no longer cost a
  `GET /guilds/{id}` and `GET /channels/{id}` every time. Roles are
  answered from a remembered guild. With the gateway running,
  `GUILD_UPDATE`, `GUILD_ROLE_*`, `GUILD_DELETE`, `CHANNEL_UPDATE`,
  `CHANNEL_DELETE`, `THREAD_UPDATE` and `THREAD_DELETE` make the memo
  forget what they change. Configure it with `resolver_memo` on the
  client builder, the HTTP-mode builder or the router
  (`RestMemo::disabled()` turns it off), or `Resolver::memo` for a
  resolver built by hand.
- `ShardHandle::stop` stops one shard for good while the rest of the
  process goes on: the shard closes its connection with close code 1000,
  which ends its session so it cannot be resumed, parks nothing, and its
  task returns the new `ShardExit::Stopped { epoch }` with the session
  epoch it reached, to start a replacement shard above.
- Typed test assertions in `rda-test`: `rda_test::sent::SentMessage`
  reads a sent message's text, embeds (as `MessageEmbed`), components
  (flattened to `SentComponent`s with custom ID, label, URL, text and
  disabled state), flags and files, with `ephemeral()`, `button(label)`,
  `button_labels()`, `custom_ids()` and `texts()`.
  `MockDiscord::sent_messages()` lists the messages sent to channels
  with their channel, `MockDiscord::routes()` every request as a
  `"METHOD /template"` line, and `MockCall` gains `route()`, `json()`,
  `message()` and `Display`. On the test bot, `Response::sent()` reads
  an answer, `TestOutcome::last_reply()` gives the last answer, and
  `TestOutcome::assert_replied_with(text)` checks one with a panic
  message that lists what was sent instead.
- Lavalink players have a built-in queue: `Player::enqueue` (and
  `enqueue_all` for playlists) plays a track when nothing plays and
  queues it otherwise, returning `Enqueued::Playing` or
  `Enqueued::Queued { position }`; the next track starts by itself when
  one finishes or fails to load. `Player::skip`, `now_playing`, `queue`,
  `set_repeat` and `with_queue` control it, and `Player::stop` now
  empties it too. The queue lives with the
  player, follows it to another node on failover and ends when the bot
  leaves. A player whose queue is empty with repeat off never starts a
  track by itself, so bots with queues of their own are unaffected.
- `Ctx::voice_channel()` returns the voice channel the user who used
  the command is in, looked up through the resolver (the cache when it
  keeps voice states, else the external store, else Discord). A user in
  no voice channel gets the user error "You are not in a voice
  channel." (framework text `rda-not-in-voice`, built in in English and
  German), so a music or voice command can join with
  `lavalink.join(ctx.guild_id()?, ctx.voice_channel().await?)`.
- `std::time::Duration` is a slash command option type: a text option
  read as a duration such as `30s`, `10m`, `2h`, `1d`, `1w` or `1h30m`,
  with the same syntax prefix commands already read. Text that does not
  parse answers the user "`length` is not a duration such as `10m`,
  `2h` or `1h30m`." (framework text `rda-invalid-duration`, built in in
  English and German) without running the handler. The moderation
  cookbook recipe and the `rda new` moderation template take the
  timeout as a `Duration`, and the reminders recipe the delay.
- `ReplyHandle::wait_for_reaction(filter)` waits for the next reaction
  on a reply that `filter` accepts, like `wait_for_click` for buttons:
  `.timeout(..)`, then `.await` for the reaction or `None`. The bot's
  own reactions are skipped, so it can add the choices first. Needs the
  Guild Message Reactions intent (Direct Message Reactions in DMs).
- `MessageExt` works on every message type, not only a fetched
  `Message`: the `MessageCreate` event and its gateway payload, the
  cache's `CachedMessage`, and `MessageRef`, built from a channel and a
  message ID (`MessageRef::new(channel, id).react(&ctx, "✅")`).
  Implement the new `AsMessage` trait for a message type of your own to
  get them too. The event's own `reply`, `react` and `delete` keep
  working as before and win over the trait's methods of the same name.
- Channel and thread helpers on `ChannelIdExt`: `messages` (the lazy
  message pager), `message` (fetch one), `purge(n)` (delete the last `n`
  messages in bulk, stopping at the first one older than two weeks,
  returning how many were deleted), `typing`, `create_thread(name)`
  (a public thread without a starter message, or `.private()`, with
  `.invitable()`, `.auto_archive()`, `.slowmode()`), `archive`, `lock`,
  `unarchive` and `edit_thread` (an `EditThread` with `.archived()`,
  `.locked()`, `.name()`, ...), `add_thread_member`,
  `remove_thread_member`, `edit` (name, topic, NSFW, slowmode, category,
  position) and `delete`. `GuildIdExt::create_channel(name)` creates a
  text channel or, with `.voice()`, `.category()`, `.forum()`, ...,
  another kind, with its category, topic and permission overwrites
  (`.overwrite(target, |p| p.deny(..))`). The builders take an audit log
  reason, refuse names outside 1 to 100 characters and slowmodes over 6
  hours as user errors, and run the permission preflight where the
  needed permission is certain.
- `rda_model::message::ReactionEmoji` names an emoji to react with: a
  Unicode emoji or a custom emoji by ID, converted from `&str`/`String`
  (`"👍"`, `"name:id"`, `"<:name:id>"`, `"<a:name:id>"`), a guild
  `Emoji`, an `EmojiId` alone or with its name, or a received
  `MessageReactionEmoji`. Its `Display` form is the one Discord's
  reaction endpoints take. `MessageReactionEmoji::is("👍")` (also
  `reaction.emoji == "👍"`) matches a received reaction against a
  Unicode emoji, a custom emoji by ID or a custom emoji's name;
  `MessageReactionEmoji` displays in the same `name:id` form.
- `ChannelMessages::before` and `after` bound the message pager to
  messages older or newer than a message, in either walk order;
  `oldest_first` now keeps the limit and these bounds set before it.
- `Resolver::permissions_in(guild, user, channel)` computes any member's
  permissions in a channel or thread: base role permissions, the
  channel's overwrites (`@everyone`, roles, member), owner and
  administrator, timeouts (by the client's clock) and the implicit
  rules. Each piece (member, roles, channel, a thread's parent) comes
  from the cache when it has it, else from the external store or
  Discord; a private thread's membership is asked of Discord when it
  matters. `Ctx::permissions_in(user, channel)` (also on `ComponentCtx`
  and `ModalCtx`) does the same in the interaction's guild.
- `MemberData` (in `rda_model::guild`; the prelude brings its
  methods) reads any full member the same way: `id()`, `roles()`,
  `nick()`, `joined_at()`,
  `communication_disabled_until()`, `display_name()`, `has_role()` and
  `is_timed_out(now)`. It is implemented for `GuildMember`, the gateway's
  `GuildMemberAdd` and `GuildMemberUpdate` payloads, the cache's
  `CachedMember`, the interaction's `Member` and the resolver's
  `AnyMember`, so a helper taking `&impl MemberData` works with each.
- `EventCtx::guild_config::<T>(guild_id)` reads a guild's `GuildConfig<T>`
  settings from the client's store in event handlers, which have no
  guild of their own: `ctx.guild_config::<Welcome>(member.guild_id)`
  instead of taking `State<Store>` and calling `GuildConfig::load`.
- `wait_for` and `collect` (on `EventCtx` and the other contexts) for an
  event the client's intents never deliver fail at the `.await` with an
  error naming the missing intent, instead of waiting until the timeout:
  for example a wait for `GuildMemberAdd` without `GUILD_MEMBERS`. An
  event listed under several intents (`MessageCreate`) needs only one.
- Building a client warns once (`tracing::warn!`) for each handler whose
  event's `old` value the cache policy never keeps, so it would always
  be `None`: `MessageUpdate`, `MessageDelete` and `MessageDeleteBulk`
  without `CachePolicy::messages`, `GuildMemberUpdate` and
  `GuildMemberRemove` with a member policy that keeps only the bot, and
  `VoiceStateUpdate` without `CachePolicy::voice_states`. The warning
  names the event and the setting to change. A client built with
  `without_cache()` does not warn. `MemberPolicy::keeps_other_members()`
  tells whether a policy can keep anyone but the bot.
- `GuildMemberUpdate`, `GuildRoleUpdate` and `VoiceStateUpdate` carry the
  value the cache had before the change in `old` (with the `cache`
  feature), next to `new`, like `MessageUpdate`: the cached member (kept
  by `CachePolicy::members`, by default only the bot's own), the role
  (always kept), and the voice state (kept with
  `CachePolicy::voice_states`; the bot's own always). `GuildMemberUpdate`
  compares them with `added_roles()`, `removed_roles()`,
  `nick_changed()`, `timeout_started(now)` and `timeout_ended(now)`;
  `VoiceStateUpdate` with `joined()`, `left()`, `moved()` and
  `old_channel_id()`. The cache's `OldValue::Member` and `OldValue::Role`
  now also come for updates, and `OldValue::VoiceState` is new.
- `Confirm::in_place()` asks a `ctx.confirm(..)` question on the
  message whose button was clicked, as an update answering the click,
  instead of sending a new message. The question replaces the whole
  message; its buttons are disabled after the answer or the timeout as
  before. Asking in place from an interaction without a message to
  update is an error; the default is still a new message.
- Embed images and thumbnails can carry alt text: `Embed::image` and
  `Embed::thumbnail` take a plain URL as before or an `EmbedImage`
  (`EmbedImage::new(url).alt(text)`), sent as the image's
  `description`. `Embed::validate` and the send paths refuse alt text
  over `MAX_IMAGE_ALT_CHARS` (4096) characters; it does not count
  towards the embed total.
- `mention()` on full objects, not only on IDs: `User`, `GuildMember`,
  `GuildRole`, `GuildChannel`, `Thread`, `ResolvedChannel` (and so the
  `TextChannel`, `VoiceChannel`, `Thread` and `ForumChannel` options),
  `rda::interaction::resolved::Member` and `Mentionable`, and the
  cache's `CachedMember` and `CachedChannel` return the same `Mention`
  as the ID would. `Channel::id()` gives the ID of any channel kind,
  and `Channel::mention()` its mention (`None` only for an unknown kind
  without a readable ID).
- `GuildIdExt::add_role`, `remove_role`, `set_nickname` and
  `set_my_nickname` change a member's roles and nickname with an
  optional audit log reason, like `kick` and `timeout`. With the
  permission preflight on, missing Manage Roles, Manage Nicknames or
  Change Nickname permissions and roles at or above the bot's are
  refused before sending; nicknames longer than 32 characters are a user
  error. `set_nickname` on the bot itself uses Discord's endpoint for
  the bot's own member when the preflight cache knows the bot's ID. The
  role menu cookbook recipe uses them.
- Member helpers on `rda::interaction::resolved::Member` (`ctx.member()`
  and `Member` options): `roles`, `has_role`, `has_permission`
  (Administrator counts as all; `false` when Discord sent no
  permissions), `is_timed_out(now)`, `avatar_url(guild)` and
  `display_avatar_url(guild)`. `Ctx::user_permissions` is the user's
  counterpart of `app_permissions`. `User::is_bot` and
  `User::display_name` (display name, else username) in `rda-model`.
- Role hierarchy helpers on the cache's `GuildStructure`:
  `highest_role` (Discord's order: position, then the lower ID among
  equal positions, with `@everyone` counted), `outranks`,
  `member_outranks` (the owner outranks everyone), `role_named` and
  `everyone_role`; `GuildId::everyone_role` and `GuildRole::is_everyone`
  in `rda-model`. The moderation cookbook recipe and
  `rda new --template moderation` use them instead of comparing
  positions by hand, which treated roles of equal position as equal.
- `rda::http::error::codes` names Discord's commonly needed JSON error
  codes (`UNKNOWN_MESSAGE`, `UNKNOWN_MEMBER`, `CANNOT_SEND_TO_USER`,
  `MISSING_PERMISSIONS`, ...), and `Error::discord_code` and
  `Error::is_not_found` read them from a handler's error, so a closed DM
  or an already deleted message can be told apart from a real failure.
- `Ctx::t_guild` translates a message into the guild's preferred language
  (`guild_locale`), for text the whole server sees, where `Ctx::t` uses
  the language of the user who ran the command. In rda-test,
  `Invocation::guild_locale` sets that language.
- `TaskCtx` and `JobCtx` implement `AsHttp`, so tasks and jobs send with
  the message helpers like handlers do (`channel.send(&ctx, ..)`), with
  the permission preflight when it is on.
- The prelude also exports `BotPresence`, `BotActivity`, `Store`,
  `WebhookHttp`, `GuildMember`, `GuildRole`, `ResolvedChannel`,
  `Mentionable`, `AllowedMentions`, `Mention`, `ChannelType`, `EmojiId`
  and `Locale`.
- A `CdnUrl` converts into `Str`, so `.thumbnail(user.display_avatar_url())`
  and other URL setters take it without `.to_string()`, and `&User`
  converts into an `EmbedAuthor` with the user's display name and avatar
  (`Embed::new().author(&user)`).
- `WebhookHttp::new(url)` creates a webhook client with the default
  settings on the current tokio runtime, as `Http::new` does for a bot
  token, and `WebhookHttpBuilder::build_default` does the same after
  changing a setting.
- `Store::in_memory()` builds a memory store on the system clock, without
  a clock argument, and `Store::local(path)` (new feature `local-store`)
  opens a store file on disk in one call; neither needs `rda-rt` or
  `rda-store` as direct dependencies. `Store::memory(clock)` stays for
  tests on a test clock.
- `now()` on `Ctx`, `EventCtx`, `TaskCtx` and `JobCtx`: the current time
  as a `Timestamp`, from the client's clock (so tests on a test clock see
  their own time), for embed timestamps and `<t:..>` mentions.
- `set_presence` on `Ctx` (and so `ComponentCtx` and `ModalCtx`),
  `EventCtx`, `TaskCtx` and `JobCtx` changes the bot's presence on every
  shard of the process, as `Client::set_presence` does, so a command, an
  event handler or a recurring task can update the status. Tasks now
  start once the shards are set up, so a task's first run can already set
  it. `BotPresence::idle()`, `dnd()` and `invisible()` join `online()`,
  and `playing`, `watching`, `listening`, `competing`, `streaming` and
  `custom_status` add an activity in one call
  (`BotPresence::online().watching("the logs")`).
- `Deliveries::reserve` (unstable event source API) waits for room for
  one delivery in a way that can be abandoned without dropping (and so
  acknowledging) a delivery, for sources that must stop handing out
  events at once.
- `rda new --template moderation` creates a bot with `/ban`, `/kick`
  and `/timeout` in their own module: each asks the moderator to confirm
  with buttons, is shown by default only to members with the matching
  permission and checks it on every use, refuses members the moderator
  does not outrank (the bot's own rank is checked by the permission
  preflight, which the template turns on), and writes who did it and why
  into the audit log. The commands come with tests.
- The guide's "Cookbook" page (`docs/guide/cookbook.md`): complete bots
  for a welcome message, a role menu that survives restarts, private
  ticket threads with a guarded close button, `/ban`, `/kick` and
  `/timeout` with confirmation and a role hierarchy check, durable
  reminders on a store on disk, a paginated leaderboard, autocomplete from
  a list, cooldowns, and translated commands with German samples. Each
  recipe is also a `cookbook_*` example, and a test keeps the page's code
  identical to the compiled files.
- `ctx.confirm(question)` asks the invoking user a yes/no question with
  two buttons and waits for the answer: awaited, `true` for yes and
  `false` for no or no answer in time (one minute by default);
  `answer()` gives an `Answer` (`Yes`, `No`, `TimedOut`). Options set
  the button labels, a red yes button, the timeout, an embed and the
  visibility (ephemeral by default). Others' clicks get the "not yours"
  note; the buttons are disabled once answered or timed out.
- `ctx.paginate(pages)` shows pages (embeds, strings or replies) one at
  a time with first, previous, next and last buttons and a "Page 1 of
  3" indicator. `Paginator` (in the prelude) sets the idle timeout,
  `only_invoker`, `start_at` and `ephemeral`; `Paginator::lazy` makes
  each page when it is shown. A single page is sent without buttons;
  the buttons are removed when the pagination ends. New framework texts
  `rda-confirm-yes`, `rda-confirm-no`, `rda-confirm-timeout` and
  `rda-page-first`, `-previous`, `-indicator`, `-next`, `-last` ship in
  English and German. A new `prompts` example uses both.
- `Reply::replace_message` makes an edit or component update replace the
  whole message: text, embeds and components the reply does not set are
  removed instead of kept, for messages that show different content over
  time.
- `Client::from_env()` starts a client builder from the environment:
  the token as `Token::from_env` reads it (`RDA_TOKEN`, `RDA_TOKEN_FILE`
  or `DISCORD_TOKEN`) and the dev guild from `RDA_DEV_GUILD`. Unlike the
  fallback a debug build applies when no dev guild is set, a
  `RDA_DEV_GUILD` that is not a guild ID is an error naming the variable
  instead of being ignored. A missing token and an invalid configuration
  value now report `Culprit::Config`, so `#[rda::main]` exits with code
  78 for them.
- The `embed` and `embeds` methods of `rda`'s reply builders (for
  interactions and for `MessageCreate::reply`) take an `Embed` as well
  as a `RichEmbed`. The `/help` built-in builds its answer with `Embed`.
  A new `embeds` example shows fields, footers, authors, colors from hex
  text and several embeds in one message.
- `rda_http::builders::Embed` (also `rda::builders::Embed` and in the
  prelude) builds an embed part by part: `title`, `description`, `url`,
  `color`, `timestamp`, `field` and `inline_field`, `footer` and
  `author` (plain text, or `EmbedFooter` / `EmbedAuthor` with an icon
  and link), `image` and `thumbnail`. It converts into `RichEmbed` and
  into a `Reply`, so `ctx.reply(embed)` and `channel.send(..)` take it
  directly; a `RichEmbed` converts into a `Reply` too.
- `Reply::validate` checks Discord's embed limits (title, description,
  25 fields, field name and value, footer, author, 6000 characters
  across all embeds), naming the embed and part, such as
  `embeds[1].fields[0].value`; `Embed::validate` checks one embed. The
  limits are constants in `rda_http::builders::embed`.
- `Reply::embeds` adds several embeds; `Reply::embed` takes an `Embed`
  or a `RichEmbed`.
- `Color::from_hex` reads a color written as `#RRGGBB` or `RRGGBB`.
- `Ctx::user` and `Ctx::member` give the user who used a command and
  their server membership (with their channel permissions for an
  interaction), read from the use itself without a request; prefix
  commands take them from the invoking message. `IncomingInteraction`
  has the same `user` and `member` accessors. `Ctx::id` is the
  snowflake of the use (the interaction's or the invoking message's ID)
  and `Ctx::interaction_id` the typed interaction ID, replacing
  `ctx.interaction().ok_or_else(..)?.core.id`.
- `Ctx::guild` and `Ctx::channel` look up the guild and channel a
  command was used in through the resolver: the cache first, then the
  external store, then REST. `Ctx::channel` returns a `Channel` and
  covers server channels, threads and DMs; `Ctx::guild` answers
  "This only works in a server." outside a server.
- The extractors `Author`, `CurrentGuild` and `CurrentChannel` (in the
  prelude) give the invoking user, the guild and the channel as command,
  component and modal parameters, prefix commands included.
  `CurrentGuild` stops the command with "This only works in a server."
  in a DM.
- `SessionPark::park` is public, so a shard loop of one's own (or a
  test of the code that saves sessions) can park a `ParkedSession`.
- `EntitlementEvent::is_active` tells whether an entitlement change of
  an `EntitlementEvents` stream leaves the SKU granted: `Some(false)` for
  a deleted change, the dates' answer when they are known, and `None`
  when a webhook event's entitlement (which carries no `starts_at` or
  `ends_at`) cannot be dated. A webhook event's missing dates are now
  filled in from the client's cache before delivery when it knows the
  entitlement, so `EntitlementEvent::entitlement` carries them.
- `HttpError::body` gives the raw response body of a `Status` or `Json`
  error; it may hold secrets.
- `TokenGrant::or_refresh_token` keeps the refresh token a refresh was
  sent with when the response has none.
- `DispatchParseError::seq` and `EventParseError::seq` give the sequence
  number of a gateway event that did not parse, read from the raw frame,
  and the client's log line for such an event includes it, so the exact
  event of the session can be found.
- A known gateway event that does not parse now marks its guild for a
  REST refresh instead of leaving the cache silently behind. The guild is
  read from the raw payload's top-level `guild_id` (`id` for the guild
  events) without parsing the rest, and marked `Suspect`, so the bot
  client fetches it again like any suspect guild. A `GUILD_CREATE` that
  does not parse uses the new `Cache::mark_for_refetch`, which also adds
  a guild the cache did not know yet, so a guild the bot just joined is
  still fetched. `DispatchParseError::guild_id` and
  `EventParseError::guild_id` report the guild; the gateway proxy marks
  its cache the same way.
- A gateway message dropped for being larger than the shard's limit is
  now reported to the pipeline as `ShardEvent::Oversized` and dispatched
  as `Lifecycle::Oversized` with an `OversizedMessage` (event, guild,
  size). For an uncompressed `GUILD_CREATE` the guild ID is read from the
  dropped message and the guild is marked for a REST refetch
  (`Cache::mark_for_refetch`), in the client and in the gateway proxy. A
  compressed message is discarded while it is decompressed, but its bytes
  pass a constant-memory scanner on the way that reads `t` and the guild
  (`d.id` or `d.guild_id`) wherever they are in the message, so an
  oversized compressed `GUILD_CREATE` is refetched the same way and the
  `rda_gateway_oversized_total` metric names its event. Only an
  uncompressed message too large for the WebSocket layer stays unread.
- The bot client repairs suspect cached guilds by itself. A guild the
  cache marked `Suspect` (applying an event to it panicked) is fetched
  again over REST with `helpers::refresh_guild` until it is `Ready`, is
  removed, or a new session's `GUILD_CREATE` replaces it: at most once a
  second per guild, two guilds at a time, with exponential backoff up to
  a minute after failed requests. Guilds that are loading or stale after
  a `READY` are not fetched. `ClientBuilder::cache_refresh(false)` turns
  it off. Each refresh counts in `rda_cache_refresh_total{outcome}`
  (`fetched` or `failed`; the metric gained the `outcome` label).
  `Cache::suspect_marks` and `Cache::guilds_in_state` let other repair
  loops find suspect guilds without scanning the cache on every tick.
- `rda::builtins::help` shows commands and subcommands that only the
  owners may use (`owners_only` on them or on a group above them) to the
  owners only: listed for them, left out for everyone else, also when
  asked for by name. `Command::is_owners_only_at(path)` reports it per
  subcommand path; its default reads `permissions().owners_only`, and
  `#[group]` and `GroupBuilder` groups answer for their subcommands.
- `Resolver::thread`, `Resolver::emoji`, `Resolver::sticker` and
  `Resolver::voice_state` follow the resolver chain like the guild,
  channel, role and member lookups: the local cache, then the external
  store (`ExternalStore::thread`/`emoji`/`sticker`/`voice_state`), then
  Discord. A thread fetched from Discord is offered to the cache, which
  takes it if it can see the parent channel; emojis, stickers and voice
  states fetched from Discord are not added to it. `voice_state` returns
  `None` when the user is not in a voice channel ("unknown voice state").
- `rda_redis::RedisCacheProjection` keeps threads: the active threads
  of `GUILD_CREATE`, `THREAD_CREATE`/`UPDATE`/`DELETE` (archived threads
  stay until deleted), `THREAD_LIST_SYNC` (replaces the active threads of
  the parent channels it names, or of the whole guild) and the member
  count of `THREAD_MEMBERS_UPDATE`; deleting a channel deletes its
  threads. Read them with `RedisCacheProjection::thread` or the new
  `ExternalStore::thread`, whose default implementation returns a miss,
  so existing stores keep compiling.
- `rda_redis::RedisCacheProjection` keeps a guild's custom emojis and
  stickers in hashes of their own, replaced by `GUILD_EMOJIS_UPDATE`,
  `GUILD_STICKERS_UPDATE` and `GUILD_UPDATE` (before, they changed only
  with `GUILD_UPDATE`). `RedisCacheProjection::guild` still returns them
  in the guild; single ones are read with `emoji`/`sticker`, also through
  the new `ExternalStore::emoji` and `ExternalStore::sticker` (default:
  a miss).
- `RedisCacheProjection::voice_states(true)` keeps the voice states of
  users in voice channels (from `GUILD_CREATE` and `VOICE_STATE_UPDATE`,
  without the member), read with `voice_state` or the new
  `ExternalStore::voice_state` (default: a miss). Off by default, as
  every join, move and mute is a write. The gateway proxy turns it on
  with `--project-voice-states on` (Helm:
  `gatewayProxy.projection.voiceStates`).
- Hidden commands: `#[command(hidden)]`, `#[group(hidden)]` and
  `CommandBuilder::hidden` / `GroupBuilder::hidden` (with `hidden_if`)
  leave a command, group or single subcommand out of
  `rda::builtins::help`. Hidden commands are still registered and run;
  asked for by name, help shows them to the bot's owners only. Custom
  `Command` implementations report it through `Command::is_hidden` and
  `Command::is_hidden_at`. The owner-only built-ins `register` and
  `servers` are hidden by default; `BuiltinCommand::hidden_if(false)`
  lists them.
- `register clear-global confirm` (`/register target:clear-global
  confirm:True`) removes every global command of the bot. Without
  `confirm` it only explains what it would do. New texts:
  `rda-register-confirm`, `rda-register-cleared-global`.
- Every handler context has `resolve()`, which returns a
  `rda::resolve::Resolver` built from the bot's REST client, its cache
  and its external store: `ctx.resolve().role(guild, role).await?`
  answers from the cache when it can and otherwise from Discord, and
  adds fetched channels and roles to the cache. Commands and event
  handlers can also take a `Resolver` parameter, and helpers generic
  over contexts can call `Context::resolve`.
  `ClientBuilder::external_store`, `HttpBotBuilder::external_store` and
  `Router::external_store` put an `ExternalStore`, such as
  `rda::redis::RedisCacheProjection`, between the cache and REST. HTTP-mode
  bots get the resolver with the `cache` feature; it asks the store and
  then Discord.
- Cloudflare Workers: REST rate limits shared by all isolates.
  `rda::workers::SharedRateLimits` is a Durable Object that keeps the
  per-route buckets and the global limit; when the Worker binds it as
  `RDA_RATE_LIMITS`, the adapter's REST clients ask it before every
  ordinary bot request and report the response. Interaction, webhook
  token and OAuth2 requests go directly. `shared_rate_limits(env,
  binding)` gives the same transport for clients built by hand.
- Cloudflare Workers: durable jobs. `#[job]` functions and `rda::jobs`
  build with `worker-09`; `rda::workers::JobQueue` is a Durable Object
  that keeps the jobs in its SQLite storage and runs the due ones from
  its alarm (`Jobs::drain`, with retries, backoff and the dead set), and
  `rda::workers::job_store(env, binding)` gives the Worker a `Store` whose
  enqueues and management calls go to the object. The Workers example
  has a `/remindme` command and the `wrangler.toml` binding and
  migration.
- `Jobs::drain()` returns a `Drain` that runs the jobs due now, one at a
  time with the same retries, backoff, misfire handling and dead set as a
  `Worker`, and reports in a `DrainReport` how many it handled, whether
  more are due and when the next job is due. It is how jobs run where no
  task stays up (serverless functions, Durable Object alarms); `max_jobs`
  and `time_budget` bound one run.
- `rda_store::tables::TableStore`: `Kv`, `LeaseStore` and `QueueStore`
  with the exact semantics of `Memory` on any synchronous, transactional
  ordered key-value storage. A backend implements `Tables` (run a closure
  in one `Transaction` over the store's `Table`s); the store records and
  checks the format version on `open` and passes the conformance suite by
  construction.
- Every argument-less flag setter of the message, component, modal and
  command builders has a `_if(bool)` variant that sets the flag from a
  value known only at runtime, so no `if` around the builder is needed:
  `ctx.reply(text).ephemeral_if(hidden)`. `x_if(true)` is the same as
  `x()`; `x_if(false)` leaves the flag off and turns it off when an
  earlier call set it. Added: `Reply::{ephemeral_if, tts_if}`,
  `ReplyBuilder::{ephemeral_if, tts_if}`,
  `MessageReply::{ping_reply_if, tts_if}`,
  `AllowedMentions::{everyone_if, replied_user_if}`,
  `Button::disabled_if`, `Select::disabled_if`,
  `SelectOption::selected_if`, `ChoiceOption::selected_if`,
  `Checkbox::checked_if`, `spoiler_if` on `Container`, `Thumbnail`,
  `MediaItem`, `FileDisplay` and `Upload`,
  `Separator::{invisible_if, large_if}`, `Poll::multiselect_if`,
  `optional_if` on `TextInput`, `FileUpload`, `RadioGroup` and
  `CheckboxGroup` (optional when `true`, required when `false`),
  `CommandOption::{required_if, optional_if, autocomplete_if}`,
  `CommandSpec::nsfw_if`, `CdnUrl::force_static_if`,
  `CommandBuilder::{ephemeral_if, owners_only_if}`,
  `GroupBuilder::{ephemeral_if, owners_only_if}`,
  `RequiredPermissions::owners_only_if` and
  `PrefixSpec::{guild_only_if, dm_only_if, nsfw_if}`.
- The same `_if(bool)` variants for the switches of the client and its
  parts, so a deployment setting can turn them on without an `if`:
  `ClientBuilder::{preflight_if, include_own_messages_if,
  allow_command_mass_delete_if, strict_accessibility_if,
  metrics_public_if, allow_mass_identify_if}`,
  `HttpBuilder::strict_accessibility_if`,
  `CommandSync::{allow_mass_delete_if, force_if, dry_run_if}`,
  `DryRun::block_interaction_responses_if`,
  `AuthorizationUrl::disable_guild_select_if`,
  `Redirect::allow_missing_issuer_if`, `Prune::confirm_if`,
  `BulkBan::confirm_if`, `FlowBuilder::shared_if`,
  `Concurrency::queue_if`, `Backoff::without_jitter_if`,
  `Jobs::shard_affine_if`, `TaskOptions::singleton_if`,
  `RecordOptions::keep_content_if`,
  `SessionStartGate::allow_mass_identify_if` (`rda-gateway`),
  `NodeConfig::secure_if` (`rda-lavalink`), `VoiceBuilder::receive_if`
  (`rda-voice`) and `Retry::refund_if` (`rda-store`).
- Endpoints and request fields Discord announced to remove are marked
  `#[deprecated]` (the note gives the removal date, the replacement and
  Discord's announcement) and report their use at runtime: the first use
  of each on a client logs a warning with the announcement date, the
  removal date, the replacement and the link, and every use is counted in
  `rda_deprecated_usage_total{item}`. Code that silences the compile-time
  warning, or a dependency's code, is caught as well.
- The guide's "Migrating to 1.0" page (`docs/guide/migrating-to-1.0.md`):
  every breaking change of this release with the code before and after,
  grouped by area, behaviour changes and the upgrade order for stored
  data and split deployments.
- The guide's "Stability and support" page (`docs/guide/stability.md`):
  what the 1.0 semver promise covers and what it leaves out (`unstable-*`
  features, `rda-nats`, `rda-kafka`, `rda-test`, hidden items), how
  Discord's additions and removals are released, the MSRV policy and which
  releases receive fixes.
- `Http::new(token)`: a REST client with the default settings on the
  current tokio runtime (on wasm32 with the `fetch` feature, the
  JavaScript event loop), for using the REST API without a bot. It panics
  outside a tokio runtime; `HttpBuilder::build_default` is the same after
  changing settings and returns the error instead. `rda::http` re-exports
  the `rda-http` crate.
- `Http::raw(method, path)`: a request for an endpoint RDA has no method
  for yet, with the query, body, headers and audit log reason of any
  request. Known paths use the operation's route and rate-limit bucket;
  other paths fall back to a route keyed by their channel, guild or
  webhook. Malformed paths (dot segments, encoded slashes, a query string
  in the path) fail with the new `HttpError::InvalidRequest` without being
  sent.
- `Request::header` sends an extra header with any request; the headers
  the client manages (credentials, user agent, content type) are refused.
- `RawResponse::json` parses a response body into any deserializable
  type, such as `serde_json::Value`.
- `rda::builtins::help()` and `rda::builtins::ping()`: ready-made
  commands, registered like any other (`.commands((help(), ping()))`).
  `/help` lists the registered slash commands and subcommands with their
  descriptions, in pages of 20, or shows one command's options; `/ping`
  shows the gateway heartbeat latency and the REST round trip. Their
  texts ship in English and German and can be replaced through Fluent
  files with `rda-help-*` and `rda-ping-*` keys.
- `rda::builtins::register()` and `rda::builtins::servers()`: ready-made
  commands for the bot's owners (`owners_only`), as slash commands shown
  to server administrators and, with prefixes set up, as prefix commands
  (`BuiltinCommand`). `register` syncs the registered commands globally,
  to the current server (`register guild`) or removes the server's
  commands (`register clear-guild`), and answers with the created,
  updated and deleted counts. `servers` answers with the number of
  servers and the ten largest by member count, within Discord's message
  length. Their texts ship in English and German (`rda-register-*`,
  `rda-servers-*` keys).
- `ShardHandle::latency` in `rda-gateway`: the shard's last measured
  heartbeat latency.
- `ReplyHandle::wait_for_click` and `ReplyHandle::clicks`: wait for the
  next click on a sent answer, or collect its clicks, with the filters and
  limits of `Ctx::wait_for_component` and `Ctx::collect_components`
  (`only_invoker`, `user`, `filter`, `timeout`, `max`, `idle`, `stream`).
  A followup sent through such a handle keeps the handler's context, so
  its own handle can wait as well.
- `MessageReply` (from `MessageCreate::reply`) takes the same chained
  options as a command's reply builder: `content`, `embed`, `embeds`,
  `component`, `components`, `file`, `poll`, `ping`, `mentions`, `tts`
  and `with`, so `msg.reply("x").file(upload).await?` works without
  building a `Reply` first.
- `Select::string`, `Select::users`, `Select::roles`,
  `Select::mentionables` and `Select::channels` name the menu's kind;
  `Select::option` and `Select::options` add a string menu's choices.
- `Error::retry_class` and `Error::culprit` on `rda::Error`, and
  `HttpError::retry_class` and `HttpError::culprit`: whether a failure may
  be retried (and when) and who is responsible for it, from the REST or
  store error underneath or else the error's kind. `rda::error` re-exports
  `RetryClass` and `Culprit`.
- The prelude gains `ErrorCtx`, `TaskCtx`, `JobCtx`, `Job`, `Flow`
  (feature `flows`), `GuildConfig`, `View`, `Ui`, `Embed`, `Upload`,
  `TextInput`, `Attachment`, `Channel`, `Guild`, `Emoji`, `Color` and
  `Timestamp`.
- `#[rda::main]` runs `async fn main` on a multi-threaded runtime, so a
  bot needs no `tokio` dependency of its own. `main` returns
  `rda::Result` (or nothing); an error is printed and logged and sets the
  exit code: 78 when the configuration is at fault, 75 when a retry later
  may work, 70 otherwise.
- A shard that stops for good (an invalid token, a disallowed intent, a
  used-up session start limit) now ends `Client::run` with an error whose
  `culprit` is `Config` (`Infra` for the session start limit, retryable
  after its reset) instead of a plain internal error.
- Context traits in `rda::context`, in the prelude, for helpers written
  once for several kinds of handlers: `Context` (every context: `Ctx`,
  `ComponentCtx`, `ModalCtx`, `AutocompleteCtx`, `ErrorCtx`, `EventCtx`,
  `TaskCtx`, `JobCtx`, `Flow`) with `http()` and `state::<T>()`;
  `InteractionContext` (`Ctx`, `ComponentCtx`, `ModalCtx`) with
  `user_id`, `guild_id`, `channel_id`, `locale`, `reply`, `followup` and
  `defer`; and `CanOpenModal` (`Ctx`, `ComponentCtx`) with `modal` and
  `show_modal`. The traits are sealed. `Context::http` returns a
  `Result`, since a hand-started task runner or job worker may have no
  REST client; the inherent `http()` of the other contexts still returns
  the client directly.
- `ComponentCtx`, `ModalCtx`, `AutocompleteCtx` and `ErrorCtx` gain
  inherent `http()`, and `ComponentCtx`, `ModalCtx` and `ErrorCtx`
  inherent `state::<T>()`.
- Every context (and the `Context` trait) gains `spawn(task)`, which
  starts a background task tracked by the client (or the HTTP-mode
  endpoint) so shutdown waits for it, and `cancelled()`, a future that
  completes when the bot begins to shut down. With `i18n`, every context
  has `t(message)`: the user's language where there is a user, the
  default locale for events, tasks and jobs. `spawn` returns the task's
  handle; on `TaskCtx`, `JobCtx` and the trait it returns a `Result`,
  since a task runner or job worker started by hand has no tracker.
- `GuildState<T>` (`rda::interaction::ctx`, in the prelude): a handler
  parameter giving the in-memory value of type `T` for the guild the
  command is used in, made with `T::default()` on first use and shared by
  every later use there. Outside a guild it is the user error "This only
  works in a server."; `Option<GuildState<T>>` is `None` there instead.
  A gateway bot drops every value of a guild when it leaves the guild
  (`GUILD_DELETE` without `unavailable`); a guild that is only
  unavailable during an outage keeps them. In HTTP mode the values stay
  for the life of the process.
- `ClientBuilder::jobs` and the new `App::jobs` take `#[job]` functions
  directly, alone or in a tuple (`.jobs((remind, cleanup))`), as well as
  a `Jobs` registry (`IntoJobs`). Job functions are saved in the bot's
  store (`ClientBuilder::store`, given before or after); `build()`
  reports a missing store. Later calls and plugins add to the jobs given
  before instead of replacing them. `Jobs::merge` joins two registries.
- `ClientBuilder::tasks` and the new `App::tasks` take `#[task]`
  functions directly, alone or in a tuple (`.tasks((cleanup, report))`),
  as well as a `Tasks` registry (`IntoTasks`); later calls and plugins
  add to the tasks given before instead of replacing them.
  `Tasks::merge` joins two registries.
- `CommandOption::string`, `integer`, `number`, `boolean`, `user`,
  `channel`, `role`, `mentionable` and `attachment`: hand-written
  command options named by their kind.
- `rda_model::message::MessageFlags` (also in `rda::prelude`): the
  message flags as a bit set, with every documented flag
  (`SUPPRESS_EMBEDS`, `SUPPRESS_NOTIFICATIONS`, `EPHEMERAL`,
  `IS_COMPONENTS_V2`, `HAS_THREAD`, ...). Unknown bits are kept.
- The alert of a used-up reconnect budget: the counter
  `rda_gateway_reconnect_budget_exhausted_total{shard}`, the shard event
  `ShardEvent::ReconnectBudgetExhausted { retry_after }` and its
  `Lifecycle::ReconnectBudgetExhausted` for the dispatcher, the shard
  readiness `ShardReadiness::BackingOff` (`backing_off` in
  `rda_gateway_shard_status`) and the degraded mode
  `DegradedReasons::RECONNECT_BUDGET_EXHAUSTED`, reported until the
  pause ends. The Prometheus rules gain `RdaReconnectBudgetExhausted`.
- `Request::new`, `Request::query`, `Request::json` and `Request::body`
  are documented public API, for calling an endpoint RDA has no method
  for yet with the same rate limiting, retries and middleware; so is the
  `rda_http::paginate::Walk` trait of the paged lists.
- `rda_model::color::Color`: an RGB color (`Color::BLURPLE`,
  `Color::from_rgb(88, 101, 242)`, `Color::new(0x5865F2)`) for embeds,
  containers and roles, shown as `#RRGGBB`.
- `rda_http::builders::AllowedMentions` (also `rda::builders`): who a
  message may ping, built from `none()` or `all()` with `all_users`,
  `users`, `all_roles`, `roles`, `everyone` and `replied_user`. It
  converts into the request body type.
- `rda_gateway::shard::identify::SessionStartGate`: the session start
  count of a process, shared by its shards through
  `ShardOptions::session_starts`. A shard takes a start before every
  IDENTIFY (resumes take none), waits offline until the limit resets
  when none is left, and stops with `FatalReason::SessionStartsExhausted`
  when a mass identify (another shard identifying at the same time)
  would use the reserve. The count is refreshed from `GET /gateway/bot`
  single-flight when the limit resets, every ten minutes and after a
  close that ends a shard (`refresh`, `run_refresh`), checks a startup or
  reshard up front (`check_mass`), reports
  `rda_gateway_session_starts_remaining`, and can allow a mass identify
  explicitly (`allow_mass_identify`).
- `ClientBuilder::allow_mass_identify()`: lets a startup, a new
  generation of shards or a recovery after an outage use the reserve of
  the daily session start limit.
- `ClientBuilder::session_start_reserve(n)`,
  `SessionStartGate::fixed_reserve(n)` and
  `SessionStarts::set_fixed_reserve(n)`: keep another number of daily
  session starts for single shards than `max(5, 2% of the shard count)`,
  for example a larger one for several processes that may start at the
  same moment. Resharding keeps the value.
- `rda-proxy gateway` counts the daily session starts of its shards: one
  count for its range, read from `GET /gateway/bot` and refreshed like a
  bot's, a start-up check that refuses a range whose identifies would use
  the reserve, and `rda_gateway_session_starts_remaining` on `/metrics`.
  A refused start-up or a shard stopped by the limit exits with code 75
  (`EX_TEMPFAIL`, start again after the reset) instead of 78. New options
  `--allow-mass-identify on` (`RDA_PROXY_ALLOW_MASS_IDENTIFY`) and
  `--session-start-reserve <N>` (`RDA_PROXY_SESSION_START_RESERVE`), and
  the Helm values `gatewayProxy.allowMassIdentify` and
  `gatewayProxy.sessionStartReserve`. With `--gateway-url` no starts are
  counted.
- Broker conformance suite: `rda_gateway::source::conformance` (feature
  `unstable-conformance`) drives a broker backend's publisher and consumer through
  the event source contract (partition sharing and order, repeats, crash
  redelivery, quarantine, envelope MACs, worker commands and reply
  partitions, partition hooks and cache positions). The Redis broker's
  tests now run it.
- Log brokers: `rda_gateway::source::log` builds the event broker on any
  partitioned append-only log (`PartitionLog`: append, read from an
  offset). `LogBroker` publishes envelopes (with a per-event message ID
  for logs that deduplicate) and carries worker commands; `LogConsumer`
  is the worker's event source, with partition leases, compare-and-set
  progress commits, crash redelivery with delivery counts, quarantine
  and a recent-event window, all coordinated through the `rda-store`
  traits. `MemoryLog` is an in-process log for tests and single-process
  setups. Passes the broker conformance suite.
- NATS JetStream broker: new crate `rda-nats` with `NatsLog`, the log
  broker's `PartitionLog` on three JetStream streams (events, quarantine,
  commands) with per-partition subjects and length limits. Events are
  published with `Nats-Msg-Id`, so a republished event is stored once
  within the duplicate window. The conformance suite runs against a NATS
  server when `RDA_TEST_NATS_URL` is set.
- Workers on NATS JetStream: `rda::broker::Broker::nats(url, &store)` and
  `Broker::nats_with(NatsLog::builder(..), &store)` (feature `unstable-nats`,
  `rda::nats`), and `Broker::log(log, &store)` for a `PartitionLog` of
  your own; all return a `LogSource` with the same settings as the Redis
  source (group, partitions, keys, lease TTL, snapshots). The broker
  module is now available with `unstable-event-source`.
- `rda-proxy gateway --broker nats://...` (or `--broker-file`,
  `RDA_PROXY_BROKER`) publishes to NATS JetStream instead of Redis
  Streams, with `--nats-creds-file`, `--nats-stream` and
  `--nats-subject`; Redis still holds the sessions, leases and the
  broker's coordination. The Helm chart gains `gatewayProxy.broker`
  (`kind: redis | nats`, NATS URL or Secret key, stream and subject
  prefixes) for the gateway proxy and the workers.
- Kafka broker: new crate `rda-kafka` with `KafkaLog`, the log broker's
  `PartitionLog` on three Kafka topics through the pure-Rust `rskafka`
  client (no librdkafka, no C toolchain), with SASL PLAIN/SCRAM.
  Workers use `rda::broker::Broker::kafka(brokers, &store)` or
  `Broker::kafka_with(KafkaLog::builder(..), &store)` (feature `unstable-kafka`,
  `rda::kafka`); `rda-proxy gateway --broker kafka://host:port,...`
  publishes to it, with `--kafka-prefix` and `--kafka-sasl`. The Helm
  chart's `gatewayProxy.broker.kind` accepts `kafka`; its NATS URL
  settings are now `url`, `urlFromSecret` and `secrets.brokerUrlKey`.
  The conformance suite runs against a cluster when
  `RDA_TEST_KAFKA_BROKERS` is set.
- Live resharding: when Discord closes a shard with 4011 (sharding
  required), a client with automatic sharding starts a new generation of
  shards with the recommended count next to the running one, cuts over
  once every new shard is connected and closes the old shards, with no
  event lost or handled twice across the overlap. Commands, voice,
  health and shard-affine jobs follow the new shard count.
  `ClientBuilder::auto_reshard(false)` keeps 4011 fatal; with a shard
  range or persisted sessions it stays fatal.
- Gateway building blocks for live resharding: `rda_gateway::shard::overlap::Overlap`
  (admits each dispatch once while two generations run, a
  `FrameFilter`), `ShardOptions::filter`, `ShardOptions::epoch_base` (a
  generation's cache positions start above the old one's) and
  `Stages::unordered_while` (cache positions off during the overlap).

- HTTP mode: `HttpBotBuilder::replay_store` refuses replayed interaction
  requests across replicas through a shared `ReplayStore`; implemented
  for `Store` (any key-value backend, one compare-and-set write with a
  time to live per interaction). A failing store degrades to the
  per-process check with a warning.
- Cloudflare Workers: `rda::workers::D1ReplayStore` (a `ReplayStore` on a
  D1 database, table created on first use, expired IDs purged as new ones
  arrive) and Cron Triggers: `rda::workers::scheduled` routes a Worker's
  `scheduled` event to the handlers of an `rda::http_mode::CronTriggers`
  by cron expression, with a REST client from the bot token
  (`ScheduledCtx`). The `worker-09` feature now enables `worker`'s `d1`
  bindings.

- Jobs in your own Postgres transaction: `Schedule::transactional(&postgres)`
  resolves a typed job (name, payload, unique key, priority, run time,
  queue) into an `rda_postgres::TransactionalJob`, which adds it inside a
  transaction of the caller's own, so the job exists exactly when the
  transaction commits. `TransactionalJob::execute` runs it on a
  `tokio_postgres` transaction or client (feature `tokio-postgres-07` of
  `rda` and `rda-postgres`); other clients bind its statement and
  parameters. `PostgresStore::transactional` does the same for raw store
  jobs.

- `rda jobs`: manage a bot's background jobs from the command line.
  `stats` (counts per queue and the oldest due job's wait), `ls`, `dead`,
  `progress` (bulk jobs), `inspect <ID>`, `retry <ID>` / `retry --all`
  (`--newer-than <AGE>` for only the jobs that died within it),
  `cancel <ID>`, `delete <ID>` and `purge --older-than <AGE>`, with
  `--json` output. The tool runs the bot's own binary (built, or given
  with `--exec`) with `RDA_JOBS_REQUEST` and `RDA_JOBS_RESPONSE` set;
  `Client::run` then answers through the client's `Jobs` and its store
  (memory, local, Redis or Postgres) and returns without connecting.
- Helm chart: `restProxy.cluster.enabled` runs `restProxy.replicas` REST
  proxies that share their rate limits in Redis (rolling replacement
  without surge, `restProxy.cluster.redisUnavailable` for the fallback),
  and `gatewayProxy.projection` turns on the cache projection.
  `rda-proxy rest --redis-prefix` sets the prefix of the shared keys.

- `rda::resolve::Resolver` (feature `cache`): looks guilds, guild
  channels, roles and members up in the local cache, then in an
  `ExternalStore` such as the Redis cache projection, then over REST,
  and offers channels and roles fetched over REST to the cache. A store
  that fails is skipped. The `redis` feature now includes the projection
  reader (`rda::redis::RedisCacheProjection`).

- `rda-proxy gateway --project-cache on` writes guild metadata, guild
  channels and roles to a `RedisCacheProjection` after each published
  event, at the event's stream position; `--project-members <N>` keeps up
  to `N` members per guild (member chunks included) and
  `--projection-ttl` sets how long a guild stays after its last event.
  New metric `rda_proxy_gateway_projection_failures_total`.

- `rda_redis::RedisCacheProjection` (feature `projection`): a read-only
  copy of guild metadata, guild channels, roles and (up to a limit per
  guild, off by default) members in Redis, written from gateway events
  by the process that receives them and read by any other process, also
  as an `rda_cache::ExternalStore`. Each event is one Lua script; events
  older than a guild's stored position are ignored, a guild whose write
  failed is deleted once Redis answers again, and guilds expire a day
  (configurable) after their last write. Values are Discord's JSON.

- `rda_cache::ExternalStore`: an asynchronous second place to look up
  guilds, guild channels, roles and members the local cache does not
  hold, such as a cache projection another process keeps in a shared
  database. A miss or an `ExternalStoreError` sends the caller on to
  REST.

- `rda-proxy rest` runs as a cluster: with `--redis` and
  `--cluster-size <N>`, several proxies share each bot's per-route
  buckets and global limit in Redis, so they can serve one bot side by
  side. `--redis-unavailable local|refuse` chooses what a proxy does
  while Redis cannot be reached: go on with `1/N` of the global limit
  (default) or answer `503`. New metrics `rda_proxy_shared_limits_up`,
  `rda_proxy_shared_limit_waits_total` and
  `rda_proxy_shared_limit_errors_total`.
- `rda_redis::RedisRateLimits` (feature `ratelimit`): a bot's buckets and
  global limit kept in Redis for several processes sending with its
  token. `acquire` and `complete` are atomic Lua scripts timed by the
  server's clock; a route's bucket is learned by one request across all
  processes, and 429s close buckets or the global limit for everyone.

- REST: per-request rate limit statistics. `Response::rate_limit()` and
  `RawResponse::rate_limit()` return a `RateLimitStats` with how long the
  request waited for the rate limiter, how many 429s the client absorbed
  by retrying (sublimits counted separately) and how many attempts it
  took; `Request::send_with_stats()` returns them for failed requests
  too.
- REST circuit breakers (`rda_http::circuit`), on by default: one per
  route group (`messages`, `members`, `guild-admin`, `webhooks`, `other`)
  and per host (`discord.com`, `proxy`). At least half of 20 or more
  attempts failing with a `5xx`, a timeout or a connection error within
  30 seconds opens a breaker; its requests then fail at once with the
  new `HttpError::CircuitOpen` and are not retried, until a probe after
  15 seconds (doubling up to five minutes) succeeds. 429s and 4xx never
  open one, and interaction callbacks are exempt. States are reported by
  `rda_rest_circuit_state{class}` and `Http::circuit_state`;
  `Http::rest_unavailable` tells when the bot's REST calls cannot go out.
  `HttpBuilder::circuit_breakers(false)` turns them off.
- REST: per-guild 403 breaker. A guild that answers `403 Forbidden` ten
  times within a minute gets no requests but interaction responses for
  five minutes; they fail with the new `HttpError::GuildForbidden`
  without being sent, keeping the invalid request counter clear.
- REST: a retry budget. Retries after 5xx responses, network errors and
  429s are capped for the whole client at a tenth of the requests of the
  last ten seconds (at least five per second); beyond it the failure is
  returned at once, a 429 as `HttpError::RateLimited`.
- Health: the `gateway_only` degraded mode is now reported, while the
  REST client's circuit breakers keep the bot's REST calls from going
  out (`Http::rest_unavailable`).
- Cloudflare Workers: the `worker-09` feature adds `rda::workers`.
  `workers::handle(request, env, context, |env| ..)` answers a Worker's
  `fetch` request with the bot the closure builds (the REST client comes
  from the `DISCORD_TOKEN` secret), and `workers::serve` with a handler
  kept by the Worker. Handlers still running after the response are
  kept alive through `waitUntil` and cancelled after 25 seconds. Example
  in `examples/workers`.
- `rda new --template http-worker` creates a Cloudflare Worker project
  with `wrangler.toml`; the bot token is a Worker secret, never a file.
- The command framework (commands, components, modals, middleware) and
  `HttpBot::into_handler` build for `wasm32-unknown-unknown` with
  `default-features = false, features = ["http-mode"]`, without tokio.
  Enabling `gateway` on `wasm32` now fails with a message naming that
  feature set.
- `InteractionHandler::now` gives the receive time of a request on the
  bot's clock.
- `rda_rt::wasm::{TaskTracker, Cancellation, ShutdownTimeout}`: tracked
  tasks with a cancellation tree on the JavaScript event loop;
  `TaskTracker::wait` completes once no task is running, for hooks such
  as `waitUntil`.
- `HttpBot::into_handler` turns an HTTP-mode bot into an
  `InteractionHandler` that answers `InteractionRequest`s from any HTTP
  server or serverless request handler with an `InteractionResponse`
  (status, content type, body): the same pipeline as `serve` (method and
  size checks, signature and time window, `PING`, replay refusal,
  routing, initial response in the body), plus `shutdown` and `running`.

- `rda_http::transport::FetchTransport` (feature `fetch` of `rda-http`,
  enabled by `rda`'s `http-mode`): the default transport on `wasm32`,
  sending requests through the JavaScript runtime's global `fetch`
  (Cloudflare Workers, Deno, Node.js) without following redirects, with
  the configured timeout (`AbortSignal.timeout`) and body limit. `rda`
  with `default-features = false, features = ["http-mode"]` now builds
  for `wasm32-unknown-unknown` without tokio.

- `rda_rt::crypto` builds on `wasm32`: interaction signatures are
  verified with `ed25519-dalek`'s strict check and custom IDs signed with
  the pure-Rust `hmac` and `sha2` crates there, with the same results as
  the aws-lc-rs backend on native targets.

- Metrics: `rda_jobs_enqueued_total{kind}` per enqueue that saved a job
  (`Jobs::attach_metrics` for jobs used without a client),
  `rda_executor_active_keys`, and with `memstats`
  `rda_cache_bytes_estimate{resource}`.

- Bulk pacer: `JobCtx::pacer()` sends a job's REST requests with bulk
  priority and at most until the job's timeout, and adapts how many run
  at once on each route by AIMD (one more after 20 requests without a
  rate limit wait, capped by `X-RateLimit-Remaining`; halved after a
  rate limiter wait over a second, any 429, or a rate limit refusal, as
  reported by `RateLimitStats`, so slow responses do not count). `Pacer::each` runs a batch
  of items through it.

- Custom cache models: `CachePolicy::member_model::<M>(selection)` keeps
  a slim representation of the members a `MemberPolicy` selects, built
  with `CacheModel::from_full` from each member event, without the full
  member or its user. Read them with `GuildCache::member_model`,
  `Cache::member_model`, `Ctx::member_model` and `EventCtx::member_model`;
  `Cache::model_stats` counts them and, with `memstats`, estimates their
  memory. A cache with models refuses to restore snapshots
  (`SnapshotError::CustomModels`).
- Recording and replay: `ClientBuilder::record(Recorder::start(..))`
  (feature `record`) writes a bot's gateway dispatches and REST
  exchanges to a versioned JSON Lines file. Everything is redacted
  before it is written: request headers and the token are never
  recorded, paths are reduced to route templates, IDs are remapped with
  a key that is never stored, user names and message content are
  replaced, contact details and CDN signatures are removed. Files are
  created private, have a size limit and expire after a retention
  period. `rda_test::replay::Replay` (feature `replay`) feeds a
  recording to a bot under test on a fake clock at the recorded times
  and reports how its REST calls differ from the recorded ones.
  Shards accept a `FrameTap` that sees every dispatch frame.

- Dry runs: `ClientBuilder::dry_run(DryRun::new())`, `mode = "dry-run"`
  in `rda.toml`, `RDA_MODE=dry-run`, `--mode dry-run` or
  `rda dev --dry-run` run a bot against the real gateway while every
  REST call that would change something fails with `HttpError::DryRun`
  instead of being sent (interaction responses are still sent unless
  blocked). The mode must be unambiguous, the client warns at start-up,
  health reports `read_only` and `rda_dry_run` is 1.

- Gateway proxy and workers: `rda-proxy gateway` runs a range of shards
  and publishes their events to Redis Streams, completing each event
  only once Redis stored it; on a graceful stop it saves the sessions,
  and the next start resumes them. Clients built with
  `ClientBuilder::source(Broker::redis(url).group(..))` (feature
  `unstable-broker`) are workers: they run handlers, commands and components on
  those events instead of connecting shards, and acknowledge an event
  only after its handlers finished. The workers of a consumer group
  split the partitions (by guild, 256 by default) through leases, take
  over a crashed worker's partitions and its unfinished events, skip
  copies of handled events, and quarantine events that keep failing.
  Envelopes can be signed with HMAC-SHA256. The lower-level pieces are
  `rda_redis::broker` (`RedisBroker`, `RedisConsumer`) and
  `rda_gateway::source` (feature `unstable-event-source`).

- Warm worker caches: `rda-proxy gateway` keeps a minimal cache (guild
  structure and the bot's own member) of the events it published and
  serves a partition's guilds at `GET /snapshot/{partition}` on its
  management port (with `--snapshot-secret-file` off loopback, checked
  as `Proxy-Authorization`; `407` otherwise). A worker given
  `RedisSource::snapshots(url)` and `RedisSource::snapshot_secret` loads
  each partition it takes over from every proxy before reading it, and
  drops a partition it gives up. Cached guilds carry the stream position
  of their last event, so events a snapshot reflects are not applied
  twice. After `READY` the proxy publishes the shard's guild list to
  every partition, so workers drop guilds a re-identified session lost;
  on a graceful stop it saves a cache snapshot with each session and
  resumes a session only with its snapshot. New API:
  `Cache::snapshot_partition`, `Cache::restore_partition`,
  `Cache::remove_guilds`, `Cache::sync_shard_guilds`,
  `SnapshotError::WrongPartition`, `SeqToken::ordered_at`,
  `SeqToken::cache_position`, `rda_gateway::source::control`,
  `PartitionHooks`, `EventSource::cache`, `rda_redis::broker::EntryId`
  and `RedisConsumer::hooks`.

- `rda-proxy gateway --shards-per-proxy PER/TOTAL --ordinal K`
  (`RDA_PROXY_SHARDS_PER_PROXY`, `RDA_PROXY_ORDINAL`) runs shards
  `K × PER` up to `PER` more, so the proxies of a StatefulSet take their
  range from the pod index.

- A Helm chart, `deploy/helm/rda`: a sharded bot StatefulSet whose pods
  take their shard range from the pod index, or gateway proxies with
  worker pods warmed from the proxies' snapshots, and optionally the REST
  proxy. Probes on `/healthz` and `/readyz`, a 45 second grace period for
  the graceful shutdown, secrets as files from an existing Secret,
  PodDisruptionBudgets, and optional NetworkPolicies, ServiceMonitors and
  worker autoscaling.

- Gateway commands from workers: `Client::set_presence`,
  `Client::request_members` and voice joins work on a worker. The
  command is published to the shard's command stream and `rda-proxy
  gateway` sends it on the shard within the outgoing limit; the chunks of
  a member request are published to a partition of the worker that
  asked. The proxy keeps the last presence for the next identify, drops
  member requests and voice states older than a minute, and only accepts
  presence, voice state and member request commands (signed with the
  envelope keys when set). New API: `rda_gateway::source::command`
  (`ShardCommand`, `CommandSink`, `remote_shards`, `deliver`),
  `EventSource::commands`, `BotPresence::from_payload`,
  `CommandError::Unsupported` and `CommandError::Unavailable`, and in
  `rda_redis::broker` `RedisConsumer::commands`, `RedisCommands`,
  `CommandReader` and `RedisBroker::{send_command, command_reader,
  announce_shards, shard_count, last_presence}`.
- `rda-proxy gateway` serves `/healthz`, `/readyz` (every shard has a
  session) and `/metrics` (shard metrics, publishing and worker command
  counters) on `--metrics-listen`, default `127.0.0.1:9091`.
- Broker workers read their own pending events again after an
  acknowledgement failed, instead of leaving them until the partition
  moves (`ConsumerStats::rechecked`), and stop reading a partition whose
  lease was not renewed within 60% of its TTL (`ConsumerStats::fenced`
  counts it).

- Queue wake-up signals: `QueueStore::listen(queue)` gives a
  `QueueListener` that completes when jobs were added to the queue, also
  by another process sharing the store. The default returns `None`, so
  existing backends keep compiling and rely on polling. `Memory` and
  `LocalStore` signal `enqueue` and `retry_dead`; backends build theirs
  on `QueueSignals`, and `conformance::signals` (part of
  `conformance::all`) checks them. The job worker wakes on these
  signals, so jobs enqueued elsewhere run at once instead of at the
  next poll.
- Postgres store: job workers are woken through `LISTEN`/`NOTIFY`.
  Triggers (schema migration 4) notify the channel `rda_queues` when a
  job is added, also through `enqueue_statement` in your own transaction
  on commit, or released to run earlier; each store listens on one
  extra session connection with TCP keepalives, reconnects with backoff
  when it is lost (workers poll meanwhile), and wakes its listeners
  once when it listens again.
- Redis store: job workers are woken through pub/sub. Adding a job
  (`enqueue`, `retry_dead`) publishes the queue's name on
  `<prefix>queues` from the same script; each store subscribes on one
  extra connection, reconnects with backoff when it is lost (workers
  poll meanwhile) and wakes its listeners once when it is back. ACL
  users need `PUBLISH`, `SUBSCRIBE` and the channel.
- `PostgresIdentifyQueue`: IDENTIFY pacing shared through Postgres
  (schema migration 5): one row per identify bucket, locked for one
  statement per turn and timed by the server's clock, with waiters
  served in the order they asked and dropped after five seconds of
  silence. `Store::postgres` and `Store::from_postgres` now bring it, so
  shard ranges on a Postgres store keep to Discord's identify limit
  without Redis.
- Shared cooldowns: `Cooldown::shared()` (or
  `.store(CooldownStore::Shared)`) counts uses in the client's store, so
  every process of the bot shares them:
  `#[command(cooldown = per_user(hours(24)).shared())]`. Each key is one
  key-value entry whose expiry is its GCRA arrival time, written by
  compare-and-set and timed by the store's clock; it is named after the
  command or by `Cooldown::named`. Without a store, or when it fails,
  the use is counted in the process and a warning is logged.
  `Cooldown::check_shared` checks a cooldown against any `Kv` by hand.
- Job queues: `JobOptions::queue` (`#[job(queue = "mail")]`) puts a job
  type in a named queue with workers of its own; the client starts one
  worker per queue (`Jobs::queue_names`, `Worker::queue`). Listing,
  stats, cancelling and dead jobs cover every queue;
  `JobFilter::queue` and `Jobs::queue_stats` look at one.
- Global queue limits: `Jobs::global_limit(queue, n)` lets at most `n`
  jobs of a queue run at once across all processes, kept with slot
  leases in the store.
- Resumable bulk jobs: `JobCtx::bulk` runs work in chunks and saves a
  `BulkProgress` (cursor, items done, total) as the checkpoint after
  each, continuing from it after a failure, a restart or a shutdown.
  `QueuedJob::progress`, `QueuedJob::bulk_progress` and
  `QueuedJob::checkpoint_as` show how far a job has got.
- `rda_store::queue::JobInfo` carries the job's last checkpoint
  (`checkpoint`), filled by every backend.
- Shard-affine jobs: with `Jobs::shard_affine`, `Schedule::guild` and
  `Schedule::shard` save a job in its queue's part for that shard, and
  only the client running the shard runs it (one worker per queue and
  owned shard, `Worker::shard`).
- Postgres store: the new `rda-postgres` crate implements the key-value,
  lease and queue capabilities of `rda-store` (with dead jobs, paging
  and queue statistics) on PostgreSQL 13 or later, and passes the same
  conformance suites as the other backends. `Store::postgres(url)`
  (feature `postgres` of `rda`) connects and creates the tables in the
  schema `rda`; `PostgresStore::builder` changes the schema, the number
  of connections and whether tables are created, and
  `Store::from_postgres` uses the result. Times are the server's.
  Workers claim jobs with `FOR UPDATE SKIP LOCKED`, unique job keys are
  a partial unique index, and `PostgresStore::enqueue_statement` adds a
  job inside a transaction of your own on any Postgres client.
  `sslmode=require` URLs connect with TLS (feature `tls`, enabled by
  `rda`'s `postgres`), checking the certificate with the operating
  system's verifier.
- The bot exports its own metrics. Each `Client` owns a metrics
  registry (`Client::metrics`), and the health server serves it in the
  Prometheus text format on `/metrics` (`Client::metrics_text` returns
  the same text). Shards, the REST client, event and interaction
  handlers, the job worker and the task runner record the catalog's
  metrics: shard states and heartbeat latency, reconnects, events,
  REST requests, durations, rate limit waits and 429s, handler errors,
  panics and durations, interaction acknowledgement latency, job and
  task outcomes, the job queue and the cache, so the Grafana dashboards
  under `deploy/` show bot-side data. On a non-loopback address
  `/metrics` is served only with `ClientBuilder::metrics_public`.
- `rda_base::metrics`: the `MetricsSink` trait, the `Registry` sink
  (bounded series per metric, Prometheus rendering), fixed-bucket
  `Histogram`s and the `text` module for the exposition format.
  `MetricInfo` carries each metric's help text.
- `HttpBuilder::metrics` and `Http::attach_metrics` report a REST
  client's metrics to a sink; `Http::invalid_requests` returns the
  invalid request count of the last ten minutes. `ShardOptions::metrics`
  does the same for a shard. `TooManyKind::scope` names the `scope`
  label of 429s.

- `rda-voice` supports Discord's end-to-end encryption of voice (the DAVE
  protocol, version 1), which Discord requires in voice channels, behind
  the new default feature `dave`. The bot announces DAVE support, joins
  the call's MLS group (external sender, key packages, proposals,
  commits and welcomes, invalid commit recovery), follows protocol
  transitions in both directions, and encrypts each Opus frame for the
  other members before transport encryption. `Voice::join` returns once
  audio can be sent encrypted (after about two seconds when the bot is
  alone in the call). Frames that cannot be encrypted yet are
  dropped (counted in `CallStats::frames_dropped`), never sent in the
  clear.

- `rda-voice` mixes tracks: `Call::play(input)` starts a track next to
  the ones playing and returns a `TrackHandle` (pause, resume, stop,
  `set_volume`, `seek`, `position`, `ended`); `Call::play_only` replaces
  the others. A single Opus track at volume 1.0 is sent as it is; PCM
  input, several tracks or another volume are decoded, mixed, clipped
  and encoded with libopus (new default feature `mixer`, built from
  source with CMake), allocation-free once warmed up. New inputs:
  `PcmSource` and `Pcm` for raw 48 kHz samples, `Wav` for WAV files,
  `Input::bytes` to pick the reader by the file's first bytes, and
  seeking for `OggOpus`. `CallEvent::TrackEnd` carries the track's ID.

- `rda-voice` runs each call's audio on a dedicated mixer thread with a
  timer of its own, so a stalled async runtime no longer delays frames.
  Packets go out through a non-blocking socket; a full socket buffer
  drops the packet instead of delaying the stream.

- `rda-voice` receives audio behind the new `receive` feature: with
  `Voice::builder().receive(true)` the bot joins undeafened, calls report
  `CallEvent::SpeakingStart`, `SpeakingEnd` and `ClientDisconnect`, and a
  `receive::Recording` hands out the decoded 20 ms frames of the members
  who consented. A recording only starts with a `receive::Consent`
  (announced, per user, or obtained elsewhere). Packets are decrypted
  (transport encryption and DAVE), reordered in a jitter buffer, and lost
  ones concealed by the Opus decoder; repeated DAVE decryption failures
  make the bot rejoin the MLS group.

- `deploy/`: basic Grafana dashboards (`deploy/grafana/`: fleet, REST,
  interactions and jobs) and alert rules as a `PrometheusRule`
  (`deploy/prometheus/rda-rules.yaml`), built on the stable metric names
  of `rda_base::metrics` and the proxy's metrics, and a Dockerfile for a
  bot (`deploy/docker/bot.Dockerfile`: release build, distroless,
  non-root). A workspace test keeps the files to known metric names.
- `rda entitlements test --sku <ID> (--user <ID|@me> | --guild <ID>)`
  creates a test entitlement (`@me` is the application's owner, or the
  team owner), and `rda entitlements test --delete <ID>` deletes one.
- `rda linked-roles sync`: registers the application's role connection
  metadata records from a JSON file (`--file`, default
  `linked-roles.json`, records as Discord takes them). The records are
  checked against Discord's limits first and compared with the
  registered ones; the command is a dry run (exit code 1 when something
  would change) unless `--apply` is given.
- `rda commands check` (also `rda lock check`): fails with exit code 1
  while the bot's commands differ from the committed `commands.lock`,
  listing the changes as breaking for users, additions, settings and
  cosmetic; `--update` rewrites the lock. It needs no token. The commands
  come from the bot's export or `--from`, the lock from `--lock`
  (default `commands.lock`).
- `rda_model::command_lock::{render_normalized, compare_normalized}` for
  commands that are already normalized, such as an exported manifest.
- `ClientBuilder::shard_multiple(n)` for bots on large bot sharding:
  `build()` refuses a shard range whose total is not a multiple of the
  shard number Discord assigned, and the client refuses to start when
  Discord's recommended count is not one either, instead of every shard
  failing with close code 4010.
- Leader-only command sync: `ClientBuilder::command_sync(CommandSyncPolicy::leader(store.lease("command-sync")))`
  lets only the process that holds the lease sync the commands at start;
  the others skip the sync with a log line and take the command IDs the
  leader wrote to the store (or read them from Discord when there are
  none yet). The lease is per command set, so a deployment with changed
  commands syncs at once; it is held for its TTL (`LeaderLease::ttl`, 10
  minutes by default) and released when the sync fails.
  `CommandSyncPolicy::every_start()` is the default. `Store::lease(name)`
  makes such a `LeaderLease`.
- Audit log correlation: `EventCtx::audit_for(&event)` returns the audit
  log entry behind a kick (`GuildMemberRemove`), ban or unban, member
  update, or channel or role change: who did it and why. Entries from
  `GUILD_AUDIT_LOG_ENTRY_CREATE` are kept for 30 seconds and matched by
  guild, target and action, so the entry may arrive before or after the
  event; the lookup waits up to five seconds (`.timeout(..)`) and gives
  `None` when there is no entry. `AuditQuery` looks up other actions;
  `AuditSubject` lists the supported events. Needs the
  `GUILD_MODERATION` intent, which the error says when it is missing.
- Shards across processes: `ClientBuilder::shards(range)` runs part of
  the bot's shards (a `ShardRange` from `ShardRange::new`,
  `ShardRange::from_ordinal(ordinal, per_process, total)` for StatefulSet
  pods, `ShardRange::from_env()` for `RDA_SHARDS`, or the `shards`
  setting of `Config`, which no longer has to be a full range). At start
  the client refuses a range that does not own whole identify buckets
  (`ShardRange::is_aligned(max_concurrency)`). `ClientBuilder::identify_queue`
  sets the identify queue (for example one shared by several processes);
  a Redis store brings one by itself. With `persist_sessions` on a shared
  store, each shard's session lease keeps two processes from running the
  same shard. `Health::first_shard` tells which shard `Health::shards()`
  starts at, `Client::set_presence` changes only the shards this process
  runs, and commands for other processes' shards (voice, member requests)
  fail as `ShardStopped`.
- Feature `redis` on `rda`: `Store::redis(url).await?` connects to a
  Redis server and uses it as the bot's store, and `Store::from_redis`
  takes a configured `RedisStore` (another key prefix). With such a store
  the client paces IDENTIFY through Redis (`RedisIdentifyQueue`), so
  shards in several processes keep to the identify limit between them.
  `rda::redis` re-exports the `rda-redis` crate, which is now published.
- `rda-redis` feature `tls`: `rediss://` URLs connect over TLS (rustls
  with the aws-lc-rs provider, the same TLS stack as the gateway, and the
  operating system's root certificates). The `rda` feature `redis`
  turns it on.
- `rda_redis::RedisSharedCounters` (feature `ratelimit`): a
  `SharedCounters` on Redis, so processes sending from one IP address add
  up their invalid requests. One sliding ten-minute window of ten-second
  slots per counter name, timed by the server's clock and kept in one
  hash (Redis Cluster safe); errors never show the connection URL.
- `rda-proxy rest --redis <url>` (or `RDA_PROXY_REDIS_URL`, or
  `--redis-file` / `RDA_PROXY_REDIS_URL_FILE` for a URL with a password)
  shares the proxy's invalid request count with the other proxies
  behind the same egress IP (`--redis-counter <name>`, one name per
  address). The proxy brakes on the larger of its own and the shared
  count and reads the shared count every five seconds, so the other
  processes' invalid requests slow it down too.
- `rda-proxy rest`: a REST proxy that owns the rate limits of every
  process using a bot token. It maps each request to its route with the
  same recognizer as the client (unknown paths, `..` segments and
  encoded slashes are refused), keeps one rate limiter per configured
  bot token and one invalid request counter for the IP address (with
  the same 80 % / 95 % brakes as the client), and never retries.
  Clients authenticate with a proxy secret (`Proxy-Authorization:
  Bearer`, required to listen off loopback, otherwise exit code 78);
  only configured bot tokens are forwarded and the proxy never adds one.
  Its own answers carry `X-Rda-Proxy` (407 for authentication, 404 for
  unknown routes, 503 for rate limits, the brake and shutdown, 502/504
  when Discord cannot be reached). `/healthz`, `/readyz` and `/metrics`
  are served on a separate port; logs show route templates and a short
  token hash only. Shutdown drains requests in flight. Includes a
  Dockerfile for a non-root image, and a guide section in "Deploying".
- `HttpBuilder::rest_proxy` sends a client's requests through a REST
  proxy (`rda-proxy rest`) with `RestProxy` and an optional
  `ProxySecret` (sent as `Proxy-Authorization: Bearer`). Proxied requests
  skip the client's own rate limiter and carry their priority in
  `X-Rda-Priority`; interaction responses and requests with webhook or
  OAuth2 tokens still go straight to Discord.
  Answers the proxy makes itself (marked `X-Rda-Proxy`) become
  `HttpError::Proxy`, `RateLimited` or `InvalidRequestBrake`, or are
  retried like network errors when the proxy could not reach Discord; a
  proxy `407` never starts the bot token check. `Priority::as_str` and
  `Priority::parse` name priorities for the header.
- `rda_http::ratelimit::InvalidRequests` (the sliding ten-minute window
  behind the invalid request brakes) and `BrakeLevel::for_count` are
  public, and the new `SharedCounters` trait lets processes that send
  from one IP address add up their invalid requests in a shared store.
- `rda-voice`: voice connections without Lavalink. `Voice` implements
  `VoiceConnector` (add it with `ClientBuilder::voice_connector`), joins,
  moves and leaves voice channels and keeps one `Call` per guild.
  Calls play already-encoded Opus audio (`OpusSource`, `input::frames`,
  `OggOpus` for Ogg Opus files) on 20 ms deadlines over voice gateway
  version 8 with heartbeats, resume and reconnects, UDP IP discovery and
  `aead_aes256_gcm_rtpsize` / `aead_xchacha20_poly1305_rtpsize`
  encryption. End-to-end encryption (DAVE), encoding, receiving and
  mixing are not supported yet; channels that require DAVE end the
  join with `DisconnectReason::DaveRequired`. The guide has a new
  chapter, "Voice without Lavalink".
- The `rda` command-line tool (crate `rda-cli`) gains `rda new` (a bot
  project from the `standard` or `minimal` template, never overwriting
  files), `rda dev` (rebuilds on every change, keeps the running bot when
  a build fails, and restarts it gracefully so a bot with session
  persistence resumes instead of identifying), `rda commands diff|sync`
  (per-field diff against a guild or the global commands, dry run unless
  `--apply`, global sync refused from a dirty git tree unless
  `--allow-dirty`), `rda perms calc|explain` and `rda invite
  --from-commands` (a least-privilege invite link from the commands'
  `bot_permissions`). Settings come from the environment or a `.env`
  file. The guide has a new chapter, "The `rda` tool".
- `Client::command_manifest`: the client's normalized commands and the
  union of their `bot_permissions` as JSON. With `RDA_EXPORT_COMMANDS`
  set, `run` (and `run_until`, `run_with_http`) writes it to the named
  file and returns without connecting; with `RDA_STOP_ON_STDIN_EOF` set,
  `run` also shuts down gracefully when standard input ends. The `rda`
  tool uses both.
- `CommandSync::dry_run` previews a command sync (guards included)
  without changing anything, and `Http::sync_normalized_commands` syncs
  commands already in normalized form, such as a `commands.lock` file.
- Recurring tasks (`rda::tasks`): `#[task(every = .., fixed_delay = ..)]`
  turns an `async fn(TaskCtx, State<T>, ..)` into a `TaskHandler`;
  `Tasks::register` / `Tasks::add` collect them and
  `ClientBuilder::tasks` runs them with the client (or `Tasks::runner`
  without one). Fixed-rate tasks skip missed ticks and follow an
  `Overlap` policy (`Skip`, `Queue1`, `Allow`); `start_after` and
  `jitter` shift runs. `TaskCtx` gives the run's schedule, the REST
  client, shared state, `stopping()` and `guard()`; errors and panics
  are logged and the task goes on; at shutdown runs get a grace period.
- Singleton tasks (`#[task(singleton)]`, `TaskOptions::singleton`): the
  task runs only in the process that holds its lease in the store
  (`ClientBuilder::store`, or `Runner::store`). The holder renews every
  third of `lease_ttl` (15 s), stops on its own at 60 % of it without a
  renewal, and gives the lease up at shutdown; the others try every
  half TTL with jitter. A run that loses the lease is told to stop and
  `TaskCtx::guard` fails with `TaskStopped::LeaseLost` (checking the
  store after a clock jump); `TaskCtx::fence` is the lease's fence for
  fencing your own writes.
- Cluster tasks (`#[task(scope = cluster)]`, `Scope::Cluster`): each
  occurrence runs once across all processes sharing the store. `every`
  is aligned to the clock in store time; the first process to record an
  occurrence (compare-and-set in the store) enqueues it as a job with a
  per-occurrence unique key, and any job worker runs it (register
  `Tasks::occurrences()` on the bot's `Jobs`). Occurrences missed while
  no process ran follow `Misfire::Coalesce` (default, one run with
  `TaskCtx::missed`), `Skip` or `FireAll { max }`.
- Cron schedules (feature `cron` of `rda`): `rda::tasks::Cron` (a
  pattern with optional seconds, `L`, `W`, `#` and `@daily`, in an
  explicit IANA time zone), `TaskOptions::cron` and
  `#[task(cron = "0 9 * * MON", tz = "Europe/Berlin")]`, for process,
  singleton and cluster tasks. A time in a spring-forward gap runs once
  right after the gap, a repeated fall-back time runs once at its first
  occurrence, and times a wall clock jump steps over are skipped. New
  dependencies `croner` and `jiff` (only with the feature).
- `rda-redis`: `RedisStore` implements `Kv`, `LeaseStore` and
  `QueueStore` (with the dead set, paging and stats) on Redis 6.2+ or
  Valkey, so several processes share settings, leases, jobs and
  cluster task occurrences. Every operation is one Lua script using the
  server's `TIME`; leases carry a fence counter that never goes back;
  the keys of a queue share one hash tag (Redis Cluster). Configurable
  key prefix; `RedisStoreBuilder::clock` for tests. New dependency
  `redis` (redis-rs), not exposed in the API.
- `rda_redis::RedisIdentifyQueue`: an `IdentifyQueue` shared through
  Redis, one IDENTIFY per bucket every five seconds across processes,
  first come first served.
- The job worker looks at its queue at once when the clock reports a
  wall clock jump, so delayed jobs (the durable timers) that became due
  during a suspend fire right away.
- `rda-lavalink`: a Lavalink v4 client. `Lavalink` keeps a pool of nodes
  (websocket with resumable sessions and reconnect backoff, REST for
  loading tracks and changing players) and one `Player` per guild with
  play, pause, seek, volume, filters, stop and destroy. New players go to
  the least loaded node; when a node goes down its players move to
  another node and continue at their position. `events()` streams track
  events and node changes, and `queue::Queue` decides what plays next
  with repeat modes. Unknown fields, load types and events from newer
  servers or plugins never cause errors.
- Feature `lavalink` of `rda`: `ClientBuilder::lavalink` connects a
  `Lavalink` client to the bot's voice events and provides it as
  `State<Lavalink>`; `rda::lavalink` re-exports the crate. The guide has
  a new chapter, "Music with Lavalink", and there is a `music` example.
- `rda::voice` and `ClientBuilder::voice_connector`: any voice backend
  implementing `rda_model::gateway::voice::VoiceConnector` receives the
  bot's own voice state and voice server events before the handler
  queues, plus shard session changes, and gets a `VoiceShardSender` that
  sends the bot's voice state on the guild's shard.
- `rda_gateway::shard::command::VoiceStateRequest` (opcode 4) with
  `ShardHandle::update_voice_state` and `ShardHandle::queue_voice_state`.

- Flows (feature `flows` of `rda`, module `rda::flow`): one `async fn`
  that spans several interactions and survives restarts. Build one with
  `FlowBuilder::new(name, version).idle(..).ttl(..).run(..)`, register it
  with `ClientBuilder::flow` (or `Router::flow`) and start it with
  `Ctx::start_flow` / `start_flow_with`. The `Flow` handle offers
  `once` (a side effect whose result is recorded), `ask`, `choose` and
  `confirm` (prompts with buttons or selects), `modal` (a typed modal shown
  as the initial response) and `finish`. Every step result is saved in the
  store with a compare-and-set; an answer runs the body again from the
  start and recorded steps return their results without running again.
  Flow components carry signed custom IDs (`f:`), are never deferred
  automatically, and answers from other users, older prompts, forged IDs
  and late clicks are refused. `ClientBuilder::custom_id_signer` is now
  available with either `persistent-views` or `flows`.
  Registering the `FlowTimeouts` job ends unanswered flows at their
  deadline, also after a restart, and removes the prompt's components.
  `#[rda::flow(version, idle, ttl, shared, name)]` turns an
  `async fn(Flow, State<T>..) -> Result` into a unit struct that
  implements `IntoFlow`; `ClientBuilder::flows((a, b))` registers several,
  and `Ctx::start_flow` takes any `IntoFlow`.
- Persistent Views can drop their components when they expire:
  `PersistentView::REMOVE_ON_EXPIRY` with the `PersistentViewExpiry` job
  registered in the bot's `Jobs`. Clicks, `PersistentViews::edit_message`
  and `Ctx::reply_persistent_view` schedule it; `PersistentViews::jobs`
  and `expire_later` cover Views sent by other means.
- `rda_test::bot::TestBot::http` (the bot's REST client, for job workers
  in tests) and `Invocation::channel`.
- `rda_model::interaction::InteractionDetails` reads the top-level fields
  of an incoming interaction besides its data (`locale`, `guild_locale`,
  `app_permissions`, `context`, `authorizing_integration_owners` as
  `AuthorizingIntegrationOwners`, `attachment_size_limit`) with the same
  tolerance as `InteractionData`: a malformed field is `None` and counted,
  never an error. `rda::interaction::Interaction::details` and
  `Interaction::entitlements` (each entry a `Parsed<Entitlement>`) expose
  them, read in the second stage; unreadable parts count in
  `WorkerStats::parse_partial`. `Ctx` gains `details()` and
  `app_permissions()`.
- `rda_model::gateway::ReadyApplication` gains `flags_new` (the full flag
  set as a decimal string) and `all_flags()`, which combines it with
  `flags` so flags above bit 30 are not lost. `rda_model::user::User` (and
  the gateway's `UserWithMember`) gain the optional `email` and `verified`
  fields that `READY` and the `email` OAuth2 scope send.
- Zero-downtime deploys (feature `persist` of `rda`):
  `ClientBuilder::persist_sessions(Persistence)` saves each shard's
  gateway session and a snapshot of its part of the cache in the store
  on a graceful shutdown, and resumes the sessions at the next start
  when they are recent enough (`Persistence::max_session_age`, default
  two minutes) and the token, intents and shard count are unchanged.
  Discord replays every event after the last fully handled one, so
  events that arrived while the bot was down, or were still unhandled at
  shutdown, are not lost. Each shard's session is guarded by a lease in
  the store, so two processes never use one session. See "Zero-downtime
  deploys" in the deploying guide.
- `rda_store::session`: `SessionRecord`, `SessionStore` (per-shard
  records with lease-fenced writes) and `SnapshotStore` (chunked blobs
  with a manifest written last).
- `rda_gateway::persist`: `ParkedSession`, `SessionPark`,
  `StoredSession`, `resume_from`, `token_fingerprint`; and
  `ShardOptions::resume` / `ShardOptions::park` to resume a session from
  an earlier process and hand it over at shutdown.
  `Watermark::resume_at`, `Watermark::issued`, `Session::restore`,
  `Session::session_id`, `Session::resume_url`.
- `SeqToken::leave_unfinished` (forwarded by `Envelope` and
  `ShardEvent`): drops an event without completing its sequence number,
  for events a shutdown drops before handling them.
- `rda_cache::snapshot` (feature `snapshot`): `Cache::snapshot`,
  `CacheSnapshot::encode`, `Cache::restore`, `RestoreReport` and
  `SnapshotError`. Snapshots never contain presences or messages.

- `rda_cache`: `CacheResource` names each kind of cached data.
  `CachePolicy::resource(resource, keep)` turns one on or off (the
  boolean switches such as `bans(true)` are now shorthands for it), and
  `CachePolicy::sweep(resource, Sweep::every(interval).older_than(age))`
  sets how often its sweeper runs and, for archived threads and idle DM
  channels, after how long entries go; `Sweep::off()` stops a sweeper.
  `Sweeper::resource` and `CacheResource::sweeper` map between the two.
- `rda_cache::OldValue` gains `SoundboardSound`, `AutoModerationRule`,
  `Integration`, `Presence`, `Entitlement` and `Subscription` (the value
  before the matching update event) and `Invite` (the invite an
  `INVITE_DELETE` removes). The update events `GuildSoundboardSoundUpdate`,
  `AutoModerationRuleUpdate`, `IntegrationUpdate`, `EntitlementUpdate`,
  `SubscriptionUpdate` and `PresenceUpdate` now fill `old` from the cache
  when it keeps that resource.
- Delete events carry the deleted value from the cache in `old`, as
  update events carry the value before the change: `MessageDelete`,
  `GuildDelete`, `GuildMemberRemove`, `ChannelDelete`, `ThreadDelete`,
  `GuildRoleDelete`, `InviteDelete`, `GuildScheduledEventDelete`,
  `StageInstanceDelete`, `GuildSoundboardSoundDelete`,
  `AutoModerationRuleDelete`, `IntegrationDelete`, `EntitlementDelete`
  and `SubscriptionDelete` have `old: Option<Arc<T>>`, and
  `MessageDeleteBulk` has `old: Vec<Arc<CachedMessage>>` with the cached
  ones among its IDs. `old` is `None` (or empty) when the cache is off or
  did not have the value; the payload's IDs are always there. The
  message and member values need the `cache` feature.
- `GuildDelete::is_unavailable` and `GuildDelete::is_removed` tell an
  outage from the bot leaving or being removed from the guild.
- `rda_cache::Cache::old_value` also gives the value a delete event
  removes: the guild of a `GUILD_DELETE` (outage or removal), the channel
  of a `CHANNEL_DELETE`, the thread, stage instance, scheduled event,
  soundboard sound, auto moderation rule, integration, entitlement and
  subscription of their delete events, the role of a `GUILD_ROLE_DELETE`
  (new `OldValue::Role`), the member of a `GUILD_MEMBER_REMOVE` (new
  `OldValue::Member`) and the cached messages among the IDs of a
  `MESSAGE_DELETE_BULK` (new `OldValue::Messages`).
- The client logs a warning, once, when presence updates are more than
  70% of the gateway events it receives (checked over windows of 10,000
  events), advising to drop `Intents::GUILD_PRESENCES` if the bot does
  not read presences.
- Feature `memstats` (on `rda` and `rda-cache`): `CacheStats::bytes_by_resource`,
  `bytes`, `total_bytes` and `Cache::bytes_by_resource` estimate the
  memory of each cache resource from its entry count and a documented
  per-entry size (`CacheResource::entry_bytes`); messages use the sizes
  the message cache already weighs. `CacheStats::count` reads a count by
  resource.
- `CachePolicy::required_intents` lists the gateway intents a cache
  policy needs (`CacheResource::intents` per resource): `GUILDS` plus
  those of the resources turned on that are off by default. The client
  adds the non-privileged ones by itself and logs a warning for each
  privileged one (`GUILD_MEMBERS`, `GUILD_PRESENCES`) it does not ask
  for.
- `rda_test::sim` oracles: `Trace::check_all` and `Sim::check_all` check
  that every interaction is answered exactly once, that no request is
  sent after `Sim::shutdown_complete`, that injected `429`s are waited
  out per route, and (with handlers reporting through `Sim::handled` and
  `Sim::filtered`) that no dispatch is lost and events of one key arrive
  in order. Each check is also available alone and returns an
  `OracleFailure` naming the trace entry; `OracleFailures` names the seed.
  `Sim::dispatch` records the ID of a dispatched interaction.
- `#[option(autocomplete = f, checks = false)]` and
  `CommandBuilder::autocomplete_unchecked`: let one option's completer
  skip the built-in checks (see the change below).
  `Command::autocomplete_checks_at` reports the choice for hand-written
  commands, `Args::autocomplete_unchecked` for option groups.
- `rda_cache`: a message cache, off by default. Turn it on with
  `CachePolicy::messages(Lru(n))` for the newest `n` messages per channel,
  or a `MessagePolicy` with a byte budget for all channels together
  (`max_bytes`, 64 MiB by default) and a `keep` predicate that exempts
  messages (for example pinned ones) from eviction. Messages follow
  `MESSAGE_CREATE`, `MESSAGE_UPDATE`, `MESSAGE_DELETE` and
  `MESSAGE_DELETE_BULK`; read them with `Cache::message` and
  `Cache::channel_messages` (newest first). A `CachedMessage` keeps its
  attachments without their expiring URLs.
- `rda_cache`: cached messages count their reactions (normal and super
  reactions, and whether the bot reacted) and poll votes from the
  reaction and poll vote events. Messages leave with their channel,
  thread or guild, and when their channel is hidden from the bot.
  `Cache::old_value` gives the cached message before a `MESSAGE_UPDATE`
  and the one a `MESSAGE_DELETE` removes (`OldValue::Message`).
- `rda_cache`: `Sweeper::Messages` compacts the per-channel message
  lists, dropping the IDs of messages the byte budget evicted and the
  lists of idle channels; `Cache::sweepers` includes it when messages are
  cached. `CacheStats` counts `messages`, their estimated
  `message_bytes` and `message_channels`.
- `JobCtx::interrupted`: the error a long job returns after saving a
  checkpoint when it is asked to stop. The job is put back without
  using up an attempt; `Ok(())` always completes it, also during a
  shutdown.

- `rda_test::sim`: a deterministic simulation harness. `Sim::new(seed)`
  bundles a `TestClock`, a seeded `SimRng`, a `MockDiscord` behind a
  transport that injects seeded latency, `429`s with `retry_after`, `5xx`
  responses and transport errors (`Faults`), dropped connections on the
  `FakeGateway` (`Sim::dispatch`) and a recorded `Trace`. `Sim::run`
  reports the seed of a failing scenario; `Sim::replay` checks a run
  against a recorded trace.

- Interactions are read in two stages: the strict core that routing
  needs, then the typed data, available as `Interaction::data`. A part
  of the data RDA cannot read no longer keeps the handler from running;
  it is kept unparsed and counted in `WorkerStats::parse_partial` (the
  new `interaction_parse_partial_total` metric). `TestBot::stats` shows
  the worker's counters in tests.
- `rda_model::interaction::InteractionData`: the typed `data` of an
  incoming interaction. `CommandData` with the option tree
  (`CommandDataOption`, `subcommand_path`, `leaf_options`, `focused`),
  `ComponentData` (custom ID, component type, select values, resolved
  objects) and `ModalSubmitData` with every submitted `ModalComponent`
  (text inputs, selects, file uploads, radio and checkbox groups,
  checkboxes, labels and rows). Parsing never fails: an option or
  component that cannot be read is kept as `Parsed::Unparsed`, and
  `unparsed_fields` counts what was skipped.
- `rda_model::interaction::ResolvedData`: the resolved objects of an
  incoming interaction (users, members, roles, channels, messages,
  attachments), read entry by entry. An entry RDA cannot read is kept as
  `Parsed::Unparsed` with the JSON Discord sent instead of failing the
  whole payload. `ResolvedMember` and `ResolvedChannel` describe the
  partial member and channel shapes Discord sends there.
- `rda::config::Config`: `Config::load()` merges `rda.toml`, environment
  variables and command-line arguments (`--dev-guild 123`), later layers
  winning. Typed access to the token (`RDA_TOKEN`, `RDA_TOKEN_FILE`,
  `DISCORD_TOKEN`, `token_file`, `--token-file`), the dev guild, the
  shards (`ShardRange`, `0..4/4`), the log filter and format. Unknown
  `RDA_*` variables, unknown keys and invalid values refuse to load with
  the file, line and column, variable or argument, and a suggestion for
  typos. `ConfigLoader` replaces the file, environment and arguments.
- Feature `config-file`: the `rda.toml` layer and the bot's own sections,
  read with `Config::section::<T>("music")`; keys ending in `_file` read
  their value from that file, for secrets.
- `ClientBuilder::config(Config)`: the client takes the dev guild and a
  fixed shard count from it, and re-reads it on `Reload` before the
  handlers run. `Client::config`, `Client::config_watch` and
  `State<ConfigWatch>` give the latest one; `SectionWatch` follows one
  section across reloads. The token and RDA's own settings stay fixed
  while the client runs; changing them logs a warning.
- `Telemetry::from_config`: the log format and filter of a `Config`.

- `App::toggleable(Toggle)` and `PluginToggles`: switch a plugin's
  commands and component clicks off (or on) per guild at run time, kept
  in the bot's store. New translatable text `rda-plugin-disabled`.

- Feature `persistent-views`: `rda::interaction::persistent`, Views whose
  components keep working after a restart. A `PersistentView` keeps its
  state in signed custom IDs with an expiry (in the store when it does
  not fit), is registered with `ClientBuilder::view::<T>()` /
  `Router::view::<T>()` and signed by `ClientBuilder::custom_id_signer`.
  `Ctx::reply_persistent_view`, `Ctx::persistent_views` and
  `PersistentViews::edit_message` (re-render by message ID). Expired
  clicks get the `rda-view-expired` note, altered IDs the new
  `rda-component-invalid` note; key rotation accepts the previous key.
- The cache keeps the application's entitlements from
  `ENTITLEMENT_CREATE/UPDATE/DELETE` (`Cache::entitlement`,
  `user_entitlements`, `guild_entitlements`, `entitlement_count`,
  `CacheStats::entitlements`), switchable with
  `CachePolicy::entitlements`. The new default sweeper
  `Sweeper::ExpiredEntitlements` drops ended ones.
- The cache can keep guild soundboard sounds
  (`CachePolicy::soundboard_sounds`, off by default) from `GUILD_CREATE`,
  the `GUILD_SOUNDBOARD_SOUND*` events and the `SOUNDBOARD_SOUNDS` reply:
  `GuildStructure::soundboard_sound` / `soundboard_sounds`,
  `CacheStats::soundboard_sounds`.
- The cache can keep auto moderation rules and integrations from their
  create, update and delete events (`CachePolicy::automod_rules`,
  `CachePolicy::integrations`, both off by default):
  `GuildStructure::automod_rule(s)`, `integration(s)`,
  `CacheStats::automod_rules` / `integrations`.
- The cache can keep member presences (`CachePolicy::presences`, off by
  default) from `GUILD_CREATE` and `PRESENCE_UPDATE`:
  `GuildCache::presence` / `presences`, `CacheStats::presences`. The new
  `Sweeper::OfflinePresences` drops presences of members who went
  offline. A presence update with a full user profile now refreshes the
  cached user; a partial one never erases cached fields.
- `Cache::sweepers()`: the default sweepers plus those of the resources
  the policy turned on. The client now runs this list.
- The cache can keep bans (`CachePolicy::bans`) and invites
  (`CachePolicy::invites`), both off by default, from their gateway
  events: `GuildCache::ban(s)`, `invite(s)`, `CacheStats::bans` /
  `invites`. Invites of a deleted channel are dropped with it, and the
  new `Sweeper::ExpiredInvites` drops expired ones.
- Filter sweepers `Sweeper::Emojis`, `Stickers` and `Bans`, set up with
  `CachePolicy::sweep_emojis`, `sweep_stickers` and `sweep_bans` (off by
  default), and the default `Sweeper::UnusedUsers`, which collects users
  no cached member references.
- The cache can keep thread member lists (`CachePolicy::thread_members`,
  off by default) from `THREAD_MEMBERS_UPDATE`:
  `GuildCache::thread_members` / `thread_member`, `CachedThreadMember`,
  `CacheStats::thread_members`. `Sweeper::ArchivedThreadMembers` drops
  the lists of archived threads.
- The cache can keep DM channels (`CachePolicy::dm_channels`, off by
  default), learned from the messages in them: `Cache::dm_channel`,
  `dm_channel_with`, `dm_channel_count`, `CachedDmChannel`,
  `CacheStats::dm_channels`. `Sweeper::IdleDmChannels` drops channels
  without a message for an hour.
- The cache keeps subscriptions to the application's SKUs from
  `SUBSCRIPTION_CREATE/UPDATE/DELETE` (`Cache::subscription`,
  `user_subscriptions`, `subscription_count`,
  `CacheStats::subscriptions`), switchable with
  `CachePolicy::subscriptions` (on by default).
  `Sweeper::ExpiredEntitlements` also drops inactive subscriptions whose
  last period is over.
- `rda::monetization`: `EntitlementExt` (`is_active(now)` with the same
  rule as the `requires_sku` gate, `is_test`, `is_guild_subscription`,
  `consume(&via)`), `ApplicationIdExt` (`entitlements` pager,
  `fetch_skus`, `create_test_entitlement`, `delete_test_entitlement`) and
  `Ctx::entitlements()`, the interaction's entitlements typed. Both traits
  are in the prelude.
- `rda::monetization::ConsumableLedger`: credits a consumable purchase
  exactly once per entitlement ID across gateway events, webhook events,
  interactions, REST listings, processes and restarts (records in the
  `Store`, claimed by compare-and-set), then consumes it on Discord.
  `redeem` reports what happened (`Redemption`); a purchase interrupted
  by a crash is finished by its next delivery, and a consumed
  entitlement the ledger never credited is not credited.
- `rda::monetization::EntitlementEvents`: one stream of entitlement
  changes from the gateway (`ClientBuilder::entitlement_events`) and
  webhook events (`WebhookEvents::entitlement_events`), delivered once
  per change. Changes are recognized by entitlement ID and state
  (`starts_at`, `ends_at`, `deleted`, `consumed`) kept in the `Store`;
  repeats and late, out-of-order changes are suppressed and counted
  (`rda_entitlement_duplicates_total`). A change whose handlers failed,
  or whose process stopped, stays undelivered, and reconciliation
  delivers it again.
- Entitlement reconciliation: `EntitlementEvents::reconcile` lists the
  application's entitlements that have not ended and delivers the changes
  no event reported (`EntitlementSource::Reconciliation`), retrying
  deliveries whose handlers failed and filling the client's cache.
  A client runs it hourly by default (`reconcile_every`,
  `no_reconciliation`); processes sharing a store take turns. Webhook and reconciled
  changes also update the cache. New metric name
  `rda_entitlement_reconciled_total`.
- SKU lock files: `rda_model::sku_lock` (`render` from Discord's SKU
  list, `parse`, `check`, `constant_name`), `rda::include_skus!` (a
  `SkuId` constant per locked SKU at compile time, compile errors for a
  missing or malformed file) and `rda::monetization::verify_skus`, which
  checks the lock against Discord's SKUs at start-up.
- `rda_model::monetization::{Sku, SkuKind, SkuFlags}` and
  `Http::list_skus`, the application's SKUs (an endpoint missing from
  Discord's OpenAPI description).
- `Http::entitlements(app)`: a lazy pager over the application's
  entitlements, oldest first, filtered by user, guild, SKUs and
  ended/deleted state, with resumable checkpoints.
- `Http::create_test_entitlement(app, sku, owner)` with a typed
  `EntitlementOwner::{Guild, User}`, and `Http::delete_test_entitlement`.
- `rda::store::Store` (one backend for key-value data, leases and queues,
  with a small decoded-value cache) and `ClientBuilder::store`.
- `rda::config::GuildConfig<T>`: per-guild settings of a `ConfigSection`
  type, as a command parameter or loaded directly, saved with a
  compare-and-set that retries on concurrent changes.
- `rda_model::json::{to_vec, from_slice}` for any serde type.
- Hybrid prefix commands: `#[command(prefix, aliases = [..])]` runs the
  same handler for the slash command and for messages such as
  `!roll 20`, reading its options from the text with `FromArg`
  (`#[option(rest)]` takes the rest; `min`/`max`/`min_length`/
  `max_length` are checked). `ClientBuilder::prefix` with `PrefixConfig`
  sets static and dynamic prefixes, the bot mention trigger, case
  sensitivity and `EphemeralFallback` (`Error`, `Dm`, `Public`). Messages
  from bots, webhooks and the system never invoke commands; `guild_only`,
  `default_permissions`, `user_permissions` (from the cache, failing
  closed), `bot_permissions` and `owners_only` are enforced; errors are
  answered as a reply. The client warns when prefixes are set without the
  Message Content intent.
- `Ctx::origin` returns `Origin::Interaction` or `Origin::Message`;
  `Ctx::command_name`. For message uses `reply` answers with a reply,
  `followup` posts in the channel, `defer` shows the typing indicator,
  and modals, Views and component waits fail with the new
  `ErrorKind::NeedsInteraction` (`Error::needs_interaction`, text key
  `rda-needs-interaction`, English and German).
- `HybridExtract` marks extractors that work for prefix commands
  (`State<T>`, `Http`, the cache); interaction-only extractors do not
  compile in a `prefix` command. `Command::prefix` / `call_prefix`,
  `PrefixSpec` and `prefix_arguments` for hand-written commands.
- `rda::jobs`: background jobs saved in the store. `#[rda::job]` turns an
  `async fn(JobCtx, Job<T>)` into a typed job; `Jobs::enqueue` saves one
  to run at once, `.after(delay)` or `.at(time)`, optionally deduplicated
  with `.unique(key)`; `Jobs::cancel` removes it. A `Worker` runs jobs
  with a concurrency limit, renews their claims while they run, retries
  failures and panics with exponential backoff and jitter up to a
  maximum number of attempts, and on shutdown lets running jobs finish
  before putting the rest back. `ClientBuilder::jobs` runs one with the
  client.

- Pagers `Http::guild_members`, `guild_bans`, `channel_messages` (newest
  first, or `.oldest_first()`) and `public_archived_threads` /
  `private_archived_threads`, with limits, page sizes and resumable
  checkpoints like the other pagers.
- Generated endpoints take ISO 8601 query parameters as `Timestamp`
  (`before` on the archived thread lists).
- Feature `http-mode`: `rda::http_mode::HttpBot` receives interactions on
  an Interactions Endpoint URL and routes them through the same `Router`
  and interaction worker as the gateway client. Requests are verified
  before parsing, `PING`s get a `PONG`, replays are refused, and the
  first answer (reply, defer, update, modal, with files as multipart) is
  the HTTP response body while later ones go over REST. Slow handlers
  are deferred in the body before Discord's three seconds.
  `HttpBotBuilder::webhook_events` serves webhook events on the same
  port. `InteractionResponse::to_body` encodes a callback as an HTTP
  body.

- Feature `webhook-events`: typed webhook events in
  `rda::webhook_events` (`ApplicationAuthorized`,
  `ApplicationDeauthorized`, `EntitlementCreate`/`Update`/`Delete`), read
  from the raw `WebhookEvent` with `FromWebhookEvent`.
  `WebhookEvents` receives them over HTTP on a built-in server: requests
  are verified (Ed25519 and a 15-second window, `401` otherwise), `PING`s
  and events are acknowledged with `204` at once, Discord's retries are
  recognized for 15 minutes, and handlers run in tasks of their own.
- Generated `Http` methods for endpoints whose body is one of several
  shapes: `update_channel`, `create_channel_invite`, `create_thread`,
  `create_auto_moderation_rule`, `update_auto_moderation_rule`,
  `create_guild_scheduled_event`, `update_guild_scheduled_event` and
  `execute_webhook`. Each takes a body enum in `rda_http::api` (such as
  `UpdateChannelRequest`) built from its variant with `From`.
- Generated `Http` methods for endpoints whose body is a list:
  `bulk_update_guild_roles` and `bulk_update_guild_channels` (positions),
  `bulk_set_application_commands`, `bulk_set_guild_application_commands`
  and `bulk_update_lobby_members`. They take a `Vec` of the entry type
  (`api::BulkUpdateGuildChannelsRequestItem` for channel positions).

- `#[command(requires_sku = ..)]` and `.requires_sku(..)` on command
  builders: users without an entitlement get a localized note with a
  premium button. `has_entitlement` checks a payload's entitlements,
  `ErrorKind::MissingSku` and `Error::missing_sku` carry the refusal, and
  TestBot invocations gain `.entitlement(sku)`.

- `#[component(defer = update | reply | off)]` (and on `#[modal]`):
  choose how a slow click is deferred; `Defer::Reply` defers with a new
  message even for components. `Component::settings` carries it.
- `Http::bulk_update_guild_roles` and `Http::bulk_update_guild_channels`
  reorder roles and channels in one request, with the entry types
  `RolePosition` and `ChannelPosition` in `rda_http::positions`.

- `GuildIdExt::set_role_position` and `ChannelIdExt::set_position` move
  a role or channel above or below another, to an index or by an
  offset. They send only the entries whose position changes, keep
  channels within their category and group (obfuscated channels
  included when read from the cache), and refuse locally a role move
  that would touch a role at or above the bot's highest role. The pure
  planners are `rda::helpers::positions::{plan_role_move,
  plan_channel_move}`.

- `ChannelIdExt::edit_overwrite(&via, target, |p| p.allow(..).deny(..)
  .inherit(..))` merges an edit into a role's or member's permission
  overwrite instead of replacing it, removes the overwrite when it ends
  up empty and sends nothing when it does not change. The merge itself
  is `rda::helpers::overwrites::OverwriteEdit`.

- `RoleColors` (in `rda_model::guild`) builds validated role colors:
  `solid`, `gradient` and the `HOLOGRAPHIC` preset, with
  `allowed_in(&features)` to check the guild's `ENHANCED_ROLE_COLORS`
  feature. It converts into the `colors` of role create and edit
  requests; `GuildRole::role_colors` reads a role's colors back.

- Duration helpers `days(n)` and `ms(n)` (next to `millis`, `secs`,
  `mins`, `hours`), also in the prelude.

- `Request::reject_on_ratelimit`: fail at once with
  `HttpError::RateLimited` instead of waiting or retrying a 429.

- `ClientBuilder::allowed_mentions` sets a bot-wide ping policy for
  messages that choose none themselves (`Reply::default_mentions`).

- `#[derive(Choice)]` makes integer or number options with
  `#[choice(integer)]` / `#[choice(number)]`; values come from
  discriminants or `#[choice(value = ..)]` and are checked at compile
  time.

- The remaining fixed texts are translatable, with German built in:
  `rda-handling-failed`, `rda-nothing-to-show`, `rda-not-yours` and
  `rda-view-expired`.

- `ClientBuilder::dev_mode(DevMode)`: a debug build syncing to the dev
  guild either leaves the global commands alone and warns that the
  guild shows them twice (`GuildOnly`, the default) or removes them
  (`ClearGlobal`, keeping an entry point command).
- `rda_http::paginate::Paginator`: the shared pagination engine (limit,
  page size, boundary de-duplication, end detection, far bound) with a
  resumable `Cursor` (text form `start`, `end`, `id:<n>`, `time:<RFC
  3339>`; serializes with serde as that string), `Key`, `Order` and
  `Bound`, which turns a `Timestamp` into the snowflake bounding
  everything created before or after it.
- `AnswerVoters`, `ReactionUsers` and `Pins` run on `Paginator` and gain
  `checkpoint()` (a `Cursor` after the last item given, `end` once the
  list is walked) and `resume(cursor)` to continue a walk after a
  restart or an error.
- `AuditLog` (from `GuildIdExt::audit_log`) runs on `Paginator` too: its
  `before`/`after` bounds accept a `Timestamp` as well as an entry ID,
  and it gains `checkpoint()`, `resume(cursor)` and `priority(..)`.
- `Client::request_members` sends a `MemberRequest` (opcode 8) on the
  guild's shard and collects its `GUILD_MEMBERS_CHUNK` answer into
  `rda::members::MemberChunks` (members, presences, `not_found`). The
  request is validated against the client's intents, gets a generated
  nonce when it has none, and times out after 10 s without a chunk or
  120 s in all. Full member list requests run once at a time per guild
  and at most every 30 s; a `RATE_LIMITED` answer ends the request with
  `ChunkError::RateLimited`.

- `ClientBuilder::presence` sets the presence (status and activities)
  every shard identifies with; `Client::set_presence` and
  `Client::set_shard_presence` change it while the client runs.
  `BotPresence`, `BotActivity` and `CommandError` are re-exported from
  `rda::client`.

- `rda_gateway::shard::command`: `BotPresence` and `BotActivity` (the
  presence a bot shows, opcode 3) and `MemberRequest` (opcode 8, with
  `validate` against Discord's limits and intent rules).
  `SessionConfig::presence` sets the presence IDENTIFY carries.
- `ShardHandle::set_presence` and `ShardHandle::request_members` send
  commands to a running shard through its outgoing limit (120 per
  60 s with heartbeat and identify slots reserved). Presence updates
  are a last-writer-wins slot paced to one per 15 s (burst 5) and
  become the presence of later identifies. New `CommandError`
  variants `SessionInactive`, `QueueFull` and `ShardStopped`.
- `rda-rt` feature `crypto` (native targets): `crypto::RequestVerifier`
  checks the Ed25519 signature (`X-Signature-Ed25519` over
  `X-Signature-Timestamp` and the raw body) on HTTP interactions and
  webhook events against the application's `PublicKey`, and rejects
  timestamps outside a window around the clock (15 s by default). Also
  `crypto::hmac_sha256` and `crypto::constant_time_eq`.

- `rda_rt::crypto::CustomIdSigner` (feature `crypto`): signs component
  custom IDs with HMAC-SHA256 truncated to 64 bits, bound to a
  caller-supplied context and optionally to an expiry with one-minute
  resolution. A signature adds 13 characters and an expiry 5 more, so
  bodies of up to 87 (82 with expiry) characters fit Discord's limit of
  100. A previous `SigningKey` keeps verifying until its retirement time
  during key rotation. Verification is constant-time and reports
  malformed IDs, unknown keys, bad signatures and expiry separately.
- `rda-store` storage capabilities: `Kv` (versioned values with
  compare-and-set and expiry), `LeaseStore` (expiring ownership with a
  monotonic fence token) and `QueueStore` (timed jobs, claims with a
  visibility timeout, heartbeats, checkpoints, unique keys and
  at-least-once recovery), with `StoreError`. `Memory` implements all
  three in process, and `rda_store::conformance` is the shared test
  suite every backend, including third-party ones, must pass.

- `rda_store::LocalStore` (`local` feature, not on wasm32): a
  persistent single-process backend in one redb file, implementing
  `Kv`, `LeaseStore` and `QueueStore`. Every operation is one
  transaction committed with fsync before it returns; the file is
  locked so only one process can use it; I/O runs on the runtime's
  blocking pool. It passes the conformance suite.

- Built-in middleware: `IgnoreBots` (skips events caused by other
  bots), `LogCommands` (one INFO line per command use with its duration
  and outcome) and `Timeout(Duration)` (stops slower commands with
  `ErrorKind::Timeout`).

- Lifecycle events `Shutdown` (once, at the start of a graceful
  shutdown) and `Reload` (`SIGHUP` under `Client::run` on Unix, or
  `Client::reload`).

- `ClientBuilder::build` reports plugins that depend on each other in a
  circle, naming the plugins along it.

- `owners_only` on commands and groups (`#[command(owners_only)]`,
  `CommandBuilder::owners_only`): only the application's owners (its
  accepted team members, or its owner, read at start-up; or
  `ClientBuilder::owners`) may use it. `Capabilities::owners`,
  `rda::interaction::command::Owners`, `Error::owners_only` (translated
  as `rda-owners-only`, German built in).
- `rda_model::utils::args`: a runtime-free reader for the arguments of
  text commands. `Args` splits text into arguments with ASCII and
  typographic quotes, backslash escapes and whole code spans, reports
  unclosed quotes, hands out the raw rest of the input and reads code
  blocks (`CodeBlock`, with the language). Input is capped at 4000 bytes
  and 64 arguments; `ArgError` names the failing argument and the reason.
- Typed argument reads: `Args::parse`, `optional`, `greedy` and
  `rest_as` through the `FromArg` trait, implemented for integers (with
  out-of-range errors), floats, `bool` (`yes`/`no`, `on`/`off`, ...),
  `String`, `Duration` (`1h30m`, `2 days`), user, channel and role IDs
  from mentions or raw IDs, other raw IDs, `Mention` and `CustomEmoji`
  (`<:name:id>`, `<a:name:id>`).
- Text command triggers: `find_trigger`, `strip_prefix` (longest
  matching prefix wins, empty prefixes are ignored) and `strip_mention`
  (`<@id>`/`<@!id>` of the bot at the start of the message, followed by
  whitespace), returning a `Trigger` that splits off the command name.
- `rda_http::oauth::OAuthHttp`: requests with a user's access token:
  `get_my_user`, `list_my_guilds`, `list_my_connections`,
  `get_my_oauth2_authorization` and the user's application role connection
  (get, update, delete). A missing scope fails locally with
  `HttpError::MissingScope`; a rejected token stops that client with
  `HttpError::Reauthorize` and leaves the bot token alone. Each token is
  rate limited on its own (`Major::Bearer`, `RouteKind::OAuth`) and does
  not count against the bot's global limit.

- Linked roles: `Http::update_application_role_connections_metadata`
  registers `RoleConnectionMetadata` records, and `RoleConnection` builds a
  user's values (`integer`, `boolean`, `datetime`); both are checked
  against Discord's limits (new `rda_model::limits::ROLE_CONNECTION_*`)
  before sending.

- `rda_http::oauth::OAuth`: the OAuth2 token endpoints: `exchange(&code)`
  (with `code_verifier`), `refresh`, `client_credentials`,
  `revoke_access_token` and `revoke_refresh_token`, for confidential
  clients (`client_secret`, sent with HTTP Basic authentication) and public
  clients (client ID plus PKCE). Each returns a `TokenGrant` with the
  `AccessToken` and `RefreshToken` secrets, the granted `ScopeSet` and the
  expiry; `TokenError` reads the OAuth2 error of a failed request.
  `rda_model::oauth::TokenResponse` models the endpoint's response.

- `rda_http::oauth::Redirect`: reads the query string Discord redirects to;
  `verify(state)` checks the `state` (in constant time), the RFC 9207
  issuer and Discord's error before returning the `AuthorizationCode`.

- `rda_http::oauth::CodeVerifier`: PKCE code verifiers made from random
  bytes the caller supplies (no built-in RNG), with their S256
  `challenge()`, and `AuthorizationUrl::pkce(&verifier)`.
  `state_from_random_bytes` makes a 128-bit `state`.

- `#[rda::test]`: an async test on a single-threaded runtime with a
  paused clock (feature `test-util`, enabled by `rda-test`; a clear
  compile error without it).

- Pagers `Http::pinned_messages` (`Pins`, newest pin first, by pin time)
  and `Http::reaction_users` (`ReactionUsers`, with the burst filter),
  with `ChannelIdExt::pinned_messages` and `MessageExt::reaction_users`.
- `end_poll` refuses a message without a poll, an ended poll and (when
  the cache knows the bot) another user's poll before sending.
  `PollEnded::{fetch_poll, voters, poll_link}`.
- `bulk_delete` deletes messages older than two weeks one at a time
  instead of failing the batch.

- Modal inputs `FileUpload`, `RadioGroup`, `CheckboxGroup` and
  `Checkbox` (with `ChoiceOption`), validated against Discord's limits,
  and `ModalCtx::{text, values, choice, checked, files}` to read any
  submitted input. `TestBot::submit_data` submits a modal with raw data.

- Components: `MediaGallery` / `MediaItem` (with the alt-text check) and
  `FileDisplay`; `Button::premium(sku)`; `custom_emoji(id, name,
  animated)` on buttons and select options, and `SelectOption::emoji`;
  `Select::default_values` (checked against the menu's kind and range)
  and `Select::channel_types`. Buttons check label and URL lengths.

- A running client detects system clock jumps and suspends with its
  default clock (shards resume, timers re-arm), and runs the cache's
  default sweepers every ten minutes; both stop with the client.

- `Error::user_t(msg::X)` and `bail!(msg::X)` / `ensure!(cond, msg::X)`
  with a typed message from `i18n!`: the user sees it in their language,
  falling back to the client's default locale.
- The "only works in a server" and "already running" texts are
  translatable (`rda-guild-only`, `rda-already-running`) and ship in
  German.
- `rda_model::format::isolate` wraps a user-chosen name in Unicode
  direction isolates, so right-to-left names cannot reorder a sentence.

- RDA's own texts (cooldown, missing permissions, generic errors) ship in
  German as well as English: users with the `de` locale see them in
  German when the client has no translation of its own.

- Feature `telemetry`: `rda::telemetry::init()` installs a log subscriber
  in one call (filter from `RUST_LOG`, format from `RDA_LOG_FORMAT`), and
  `init_with(Telemetry::json().filter(..))` sets them in code. Text,
  pretty and JSON lines; JSON includes the current span list.
- `App::on_error`: a plugin's own error handler, for the errors of its
  commands, components and modals, between their own handlers and the
  global one. `App::middleware` now limits command, component and
  outgoing middleware to the plugin's interactions; event middleware
  still apply to the whole bot.

- `#[command]` and `#[group]` take `on_error = path` (an
  `async fn(ErrorCtx) -> Result` for the command's or every subcommand's
  errors) and `middleware = path` (repeatable; an
  `async fn(Ctx, Next<point::Command>) -> Result` around its uses only).

- `CommandBuilder::on_error`, `CommandBuilder::middleware`,
  `GroupBuilder::on_error` and `GroupBuilder::middleware`: an error
  handler and command middleware for one built command or group.

- Scopes (`rda::interaction::scope::Scope`): an error handler and
  middleware that apply only to the interactions one command, group or
  plugin owns. Middleware run global → plugin → group → command, inside
  the global ones; errors go command → group → plugin → global → default
  presentation. `Router::scoped` registers routes inside a scope, and
  `Command::scope` / `Command::scopes_at` give a command's own.

- Error handlers form a chain: an error handler hands an error to the
  next one with `ErrorCtx::propagate` (or `ErrorCtx::into_error`), and
  the first one that returns `Ok` ends it. An error handler that panics
  or fails with an error of its own is logged and the original error goes
  on, so a bug in an error handler no longer leaves the user without an
  answer.

- Handler timeouts reach the error handler: a router handler that runs
  past its time limit is cancelled and its error, of the new kind
  `ErrorKind::Timeout { limit }`, goes to `on_error` like any other, so
  a bot can answer "this took too long" its own way. Error handlers get
  ten more seconds before the worker's final cutoff.
- Slash command options that name a Discord object read as the object:
  `#[command]` parameters (and `Options::get`) of type `User`, `Member`,
  `GuildRole`, `Mentionable` and `Attachment` come from the
  interaction's resolved data, with the matching option type, and
  `Option<T>` of each is an optional option. `Member` joins the user
  with their server membership; outside a server it is the user error
  "This only works in a server." (`None` as `Option<Member>`).
  `SlashOption::from_resolved` lets your own option types read the
  resolved data, and `OptionError` now has a kind that tells internal
  errors from errors shown to the user.

- Channel options: a `ResolvedChannel` parameter is a CHANNEL option
  read as the partial channel Discord sends (with the user's permissions
  in it), and `TextChannel`, `VoiceChannel`, `Thread` and `ForumChannel`
  offer only that kind of channel by setting `channel_types`
  themselves. `#[option(channel_types = [text, voice])]` sets the types
  explicitly.

- Attachment file types: `#[option(types = ["image", ".zip"])]` on an
  `Attachment` parameter sends Discord's `file_types` filter (groups
  `image`, `video`, `audio` or dot-prefixed extensions, checked at
  compile time) and rejects other files with a user error naming the
  allowed types, since Discord only filters by extension in its client.
  `CommandOption::file_types` and `resolved::check_file_types` do the
  same without the macro; `CommandSpec::validate` checks the values.

- `rda-test`: `Invocation::user_option`, `member_option`, `role_option`,
  `channel_option` and `attachment_option` add an option together with
  the object Discord would send in the resolved data;
  `Invocation::resolved` and `typed_option` cover any other case.

- RDA's own texts (cooldown, missing permissions, the generic error, an
  unknown or switched-off command) can be translated: with
  `ClientBuilder::locales`, a locale that defines the text's `rda-` key
  (listed in `rda::texts`) is used for users of that
  language; otherwise the built-in English is shown. `i18n!` makes no
  structs for `rda-` keys and `rda i18n check` does not report them as
  unknown.

- Tracing spans: every event handler runs in an `event.dispatch` span
  (`event`, `shard`) and every interaction handler in a `handler` span
  (`kind`, command `name`, `shard`, `guild`, `interaction`), so log lines
  from handlers carry that context; REST requests keep their
  `rest.request` span.

- Accessibility checks: before sending a reply, RDA logs a warning in
  debug builds for images without alt text and for button or select
  option labels made only of emoji.
  `ClientBuilder::strict_accessibility` (or
  `HttpBuilder::strict_accessibility`) refuses such messages instead;
  `Reply::accessibility_issues` lists the problems and
  `Reply::validate_for` runs every check as the send paths do. Each kind
  of undescribed image has its own `AccessibilityProblem` variant, so
  the advice names the fix: `ImageFileWithoutDescription` (attached
  image files), `EmbedImageWithoutAlt` and `EmbedThumbnailWithoutAlt`
  (embed images and thumbnails, fixed with `EmbedImage::alt`) and
  `MediaWithoutDescription` (thumbnail components and media gallery
  items); `AccessibilityProblem::is_missing_alt_text` groups them. Alt
  text that is empty or only whitespace counts as missing. File
  components are not checked: Discord gives them no description.

- Plugins: `Plugin` and `App` (both in the prelude) package a feature's
  commands, components, modals, event handlers, middleware, state and
  intents as one value, added with `ClientBuilder::plugin`. Closures
  taking `&mut App` are plugins too. `ClientBuilder::build` reports a
  plugin whose setup failed, two plugins with the same name and a
  missing `App::depends_on` dependency. Plugin intents are combined with
  the builder's and survive a later `ClientBuilder::intents`.

- `rda i18n check [DIR]`, the first command of the `rda` command-line
  tool (`rda-cli`): a CI report on Fluent translation folders. It reports
  parse errors with file and line, folders that are not Discord locales,
  a missing default locale, duplicate keys, keys and `$variables` the
  default locale does not have (errors), and keys missing from a
  translation (warnings; errors with `--strict`). Options: `--default`,
  `--strict` and `--format text|json`; exit code 0 when clean or with
  warnings only, 1 with errors, 2 for a usage error.

- Least-privilege invite links: `Permissions::from_commands(&commands)`
  (from the new `rda::ext::PermissionsExt`, in the prelude) returns the
  union of the commands' `bot_permissions`, groups and subcommands
  included, ready for `AuthorizationUrl::bot(..).permissions(..)`.
  `Router::bot_permissions` gives the same for registered commands, and
  `IntoCommands` gained a `bot_permissions` method with a default.

- `user_permissions` and `bot_permissions` keys on `#[command]` and
  `#[group]` (and the matching `CommandBuilder` / `GroupBuilder`
  methods): checked from the interaction's `member.permissions` and
  `app_permissions` before a command's checks, cooldown and concurrency
  limit. A missing permission is a `MissingPermissions` user error that
  names it ("I need the Manage Roles, Pin Messages permissions here to do
  that."). The user check is skipped outside servers, Administrator
  passes both, and a group's keys apply to its subcommands. The
  requirements live in `Command::permissions` / `permissions_at` as
  `RequiredPermissions`, not in the definition sent to Discord.
  New: `Error::missing_user_permissions`,
  `Error::missing_bot_permissions`, `Permissions::names` (readable
  permission names), and `Invocation::app_permissions` /
  `member_permissions` in `rda-test`.

- `OAuth2Scope::IdentifyPremium` (`identify.premium`), which Discord
  documents but its OpenAPI schema lacks.

- Mass prunes and bulk bans need confirmation: a prune or bulk ban that
  would remove more than 3 members and more than 20% of the guild fails
  with a user error and removes nobody unless `Prune::confirm` or
  `BulkBan::confirm` is called. `search_members` returns up to 25
  members when no limit is set (Discord alone returns one).

- `GuildIdExt::leave`, `fetch_owner` and `me` (the bot's own member).

- Polls: `rda_http::builders::poll::Poll` (also in the prelude) builds a
  poll with answers, answer emoji, a duration in whole hours and
  multiselect, attached with `Reply::poll`. Every documented limit
  (question, answer count and length, emoji name, 1 to 768 hours) is
  checked before sending, as is a poll in a Components V2 message.
  `MessageExt::end_poll` ends a poll early, and `MessageExt::poll_voters`
  (or `Http::answer_voters`) walks the voters of an answer lazily with
  the new `rda_http::paginate::AnswerVoters` pager (`next`, `collect`,
  `limit`, `after`, `page_size`, `priority`). Sending a poll through a
  context checks Send Polls when the preflight is on.
- `Reply::validate_edit`, which also rejects a poll, since Discord does
  not let a sent message get or change one; message edits, component
  updates and webhook message edits use it.

- Moderation helpers on `GuildIdExt`: `prune` (days 1 to 30,
  `include_roles`, `compute_prune_count`, `reason`) with a `dry_run`
  that only counts; `search_members` (up to 25 members, `limit` 1 to 1000); and
  `audit_log`, a pager over the audit log, newest first, filtered by
  `user`, `target` and `action` type, bounded by `before`, `after` and
  `limit`, read by entry (`next`) or by page (`next_page`). Settings
  out of range fail before anything is sent; the permission preflight
  checks prune (including guilds that require an administrator) and
  View Audit Log.
- Generated query setters for enum and comma-list parameters, such as
  `action_type` on `Http::list_guild_audit_log_entries` and
  `include_roles` on `Http::preview_prune_guild`.

- `GuildIdExt::unban`, and the generated `Http::unban_user_from_guild`
  and the external moderation metadata updates, which codegen used to
  skip because their body has no fields.

- Member moderation: `GuildIdExt::ban` (with `delete_messages` and
  `reason`), `kick`, `timeout` (at most 28 days) and `remove_timeout`,
  checked by the permission preflight when it is on.
- `Http::clock`, the clock the REST client was built with.

- `rda_http::oauth::AuthorizationUrl`: builds OAuth2 authorization URLs,
  such as bot invite links (`AuthorizationUrl::bot(app).permissions(..)
  .guild(..)`) and the first step of the authorization code grant
  (`AuthorizationUrl::code(app).scopes(..).redirect_uri(..).state(..)`),
  with `prompt`, `integration_type` and a PKCE code challenge. `build`
  rejects combinations Discord does not accept, such as `permissions`
  without the `bot` scope, with an `AuthorizationUrlError` that says how
  to fix them.

- `rda_http::webhook::WebhookHttp`: post through a webhook with only its
  URL, no bot token. `WebhookHttp::from_url(url)?.build(..)` (or
  `with_http` to share a bot's client) gives `send(..)` with `username`,
  `avatar_url`, `thread`, `thread_name` and `wait()` for the created
  message, plus `get_message`, `edit` and `delete`. The token is never
  sent as a header or shown in `Debug`, logs or errors; a bad URL fails
  with `InvalidWebhookUrl`, and after Discord reports the webhook deleted
  further requests fail with `HttpError::WebhookGone` without being sent.

- `rda::i18n!("locales")`: typed translation keys generated from the
  Fluent files at compile time, used as `ctx.t(msg::Rolled { user,
  number })`; `msg::locales()` builds the files into the binary. A key
  missing from the default locale is a compile error. `Ctx::t_key`
  takes a string key.

- Translations (`i18n` feature, Fluent): `rda::i18n::Locales` loads
  `locales/<discord-locale>/*.ftl`; `ClientBuilder::locales` fills in
  command names, descriptions and choice names from `cmd-...` keys, and
  `Ctx::t` answers in the user's language with a fallback chain.
  `Ctx::locale` and `Ctx::guild_locale` read the interaction's locales.
- `CommandSpec::localized(locales, lookup)` and `localization_key` for
  filling in command translations from any source.

- Opt-in permission preflight: with `ClientBuilder::preflight(true)`, the
  message helpers called through a handler context (send, delete, bulk
  delete, pin and unpin, react, clear reactions, crosspost, forward, start
  thread, suppress embeds) and `bulk_ban` first check the bot's permissions
  against the cache. When the bot is known to lack a permission, nothing is
  sent and the helper returns a `MissingPermissions` user error that says
  why, such as "Pin Messages missing in <#123>"; when the cache cannot tell,
  the request is sent. The preflight never grants permission.
- `rda::helpers::preflight` (`Preflighter`, `enforce`) and
  `Error::missing_permissions` for checking kick, ban, timeout, nickname and
  role actions, role hierarchy included, before a request.
- `rda_model::permissions::preflight`: pure checks (`check_channel`,
  `check_guild`, `check_member`, `check_role`) returning
  `Preflight::{Allowed, Denied(Denial), Unknown}`, covering the role
  hierarchy, the owner and administrator rules and the split
  CREATE_GUILD_EXPRESSIONS / CREATE_EVENTS permissions; `GuildView::role`,
  `RoleView`, `UnknownReason::likely_missing`.
- `Cache::preflight_channel`, `preflight_guild`, `preflight_member`,
  `preflight_role` and `Cache::guild_of_channel`.

- `rda-model`: CDN URL builder `cdn::CdnUrl` for every Discord image
  endpoint, applying each endpoint's allowed formats (`ImageFormat`: PNG,
  JPEG, WebP, GIF, AVIF, Lottie), animated WebP by default for animated
  images, `size()`, `format()` and `force_static()` (strict `try_size()` /
  `try_format()`). Model types get matching methods: `User::avatar_url()`,
  `display_avatar_url()`, `banner_url()`; `Guild::icon_url()`;
  `GuildMember::avatar_url(guild)`; `Emoji::url()`; `Sticker::url()`;
  `GuildRole::icon_url()` and more.
- `rda-model`: `cdn::SignedUrl` and `Attachment::signed_url()` read the
  expiry of signed attachment URLs (`expires_at()`, `is_expired(now)`,
  `unsigned_url()`).
- `rda-model`: snowflake helpers `Id::max_from_created_at`, `worker_id`,
  `process_id` and `increment`, plus `GuildId::shard_id`.

- `PollEnded` event: comes once when a poll has ended and its votes are
  counted, with the poll message, the question, the vote totals and the
  winning answer (`PollWinner`, `None` for a tie).

- `Request::reason(text)` on every endpoint sends an audit log reason
  (`X-Audit-Log-Reason`, URL-encoded, at most 512 characters).
- `GuildIdExt::bulk_ban(&ctx, users)` bans users with Discord's bulk
  endpoint, 200 per request, with `.delete_messages(period)` and
  `.reason(..)`, and returns a `BulkOutcome { ok, failed }`; users Discord
  could not ban are listed in `failed` instead of failing the call.

- `CommandSync::force()` always sends the bulk overwrite of commands,
  skipping the empty-list and mass-delete guards (IDs and the entry point
  carry-over are kept).
- `ClientBuilder::clear_commands_if_none()` lets a client without commands
  remove the registered ones at start-up. Without it, a client with no
  commands no longer syncs at all, so the commands registered with Discord
  stay untouched (start-up used to fail when the application had commands).
- `Client::run_with_http(http, signal)` runs a client over a REST client you
  built (custom transport, proxy base URL, recording).
- `Request::with_headers()` and `rda_http::client::Response<T>` return the
  HTTP status and response headers with the typed body, on every endpoint.
- `Client::reconnect_shard(shard, Reconnect::Resume | Reconnect::Identify)`
  and `rda_gateway::shard::control` (`ShardHandle::reconnect`) force a shard
  to reconnect, resuming or with a new session.
- `EventParseError` event and `Client::parse_failures()`: gateway events that
  failed to parse are delivered to handlers and streams, and counted.

- Outgoing middleware also run for messages sent or edited through a handler
  context: `ChannelIdExt::send`, `UserIdExt::send`, `MessageExt::edit` and
  `MessageCreate::reply`; a middleware error stops the message. Raw `Http`
  calls, and helpers called with `Http` instead of a context, bypass them.
  `middleware::OutgoingKind` and `Next::kind()` tell an interaction response,
  an interaction update, a channel message and an edit apart.
  `AsHttp::outgoing_middleware()` (defaults to `None`); `middleware::Chain` is
  now a public opaque type.

- Typed command mentions: `ctx.mention_command(roll)` gives `</roll:ID>` and
  `ctx.mention_subcommand(tag, "add")` gives `</tag add:ID>`, using the IDs
  the client learned from its command sync (`rda::interaction::mention::
  CommandIds`, also available as `Client::command_ids`).

- Logging through `tracing`: gateway connections, reconnects and fatal
  closes; unexpected rate limits, Cloudflare bans and invalid tokens; every
  REST request runs in a `rest.request` span named by its route; handler
  errors (DEBUG for expected conditions, INFO for user errors, WARN
  otherwise, with the reference the user sees); start-up capability
  warnings, command sync and shutdown; the clock skew warning; the automatic
  defer; events that fail to parse (WARN once per event, then DEBUG). Repeated
  conditions are logged once at the higher level. Install a subscriber (for
  example `tracing-subscriber`) to see them; see the deploying guide.

- rda-http: identical `GET` requests in flight at the same time are sent to
  Discord once, and every caller receives the same response or error. The
  shared request keeps running if the caller that started it is dropped;
  requests with a body and other methods are never shared. Disable with
  `HttpBuilder::coalesce_gets(false)`. `HttpError` and `TransportError`
  implement `Clone`.
- rda-gateway: `ParsePool` parses frames of 256 KiB and more (such as the
  `GUILD_CREATE` of a large guild) on 2 to 4 dedicated threads; hand it to
  the processing task with `Stages::parse_pool`. Events are still applied
  to the cache and dispatched in the order the shard received them.
  `ParsePool::stats` reports how long large payloads waited for a thread.
  `Client::run` uses a pool automatically.
- The automatic defer now accounts for the time an interaction spent before
  it arrived. RDA estimates how far the local clock is from Discord's from
  the IDs of live messages and interactions; while the estimate is within
  2 s, an interaction that was already old on arrival is deferred earlier
  (2.5 s minus its age, at least 50 ms). Otherwise the plain 2.5 s rule
  applies; interactions are never dropped. `Client::clock_skew()` exposes
  the estimate. New: `rda_base::skew`, `rda::skew::ClockSkewTracker`,
  `WorkerConfig::clock_skew`, `InteractionTarget::age_at_receipt`,
  `rda::interaction::auto_defer_after` and `MIN_AUTO_DEFER_AFTER`.

- Command lock files: `rda_model::command_lock::{render, compare}` turn the
  commands into a stable lock text and classify changes (breaking for
  users, additions, settings, cosmetic); `rda_test::commands::
  assert_commands_lock` fails a test while `commands.lock` is out of date
  and rewrites it with `RDA_UPDATE_COMMANDS_LOCK=1`.

- Entry point commands for apps with an Activity: `#[command(entry_point)]`,
  `CommandSpec::entry_point` and `CommandBuilder::entry_point` (with
  `CommandSpec::handler` to let Discord launch the Activity), answered with
  `ctx.launch_activity()`. At most one per app; synced only globally (a
  development guild skips it). `TestBot::entry_point` drives one in tests.

- Fixed: event streams and waits (`client.events`, `wait_for`, collectors)
  never received `UnknownEvent`, `ChannelHidden` or `ChannelRevealed`;
  they only looked at parsed dispatches.

- `Client::capabilities()` returns what the application is set up for
  (privileged intents, interactions endpoint, user installs, event webhook
  status), as read when the client started.

- Contributor documents: contributions are accepted under the project's
  license (MIT OR Apache-2.0); governance, name use and code of conduct
  policies, and a pull request template. Community documents now live in `.github/`.
- `THIRD-PARTY-NOTICES.md` in the crates with generated code, carrying the
  MIT notice of Discord's OpenAPI specification they are derived from.
- `cargo xtask publish-check` also verifies that every published crate ships
  the license files (and the notice, for generated code) identical to the
  workspace root.

- Release tooling: `cargo xtask publish-check` verifies offline that the
  published crates are ready for crates.io (metadata, lockstep pins,
  published-only dependencies) and prints the publish order; CI runs a
  packaging dry run and informational semver checks; a manual-only
  release workflow (release-plz, crates.io Trusted Publishing) and
  `docs/release-checklist.md`.
- All crates are at version 0.1.0. `rda-base`, `rda-macros`, `rda-model`,
  `rda-rt`, `rda-store`, `rda-cache`, `rda-http`, `rda-gateway`, `rda` and
  `rda-test` carry crates.io and docs.rs metadata and ship their license
  files; the other crates stay unpublished until they get content.

- rda-test: `TestBot` clicks on View components (`v:` custom IDs) now
  complete instead of hanging; `MockDiscord::wait_for_calls(count)` waits
  for requests.

- `MessageExt::forward` forwards a message to another channel;
  `MessageReferenceType::Forward` is now known. Forwarding a message the
  bot cannot read (Discord error 160014) gives a user error that says why.
- `Reply::clear_components` and `Reply::clear_embeds` remove every
  component or embed from a message on edit or update.
- Interaction responses (`reply`, `followup`, `update`, including filling
  a deferred response) send files attached with `Reply::file`;
  `Request::callback_files` for raw initial responses.
- rda-test: `Response` reads multipart bodies and lists sent files in
  `files`.

- Wait for clicks from a handler: `ctx.wait_for_component(source)` (one
  click, `None` on timeout) and `ctx.collect_components(source)` (several,
  `.await` or `.stream()`), on a sent message or a custom ID, with
  `only_invoker`, `user`, `filter`, `timeout`, `max` and `idle`. Clicks
  come back as `ComponentCtx`. Waits run on the client's clock and end
  when the client stops.
- Views work with `Client`: `ctx.reply_view(view)`, `ctx.open_view(view)`
  and `ctx.views()`. View actions see the handler's shared state.
- `rda-gateway`: `EndReason::Idle` and `Registry::clock`.

- `ClientBuilder::listen::<E>()` adds the intents an event needs when it
  is read through `client.events::<E>()` or waits instead of a handler.

- `ClientBuilder::allow_command_mass_delete()` lets the startup sync
  remove most commands on purpose; debug builds read the dev guild from
  `RDA_DEV_GUILD` when `dev_guild` is not set; `Http::clear_commands`
  removes every command of a guild (or the global ones), for example
  leftovers in a development guild.

- `Client::run` now also shuts down gracefully on SIGTERM on Unix, so
  bots stopped by systemd, Docker or Kubernetes drain their work.

- `rda::metrics` (from `rda-base`): stable names for the metrics RDA
  reports, with their label names and a `CATALOG`; renaming one is a
  breaking change.
- `Client::health()`: the client's health state (starting, ready,
  degraded, draining, stopped, fatal), each shard's readiness, and
  liveness/readiness answers.
- `ClientBuilder::health_server(address)`: an opt-in HTTP server
  answering `/healthz` and `/readyz` for orchestrator probes, with a
  detailed body only on loopback; `Client::health_address()` reports
  where it listens.

- Context-menu commands take their target as a `Target<User>` or
  `Target<Message>` parameter; `Ctx::target_id()` gives the target's ID.
  `TestBot::user_menu` and `TestBot::message_menu` drive them in tests.
  The prelude now has `Target`, `User` and `Message`.
- `RawValue::into_typed` converts raw JSON into a model type.

- `rda` features `compress-zlib` (default) and `compress-zstd`: gateway
  traffic is now compressed by default when using `rda`.
- The prelude now includes `bail!`, `ensure!` and `Selected`.

- Middleware: `ClientBuilder::middleware` / `Router::middleware` take code
  that runs around every gateway event (`middleware::event`), slash or
  context-menu command (`middleware::command`), routed component click
  (`middleware::component`) or interaction reply (`middleware::outgoing`),
  in registration order. A middleware can stop a call (its error reaches
  the user like a handler's), and an outgoing middleware can change or
  block replies. Implement `middleware::Middleware<point::…>` for
  middleware with configuration.
- Examples `hello`, `slash_options`, `buttons_poll`, `modal_feedback`,
  `autocomplete`, `groups_tags`, `context_menu` and `welcome_events`.
- A user guide in `docs/guide`: getting started, commands, components and
  modals, events, deploying, and a compatibility page.
- `SECURITY.md` with the supported versions and how to report a
  vulnerability privately.

- `message.start_thread(.., name)`, `message.suppress_embeds(.., bool)`,
  and `format::message_link` / `format::channel_link`.

- `format::split_message(text, limit)` splits long text into messages,
  cutting at line breaks or spaces and closing and reopening code blocks
  so each chunk renders on its own.

- `Reply::ping(user_id.mention())` lets a message ping exactly the given
  users and roles while everyone else stays unpinged; `Mention::user()`,
  `role()` and `channel()` tell what a mention points at.

- Message helpers: `message.pin(..)`, `unpin`, `crosspost`, `unreact`,
  `clear_reactions(.., None | Some(emoji))`, and
  `channel_id.bulk_delete(.., ids)`, which drops repeated IDs, deletes a
  single message on its own and larger sets 100 at a time.

- Message formatting helpers in `rda_model::format`: typed mentions
  (`user_id.mention()`, `role_id.mention()`, `channel_id.mention()`),
  `command_mention`, `custom_emoji`, timestamps
  (`timestamp.format(TimestampStyle::Relative)` → `<t:secs:R>`), markdown
  (`bold`, `italic`, `underline`, `strikethrough`, `spoiler`, `code`,
  `code_block`, `quote`, `heading`, `subtext`, `hyperlink`) and
  `escape_markdown` / `escape_mentions`.

- File uploads: `Upload::bytes(name, data)` / `Upload::path(path)` with
  `.description(..)` and `.spoiler()`, attached with `Reply::file(..)`.
  Channel messages (`channel_id.send`, `msg.reply`, `message.edit`) send
  them as `multipart/form-data`; `Request::files(..)` does the same for
  any message endpoint. Count and size limits are checked before sending.

- Message helpers: `message.react("👍")` and `message.delete()` on a
  received `MessageCreate`; `MessageExt` (in the prelude) adds
  `edit(&ctx, ..)`, `delete(&ctx)` and `react(&ctx, ..)` to any `Message`,
  such as one `channel_id.send` returned. `Reply` converts into a message
  edit body.

- Update events now carry `old` from the cache: `GuildUpdate`,
  `ChannelUpdate` (the cached guild channel), `ThreadUpdate`,
  `StageInstanceUpdate` and `GuildScheduledEventUpdate`.
- Changed: `ChannelUpdate::old` is now `Option<Arc<GuildChannel>>`, the
  type the cache keeps.

- With the `cache` feature, the gateway pipeline reads the value an
  update event replaces just before applying it and hands it on in
  `Envelope::old`.

- `Cache::old_value(event, at)` returns the cached value an update event
  will replace (`OldValue`: guild, channel, thread, stage instance,
  scheduled event), as the cache's own `Arc`.

- The `basic` example now uses the prelude and shows `msg.reply`
  (`!ping`) and waiting for the user's answer (`/guess`). The prelude
  also exports the `Modal` derive.

- `collect(..).stream()?` reads collected events one at a time with
  `next().await`, under the same max, timeout and idle limits.

- `channel_id.send(&ctx, "..")` and `user_id.send(&ctx, "..")` (a DM)
  from `rda::ext` (in the prelude), taking any handler context or `Http`.
  `Ctx::http()` and an `Http` command parameter give the REST client
  directly.

- `rda::prelude`: `use rda::prelude::*;` brings the client, contexts,
  extractors, macros, event types, common IDs, message builders, duration
  helpers and errors into scope.

- `ClientBuilder::commands`, `components` and `modals` take tuples of up
  to 64 items (was 32); tuples also nest.

- Collecting events: `ctx.collect(|m: &MessageCreate| ..).max(10)
  .idle(secs(30)).timeout(mins(2)).await?` gathers every matching event
  until the first limit, from event handlers and commands.

- `UnknownEvent`: a handler for dispatches this version does not know
  (newer Discord events), with their name and raw JSON.
- Changed: `ClientBuilder::on_event_error` now passes the event's Discord
  name (`&str`, such as `MESSAGE_CREATE`) instead of an `EventKind`, so
  errors from unknown and cache events can be reported too.

- `message.reply("Pong!").await?` on a received `MessageCreate`: replies
  in the message's channel without pinging its author (add
  `.ping_reply()` to ping). `Reply::into_message` builds the body for
  `Http::create_message`, and `Http::downgrade` gives a `WeakHttp` that
  does not keep the client alive.

- `ChannelHidden` and `ChannelRevealed` events (with the `cache`
  feature): when a permission change hides a channel from the bot or
  shows it again, handlers get these instead of a `ChannelUpdate` whose
  fields would all look changed.

- The gateway `Client` now fills an in-memory cache (on by default with
  the `cache` feature): set what it keeps with
  `ClientBuilder::cache(CachePolicy)`, turn it off with `without_cache()`,
  read it with `client.cache()` or by taking an `Arc<Cache>` parameter in
  commands and event handlers. `rda::cache` re-exports the cache crate.

- Waiting for an event: `ctx.wait_for(|m: &MessageCreate| m.author.id == user)
  .timeout(mins(1)).await?` gives `Some(event)` or `None` after the
  timeout, from event handlers (`EventCtx`) and from commands (`Ctx`).
  Waits see events before handlers do, so waiting for the next message
  of the handler's own channel does not deadlock.

- Event streams: `client.events::<MessageCreate>()` gives an
  `EventStream` to read with `while let Some(message) = stream.next().await`,
  instead of a handler. It holds up to 256 events (counting what it
  drops while full) and ends when the client stops.

- Groups without macros: `GroupBuilder::new("tag", "..").subcommand(add)
  .subcommand(config).build()` makes a `BuiltGroup` from any commands
  (built or from the macros), with `check`, `cooldown`, `concurrency`,
  `defer` and `ephemeral` inherited by the subcommands.

- `CommandBuilder` gained `check(..)`, `concurrency(..)` and
  `autocomplete(option, completer)`, matching the `check`,
  `concurrency` and `autocomplete` keys of `#[command]`.

- Components and modals without macros:
  `ComponentBuilder::new("vote:").handler(async |ctx: ComponentCtx, ..| ..)`
  (or `ctx: ModalCtx` for a modal) gives a `BuiltComponent` to register
  with `components(..)` / `modals(..)`. Builder handlers now take any
  context type (`Ctx`, `ComponentCtx`, `ModalCtx`) first.

- Prefilled modals: `ctx.modal::<Feedback>().prefill(previous)` opens
  the form with the values of `previous`; `Modal::prefilled(&self, id)`
  (generated by `#[derive(Modal)]`) does the same for `show_modal`.

- Concurrency limits: `rda::interaction::concurrency::Concurrency`
  (`per_user`, `per_member`, `per_channel`, `per_guild`, `global`,
  `.queue()`) and the `concurrency = per_guild(1)` key of `#[command]`
  and `#[group]`. A use over the limit gets "This is already running
  here."; with `.queue()` it waits. `Ctx::acquire` for limits used by
  hand.

- Check combinators: `check = any(is_owner, all(in_guild, is_moderator))`.
  `all` needs every check and shows the first rejection; `any` needs one
  and shows the last branch's rejection.

- `rda::event` now has a type for every gateway dispatch except
  `INTERACTION_CREATE` (handled by commands and components): bans, roles,
  invites, threads, polls, presences, stage instances, scheduled events,
  auto moderation, entitlements, soundboard, voice channel status and
  more. Changes of stored entities (`ThreadUpdate`, `UserUpdate`,
  `StageInstanceUpdate`, ...) have the `{ old, new }` shape.

- Event handlers take up to six values after the event:
  `EventCtx`, `State<T>`, `Http`, or your own `FromEventCtx` type, e.g.
  `.on(async |member: GuildMemberAdd, State(config): State<Config>| ..)`.

- `Ctx::modal::<M>()` opens a `#[derive(Modal)]` form and awaits the
  submission: `let (form, ctx) = ctx.modal::<Feedback>().timeout(mins(5)).await?;`
  (default 10 minutes, at most 15). A modal the user closes ends in the
  new `ErrorKind::TimedOut`, which shows nothing to the user. `Client`
  now runs with the collector registry, so collectors and awaited modals
  work there.
- `rda-test`: `Invocation::deliver()` sends an interaction without
  waiting for a handler (for submissions and clicks a handler awaits).

- Commands without macros: `rda::interaction::builder::CommandBuilder`
  (`slash`, `user_menu`, `message_menu`, `from_spec`, `option`, `defer`,
  `ephemeral`, `cooldown`) and `.handler(async |ctx: Ctx, ..| ..)` with
  up to four extractors, giving a `BuiltCommand` that registers like a
  `#[command]`. `Ctx::option::<T>(name)` reads an option by name.
- New example `basic_without_macros`, the macro-free twin of `basic`.

- Event handlers: `ClientBuilder::on(handler)` takes an async function or
  closure whose first parameter is an event type from `rda::event`
  (`Ready`, `MessageCreate`, `MessageUpdate`, `MessageDelete`,
  `ReactionAdd`, `ReactionRemove`, `GuildCreate`, `GuildUpdate`,
  `GuildDelete`, `GuildMemberAdd`, `GuildMemberRemove`,
  `GuildMemberUpdate`, `ChannelCreate`, `ChannelUpdate`, `ChannelDelete`,
  `ThreadCreate`, `TypingStart`, `VoiceStateUpdate`, `AnyEvent`),
  optionally followed by an `EventCtx` (REST client, shared state). The
  handlers' intents are added to the client's; they run on the keyed
  executor (in order per channel/guild/member). The bot's own messages
  are skipped unless `include_own_messages()`; `on_event_error` sees
  handler errors.

- Cooldowns: `rda::interaction::cooldown::Cooldown` (GCRA; `per_user`,
  `per_member`, `per_channel`, `per_guild`, `global`, `.uses(n)` for n
  uses per period) and the `cooldown = ..` key of `#[command]` and
  `#[group]`. An early use is a user error of the new kind
  `ErrorKind::Cooldown { remaining }` ("Slow down! You can use this again
  in N seconds."). `Ctx::check_cooldown` for cooldowns used by hand.

- `#[command]` / `#[group]` keys `defer = off | auto | ephemeral` and
  `ephemeral`: per-command automatic defer and ephemeral-by-default
  answers; a group's settings are inherited by its subcommands.
  `Command::settings` / `settings_at`, `ResponseSettings`, `Defer`,
  `InteractionHandler::settings`, `Responder::set_ephemeral_by_default`.

- `rda` re-exports `rda::model` (the `rda-model` crate) and
  `rda::builders` (message, component and modal builders), so a bot
  needs only the `rda` dependency.
- New example `basic` (`cargo run -p rda-examples --example basic`):
  slash commands with options and a choice, a subcommand group, routed
  buttons, a typed modal and shared state, run by `Client::builder`.

- `rda-model`: `Token::from_env()` reads the bot token from `RDA_TOKEN`,
  the file named by `RDA_TOKEN_FILE`, or `DISCORD_TOKEN` (first set
  wins); `Token::from_env_var(name)` for another variable. Errors name
  the variable, never the value.

- `rda`: `Client` and `ClientBuilder` (`rda::client`):
  `Client::builder(token).commands((ping, roll)).components((vote,))
  .modals((feedback_sent,)).state(db).dev_guild(guild).run().await`.
  `build()` reports every setup problem at once (invalid command
  definitions, duplicate names, too many commands, overlapping component
  or modal prefixes). `run()` checks privileged intents against the
  developer portal, syncs the commands (to the dev guild in debug builds),
  runs the recommended shards, answers interactions and shuts down on
  Ctrl-C or `Client::shutdown`.

- `rda`: `check = path` on `#[command]` and `#[group]`: an
  `async fn(Ctx) -> rda::Result` that must pass before the handler runs
  (repeatable; all must pass). A failing check's user error is shown to
  the user. Group checks run before every subcommand's own, nested
  groups included.
- `rda-test`: `Invocation::user` now also works after `guild`.

- `rda`: `#[command]` and `#[group]` accept `default_permissions =
  BAN_MEMBERS | KICK_MEMBERS` (or `admins_only`), `contexts = [guild,
  bot_dm, private_channel]` and `install = [guild, user]`.

- `rda`: typed modals. `#[derive(rda::Modal)]` with
  `#[modal(title = "..")]` turns a struct into a form: `String` fields are
  required text inputs, `Option<String>` optional ones, configured with
  `#[input(label, description, placeholder, paragraph, min_length,
  max_length)]` and checked against Discord's limits when compiled.
  `MyModal::form(id)` builds it and `Ctx::show_modal` opens it.
- `rda`: `#[rda::modal("feedback:{ticket}")]` routes submissions like
  `#[component]` routes clicks, with the parsed form as a parameter;
  `ModalCtx` (`form`, `update`, `custom_id`; derefs to `Ctx`) and
  `Router::register_modal`.

- `rda`: **breaking:** autocomplete completers now take an
  `AutocompleteCtx` instead of `&Interaction`:
  `async fn(ctx: AutocompleteCtx, typed: String) -> impl IntoSuggestions`.
  `AutocompleteCtx` gives `focused()`, `option::<T>(name)` (a sibling
  option's partial value), `options()`, `user_id`, `guild_id`,
  `channel_id` and `state`; it cannot reply, as the return value is the
  answer. `Args::complete` takes it too.

- `rda`: `Selected<T>` extractor and `ComponentCtx::values::<T>()` read
  the values chosen in a select menu: option values parsed into a
  `#[derive(Choice)]` enum or `String`, or IDs for user, role,
  mentionable and channel selects.
- `rda`: extractor parameters can destructure, as in
  `State(db): State<Db>` or `Selected(roles): Selected<RoleId>`, in
  `#[command]` and `#[component]`; `State`'s field is now public.
- `rda`: `#[derive(Choice)]` also generates `FromStr` and
  `choice_value()`.
- `rda-test`: `TestBot::select`.

- `rda-http`: **breaking:** `Button::primary/secondary/success/danger`
  now take the label first and the custom ID second
  (`Button::primary("Yes", vote::id(7, 1))`), and `Button::link` takes
  the label first and the URL second, so a button reads the way it
  looks.

- `rda`: `#[rda::component("vote:{poll}:{choice}")]` makes an `async fn` a
  component handler routed by its custom ID, also after a restart. The
  placeholders are parsed into the parameters of the same name; other
  parameters are extractors. The generated `vote::id(poll, choice)`
  builds the custom ID (`ComponentId`) for buttons and selects. A
  template whose longest ID can exceed 100 characters does not compile;
  a `String` placeholder needs `unbounded` and must come last.
- `rda`: `ComponentCtx` (`update`, `defer_update`, `custom_id`,
  `message_id`; derefs to `Ctx`), `IdSegment` for placeholder types,
  `Router::register_component`.

- `rda`: `Ctx`, the context a command runs with (`rda::interaction::ctx`):
  `reply`, `followup`, `defer`, `defer_ephemeral`, `user_id`, `guild_id`
  (a user error "This only works in a server." outside a guild),
  `channel_id`, `options` and `state`. A `#[command]` takes `Ctx` or
  `Interaction` as its first parameter.
- `rda`: extractors: command parameters filled from the context, which
  add no option. `State<T>` reads a shared value provided with
  `Router::state(value)`; implement `Extract` for your own; `Option<E>`
  makes any extractor optional.
- `rda`: `Interaction` is now `Clone` (clones share the responder) and
  has `Interaction::state`.

- `rda`: `#[rda::group(subcommands(..))]` on a unit struct makes a slash
  command out of `#[command]` subcommands and nested groups (two levels,
  as Discord allows). Only the top group is registered; uses and
  autocomplete requests are routed down the subcommand path. New
  `Command::call_at` and `Command::autocomplete_at` carry the depth.
- `rda-model`: `CommandSpec::into_option` turns a command into a
  subcommand or subcommand group option.
- `rda-test`: `TestBot::subcommand` and `TestBot::autocomplete_subcommand`.

- `rda`: `#[derive(rda::Args)]`: a struct with named fields becomes a group
  of options; as a `#[command]` parameter its fields are flattened into
  the command's options. Fields take the same keys as command parameters
  (including `autocomplete`) and their doc comments as descriptions. A
  parameter type that is neither an option nor an `Args` struct gets a
  clear compile error pointing at the type.
- `rda-model`: `CommandSpec::options`.

- `rda`: autocomplete. `#[option(autocomplete = city_names)]` names an
  `async fn(&Interaction, String) -> impl IntoSuggestions` that gets what
  the user typed; the router answers autocomplete requests of registered
  commands with its suggestions (at most 25, names cut to 100
  characters). New `interaction::autocomplete` (`Suggestion`,
  `IntoSuggestions`, `suggest`), `Options::focused` and `Options::partial`
  (lenient reads of half-typed sibling options), and
  `Command::autocomplete`, which defaults to no suggestions.
- `rda-test`: `TestBot::autocomplete`, `Invocation::focused` and
  `TestOutcome::suggestions`.

- `rda`: `#[derive(rda::Choice)]` for fieldless enums: a string option
  with one predefined choice per variant. The display name is the variant
  name or `#[choice(name = "..")]`; the value is a stable snake_case
  string or `#[choice(value = "..")]`, so reordering variants keeps
  registered choices valid. Limits are checked at compile time. Adds
  `choice_name()`.
- `rda`: `Option<T>` options keep `T`'s full definition (choices, ranges),
  and the narrow integer types register their value range.
- `rda-model`: `CommandOption::optional`.

- `rda`: the `#[rda::command]` attribute. An async function whose first
  parameter is the `Interaction` and whose other parameters are options
  becomes a command: a unit struct named like the function, implementing
  `Command`, registered with `router.register(roll)`. The function body
  is kept unchanged as `roll::run`. The description comes from the doc
  comment; keys `name`, `desc`, `user_menu`, `message_menu`, `guild_only`,
  `nsfw`, `crate`; option keys `name`, `desc`, `min`, `max`, `min_length`,
  `max_length`. Names, descriptions, option counts and option order are
  checked at compile time, with all errors reported together.
- `rda`: `SlashOption` for `i8`, `i16`, `i32`, `u8`, `u16`, `u32` and `u64`.

- `rda`: commands as types (`interaction::command`): the `Command` trait
  (definition and handler together), `SlashOption` for typed options
  (`String`, `i64`, `f64`, `bool`, user/channel/role/mentionable/attachment
  IDs and `Option<T>`), and `Options`, which reads them with subcommands
  unwrapped. `Router::register` routes a `Command` and collects its
  definition in `Router::specs` for command sync.

- `rda`: capability discovery (`capabilities`): `capabilities(&http)` reads
  the bot's application and reports privileged intent approvals, whether
  an interactions endpoint URL is set, webhook events, user install,
  Activity and server count. `Capabilities::warnings(intents)` explains
  mismatches (an intent that would close the gateway with 4014,
  interactions going to an endpoint URL) with what to change.

- `rda-test`: a minimal `TestBot` (`bot` module): runs a `Router` behind a
  real interaction worker against `MockDiscord`. `slash(name).option(..)
  .user(..).guild(..).send()`, `click(custom_id, message)` and
  `submit(custom_id, fields)` deliver an interaction and wait for its
  handler; the `TestOutcome` lists the responses (`reply`, `replies`,
  `deferred`, `modal`, with `content` and `ephemeral`).

- `rda`: the interaction router (`interaction::router`): `Router` routes
  commands and autocomplete by name and components and modals by the
  longest custom ID prefix to handlers returning `rda::Result`. Errors go
  to `Router::on_error` (`ErrorCtx` with `reply_default` and `propagate`)
  or the default presentation (`present_error`): user errors as an
  ephemeral `❌ message`, internal ones as a generic message with a
  reference. Handlers that return without answering get a short note, and
  a handler that panics 20 times in a minute is switched off for a growing
  cooldown.

- `rda-http`: the command sync engine (`commands`): `Http::sync_commands`
  fetches the registered commands, does nothing when they match the local
  `CommandSpec`s, and otherwise sends one bulk overwrite that keeps the IDs
  of remaining commands. It refuses an empty local list over registered
  commands and large removals unless `CommandSync::allow_mass_delete` is
  set, and carries over an Activity's entry-point command.

- `rda-model`: application command definitions in `command`:
  `CommandSpec` (slash, user and message commands), `CommandOption`,
  `ChoiceValue`, and `CommandSpec::validate`, which checks Discord's
  limits (per-character name rules, descriptions, 25 options and
  choices, option order and nesting, locale tags, 8000-character total).
  `NormalizedCommand` is the comparable form used by command sync.

- `rda`: the handler error model: `rda::Error` and `rda::Result`, with
  user errors (`bail!`, `ensure!`, `OrUser::or_user`, `Error::user`) shown
  to the user as is, and internal errors (anything converted with `?`,
  `ResultExt::context`) shown only as a short `Error::reference`.
  `Error::kind` maps Discord errors 50013, 50001 and 10062, rate limits,
  invalid messages, expired interactions and late modals to `ErrorKind`.

- `rda`: in-memory Views (`interaction::view`): implement `View` (`render`
  with a `Ui`, `on_action`) on a state struct and open it with
  `Views::open`. Clicks run one at a time per View, are turned away for
  other users when the View has an owner, and update the message to the
  new render. A View closes after a timeout without clicks (5 minutes by
  default), and clicks on a closed View get an ephemeral "expired" answer.
  `WorkerConfig::views` routes `v:` custom IDs to them.

- `rda`: collectors in `interaction::collect` (`ComponentCollector`,
  `CollectorOptions`, `wait_for_component`, `wait_for_modal`). The
  interaction worker offers each interaction to the waiter registry
  (`WorkerConfig::waiters`) before the handler, so a waiting handler gets
  its click even when the pool is busy. `InteractionCore::user_id`.

- `rda-http`: modal builder `builders::modal` (`Modal`, `Label`,
  `TextInput`, `ModalInput`) with `Modal::validate` (custom ID, 45-character
  title and labels, 1–5 components, input lengths, unique custom IDs).
- `rda`: `Responder::modal` takes a `Modal` and validates it before
  sending.

- `rda-http`: typed message components in `builders::component`
  (`Component`, `Button`, `Select`, `SelectOption`, `Section`, `Container`,
  `Separator`, `Thumbnail`) with `validate` for Discord's limits (40
  components, unique 1–100 character custom IDs, 5 buttons or one select
  per row, 4000 characters of text). `Reply` takes them, sets
  `IS_COMPONENTS_V2` by itself, rejects content or embeds in a V2 message
  with `Reply::validate`, and sends the required `null`s when an edit
  turns a message into V2.
- `rda`: the `Responder` validates replies before sending
  (`ResponseError::Invalid`).

- `rda`: `interaction::InteractionWorker`, which reads each interaction's
  core (`InteractionCore`), arms the automatic defer, and runs the
  `InteractionHandler` in a pool of its own (128 by default) with a
  14-minute timeout (2.5 s for autocomplete). A handler that panics or
  times out without answering leaves the user an ephemeral error message.
- `rda-gateway`: `InteractionFrame::new`.

- `rda`: `interaction::Responder`, which answers one interaction in
  whatever state it is in: `reply`, `followup`, `update`, `defer`,
  `defer_update`, `modal`, `autocomplete`, and the automatic defer at
  2.5 s (`arm_auto_defer`). One lock means one initial response even under
  concurrent calls; "already acknowledged" counts as success, "unknown
  interaction" expires it, and an ambiguous failure is sent once more
  within 2.8 s of receipt.

- `rda-http`: `builders::Reply`, one message that converts into the
  initial response, followup, edit and component update bodies. It pings
  nobody unless allowed, and edits leave out the ephemeral flag.

- `rda-http`: `interaction` module with the endpoints an interaction token
  authorizes: `Http::{create_interaction_response,
  create_interaction_response_with_callback,
  get/update/delete_original_interaction_response, create_followup_message,
  get/update/delete_followup_message}` and the `InteractionResponse` body.
  They send no bot authorization and use the interaction priority.

- `rda-gateway`: poison event quarantine. The processing task retries an
  event whose processing panicked once; after a second panic the event is
  recorded in a `QuarantineLog` (IDs only) and replaced by a
  `Lifecycle::Quarantined` notice, so the shard keeps running and the
  watermark moves past it. `Stages::{quarantine_log, quarantined}`.

- `rda`: `ExecutorStats::slow_handlers` counts handlers that held their key
  longer than `executor::SLOW_HANDLER` (3 s), so slow work that should move
  into its own task shows up.

- `rda-cache`: `CacheCommand::Refresh` with `GuildRefresh`: replaces a
  guild's data with a REST copy unless the guild is `Ready` (hidden
  channels are kept), then marks it `Ready`.
- `rda`: `helpers::refresh_guild` fetches a guild over REST (guild,
  channels, active threads, the bot's member) and queues the refresh.
- `rda-model`: `From<GuildWithCounts> for Guild`.

- `rda-cache`: `Cache::stats` (counts per resource) and sweepers
  (`Sweeper::{ArchivedThreads, FinishedScheduledEvents,
  OrphanStageInstances, OrphanVoiceStates, Members}`, `Sweeper::defaults`).
  `Cache::sweep` queues candidates as `CacheCommand::Sweep` for each guild's
  writer, which checks them again before removing them.

- `rda-cache`: live stage instances and scheduled events
  (`GuildStructure::{stage_instance, stage_instances, scheduled_event,
  scheduled_events}`), kept from GUILD_CREATE and their create, update and
  delete events.

- `rda-cache`: voice states (`GuildCache::{voice_state, voice_states,
  voice_channel_states}`): the bot's own always, every member's with
  `CachePolicy::voice_states(true)`. `MemberPolicy::voice()` keeps members
  while they are in a voice channel. The bot's voice channel now counts in
  `Cache::current_permissions_in`.

- `rda-cache`: guild metadata (`GuildStructure::{guild, name, owner_id}`),
  custom emojis and stickers, kept from GUILD_CREATE, GUILD_UPDATE,
  GUILD_EMOJIS_UPDATE and GUILD_STICKERS_UPDATE.
- `rda-model`: `From<&AvailableGuild> for Guild`.

- `rda-cache`: `CachePolicy` and `MemberPolicy` (`own`, `owner`, `all`,
  `none`, `filter`, combined with `or`/`and`; the default keeps only the
  bot's own membership), `Cache::with_policy`. Members from GUILD_CREATE,
  member events and member chunks are kept as the policy says; a member
  that stops matching is removed. Users are kept once for all guilds and
  leave the cache with their last cached membership (`Cache::user`,
  `Cache::user_count`, `CachedMember::user`).

- `rda-cache`: cache commands. `Cache::submit` queues a
  `CacheCommand::FillIfAbsent` (a channel, role or thread fetched over
  REST) for the processing task of the guild's shard, and
  `Cache::run_commands` executes them between events. A fill never replaces
  what the cache has, and never brings back an entity deleted recently
  (tombstones, `GuildCache::is_tombstoned`).
- `rda-gateway`: the processing task runs its shard's cache commands between
  events and every 250 ms while idle.

- `rda-cache`: `EventPosition` (session epoch + sequence number),
  `Cache::apply_at`, which applies each guild event at most once, and
  `GuildCache::applied`.
- `rda-gateway`: `SeqToken::epoch`; the processing task applies sequenced
  events with their position, so a repeated event leaves the cache alone.

- `rda-cache`: `CacheEvent::{ChannelHidden, ChannelRevealed}`, returned by
  `Cache::apply` when a `CHANNEL_UPDATE` makes a channel hidden from the bot
  (obfuscated) or visible again. Hiding evicts the channel's threads.
- `rda-gateway`: with the `cache` feature, such a cache event is dispatched
  as `Payload::Cache` instead of the `CHANNEL_UPDATE` that caused it.
- `rda`: the executor runs cache events on their channel's lane, behind the
  guild's barriers; the `cache` feature now enables `rda-gateway/cache`.

- `rda-gateway`: `pipeline::process::Stages`, the steps the processing task
  runs each event through before dispatching it. With the `cache` feature,
  `Stages::cache` applies every event to an `rda_cache::Cache` first, so
  handlers see the state their event produced; a panic while applying marks
  the guild `Suspect`. `process::run` now takes the stages.
- `rda-cache`: `Cache::mark_suspect`.

- `rda-cache`: active threads (with the bot's thread memberships) and the
  bot's own membership in each guild. `Cache::permissions_in` and
  `Cache::current_permissions_in` compute permissions in channels and
  threads, and answer `Unknown` while a guild is not ready. Deleting a
  channel deletes its threads; `THREAD_LIST_SYNC` replaces the synced
  threads.
- `rda-model`: `From<&ThreadCreate> for Thread`.

- `rda-cache`: the first part of the in-memory cache. `Cache::apply` keeps
  guilds from gateway events (READY, GUILD_CREATE/UPDATE/DELETE, channel and
  role events) with a state (`Loading`, `Ready`, `Stale`, `Suspect`,
  `Unavailable`) and a copy-on-write structure of metadata, roles and
  channels that readers hold without blocking writes. Channels Discord
  obfuscates are kept as `CachedChannel::Obfuscated` with only their reliable
  fields. `GuildStructure` implements the model's `GuildView`, so permissions
  can be computed from the cache.

- `rda-model`: `DispatchEvent::guild_id`, the guild a gateway event belongs
  to (`None` for DMs and events without a guild).
- `rda`: guild barriers in the executor now also hold events of the guild's
  channels (messages, reactions, pins, threads); DM events still run at once.

- `rda`: guild barriers in the executor. `GUILD_DELETE` and the first
  `GUILD_CREATE` of a guild run after the guild's earlier guild- and
  member-keyed events finished, and its later events wait for them; a barrier
  waits at most 10 seconds for a stuck event. Presences and typing go to a
  low-priority lane with a 1 MiB cap that drops its oldest events when full.
  New counters `dropped_low_priority` and `barrier_timeouts`.

- `rda`: the keyed executor (`executor::Executor`, with the `gateway`
  feature). It implements the gateway's `Dispatch`: events with the same key
  (channel, guild, member) run in Discord's order, different keys run in
  parallel, a global limit counts only running handlers, and handler panics
  and timeouts lose only their own event. A key whose queue goes over its
  byte cap loses its oldest events (counted) instead of growing without bound.
- `rda-gateway`: `Envelope::new` and `Charge::kib`.

- `rda-rt`: `timer::TimerService`, coarse timers for very many deadlines
  (View timeouts, TTLs, cooldown eviction). Timers live in delay queues on
  one task per CPU core, fire within 250 ms of their deadline, are cancelled
  by dropping their handle, can be reset, survive panicking callbacks, and
  `Deadline::Wall` timers are re-evaluated when the clock jumps.

- `rda-gateway`: shards resume at once when the wall clock jumps forward
  (the machine was suspended or the clock was stepped), instead of waiting
  for a missed heartbeat on a connection that is most likely dead. New
  `Failure::ClockJumped`, which is never backed off or escalated.
- `rda-rt`: `RealClock::stalls` reports runtime stalls (detector ticks more
  than 2 seconds late, almost always blocking work in a handler).

- `rda-model`: permission computation. `permissions_in` returns a member's
  permissions in a channel or thread, and `guild_permissions` their
  guild-wide permissions, from plain data views (`GuildView`, `MemberView`,
  `VisibleChannel`) that a cache, an interaction payload or a test can
  provide. It follows Discord's overwrite order and implicit rules
  (view, send and connect gates, threads, timeouts, channel type masks), keeps
  permission bits it does not know, and returns `Unknown` with a reason
  instead of an empty set when data is missing.

- `rda-test`: `gateway::FakeGateway` (with the `gateway` feature), a local
  WebSocket server that plays the Discord gateway: send HELLO, READY,
  dispatches, reconnect requests, invalid sessions and close codes, read what
  the shard sent, with heartbeats acknowledged automatically and zlib-stream
  compression when the shard asks for it.

- `rda-gateway`: the waiter registry (`waiter`), where code waiting for a
  gateway event or an interaction registers and is fed before any handler
  lane. Waiters are indexed by message, channel, user, guild or custom ID,
  registered at once, always have a timeout (at most 15 minutes), end on
  drop, never block delivery (a full waiter ends with `Overflow`), run their
  filters outside the lock and survive a panicking filter. Shared items reach
  every matching waiter; exclusive items (interactions) one, or come back.
  Total and per-user caps return `CapacityExceeded`.

- `rda-gateway`: the interaction channel (`shard::interaction`). With
  `ShardOptions::interactions` set, the shard task routes `INTERACTION_CREATE`
  frames, recognized before parsing, to a count-bounded channel outside the
  byte budget, so an interaction never waits behind other events. A full
  channel drops the frame and counts it (`InteractionSender::shed`).

- `rda-gateway`: the `Dispatch` trait (`dispatch`) where parsed events go,
  with `Envelope` (event, sequence token and budget charge), `Payload`
  (typed event, unknown raw dispatch, parse error or lifecycle event) and
  `Overflow`; and the processing task (`pipeline::process`), which parses
  each frame into its typed event and dispatches in order without waiting:
  on overflow it asks the dispatcher to abandon its most backed-up key, then
  holds the event and lets the byte budget push back on the shard.
  `ShardEvent::Dispatch` now has `received_at`.

- `rda-gateway`: the watermark (`pipeline::watermark`): every dispatch gets a
  `SeqToken` that completes its sequence number exactly once when dropped,
  and the shard's watermark advances over completed numbers, treating gaps
  as done after two seconds or once the next event is done. Tokens from an
  older session or of an abandoned event never complete newer ones.
  `ShardEvent::Dispatch` now carries the token.

- `rda-gateway`: the byte budget (`pipeline::budget`): every dispatch a shard
  hands on is charged to a process-wide budget and a per-shard fairness cap
  until it is dropped. When a budget is full the shard closes its connection
  (keeping the session), waits until the budget drained to 25% (at most a
  minute) and resumes, so Discord replays what was missed and nothing is lost.
  `ShardEvent::Dispatch` now carries the frame's `Charge`.

- `rda-gateway`: the `GatewayRest` trait (`rest`) for the few REST calls the
  gateway makes (`GET /gateway/bot`, `/users/@me`, `/applications/@me`),
  with failures classified as unauthorized, retryable or other; `HttpRest`
  implements it over the RDA HTTP client behind the `http` feature.
- `rda-gateway`: local accounting of the daily session start limit
  (`shard::identify::SessionStarts`), with a reserve that multi-shard
  identifies may not use, and `FatalReason::SessionStartsExhausted`.

- `rda-gateway`: the shard IO task (`shard::task::run`): connects over
  WebSocket (TLS through rustls with aws-lc-rs), identifies through the
  identify queue, resumes after drops, heartbeats, decompresses, and reports
  dispatches and disconnects on a channel without ever blocking the socket.
  It stops only when cancelled, when the event receiver is gone, or on a
  fatal close code such as an invalid token.

- `rda-gateway`: the session state machine (`shard::session`): HELLO,
  IDENTIFY and RESUME, READY/RESUMED, opcodes 1, 7, 9 and 11, the HELLO,
  READY and resume-silence timeouts, and which failures keep or end the
  session.

- `rda-gateway`: the outgoing command limit (`shard::outbound`): 120 commands
  per connection in any 60 seconds, with slots reserved for heartbeats and
  for IDENTIFY/RESUME so user commands can never starve them, and a check of
  the 4096-byte payload limit.

- `rda-gateway`: the reconnect governor (`shard::governor`): full-jitter
  backoff from 1 s to 60 s, reset after a minute of stable connection;
  repeated failures escalate from resume to identify to a fatal stop, unknown
  close codes are retried at most twice, and TLS failures or Cloudflare bans
  wait at least five minutes.

- `rda-gateway`: close code handling (`shard::close`: resume, identify or
  fatal for every v10 code, with advice for fatal ones) and the heartbeat
  schedule with zombie detection and sequence tracking (`shard::heartbeat`).

- `rda-gateway`: transport decompression (`shard::compress`) for
  `zlib-stream` (default `compress-zlib` feature, pure Rust) and
  `zstd-stream` (`compress-zstd` feature). Messages split over several
  WebSocket messages are reassembled, and a message above the size limit is
  dropped while the stream stays usable.

- `rda-gateway`: `shard::peek`, which reads a gateway message's `op`, `s`,
  `t` and the location of `d` in one pass, matching keys only at the top
  level and without scanning the payload when Discord's key order is used.

- `rda-store`: `identify::IdentifyQueue`, which paces gateway IDENTIFY to one
  per bucket every five seconds, and `MemoryIdentifyQueue` for single-process
  bots. Dropping a wait gives up its place without holding up the line.

- `rda-http`: request priorities (`client::Priority`: `Interaction`,
  `Realtime`, `Background`, `Bulk`). When requests wait for the global rate
  limit, interactions go first and the others share each window 60/30/10;
  near the invalid-request limit, bulk requests are refused first. Set with
  `.priority(..)` on any request; the default rate-limit wait now depends on
  the priority (interactions never wait, realtime 10 s, background and bulk
  60 s).

- `rda-test`: `mock::MockDiscord`, a fake Discord REST API to plug into
  `Http` as its transport. Requests are matched to Discord operations,
  answered with queued or standing `MockResponse`s (JSON, `204`, Discord
  errors, rate limits, transport failures) and recorded for assertions;
  anything without a response gets a Discord-style `404`.

- `rda-http`: `Route::recognize`, which maps a raw method and path to the
  route of the Discord operation it targets (template, major parameter,
  kind), so raw requests share the rate limit buckets of generated methods.

- `rda-http`: request body types in `rda_http::api` (221 so far, such as
  `MessageCreateRequest`), with a `new` constructor for the required fields
  and setters for the rest; fields of edit requests that can be cleared use
  `Patch` and get a `clear_` method. Endpoint methods for JSON-body
  operations take these bodies (224 endpoint methods in total). A body that
  cannot be serialized fails with `HttpError::InvalidBody` without being sent.

- `rda-model`: `patch::Patch<T>` (`Absent`, `Null`, `Set`), for edit request
  fields that can be left unchanged or cleared, and for update events.

- `rda-http`: endpoint methods on `Http`, generated from Discord's OpenAPI
  description, for every bot-token operation without a request body (156 so
  far, such as `get_channel` and `list_messages`). They return awaitable
  requests; optional query parameters are builder methods
  (`rda_http::api`). Path segments are percent-encoded, and a response
  that does not match the model is reported as `HttpError::Json` with the raw
  body.

- `rda-rt`: the tokio runtime pieces.
  - `RealClock`: monotonic time and timers from tokio, wall time from the OS. A jump detector (`watch`) reports suspends and wall-clock steps over 250 ms to `subscribe_jumps`.
  - `TaskTracker` and `Cancellation`: every task in one tracker and one cancellation tree. `shutdown` cancels them all and waits up to a deadline, then reports tasks that did not stop.
  - `TokioRuntime`: the `Runtime` that spawns into a tracker.
- `rda-model`: `RawValue` implements `FromJson`, for untyped bodies.
- `rda-http`: `route::Route`.
  - `Display`/`Debug` show only the method and the OpenAPI template; the real path, which can contain a webhook or interaction token, is never shown.
  - `Major` is the parameter Discord splits buckets by. A webhook token appears in it only as a keyed hash.
- `rda-http`: `ratelimit::RateLimitHeaders` parses `X-RateLimit-*`, rounding `Reset-After` up to milliseconds.
- `rda-http`: `ratelimit::classify_429` tells global, bucket, shared, sublimit and Cloudflare-ban 429s apart and picks the wait from the body, `Retry-After` or `Reset-After`.
- `rda-http`: `ratelimit::RateLimiter`, the task that hands out permits to send requests.
  - It learns buckets from response headers and lets one request through on an unknown route.
  - It applies the global limit (50/s by default) and releases waiters in order, with one timer per route.
  - A request that would wait longer than its `max_wait` fails with `RateLimited`. A request dropped before its turn gives its slot back.
  - It runs on any `Runtime` and `Clock`.
- `rda-http`: invalid request brakes.
  - `Http` counts 401, 403 and non-shared 429 responses over ten minutes.
  - At 95 % of Discord's limit of 10,000 it sends only interaction responses (`HttpError::InvalidRequestBrake`).
  - `brake_level()` reports the current level; `invalid_request_limit` lowers the limit for processes that share an IP.
- `rda-http`: 401 verification. A 401 on a bot-token route is checked with `GET /users/@me` while other requests wait up to 2 s.
  - Only a confirmed invalid token stops further requests (`HttpError::Unauthorized`).
  - Otherwise just that request fails.
- `rda-http`: `client::Http`, the bot's REST client.
  - Every request gets a rate limiter permit, and the bot token as a sensitive header on ordinary routes.
  - 429s are retried after their wait, up to three attempts; a Cloudflare ban fails at once.
  - Network errors and 5xx responses are retried with jittered backoff, for idempotent methods only.
  - Responses stay raw until `model::<T>()` parses them. `error::HttpError` carries Discord's error code and message.
- `rda-http`: the `transport::Transport` trait, the layer that sends one request.
- `rda-http`: `ReqwestTransport`, the default transport.
  - HTTP/2 over rustls with the platform certificate verifier, and pooled connections.
  - It never follows redirects or decompresses bodies, and caps bodies at 16 MiB.
  - Its errors never contain the URL, which can hold a token.
- `rda-rt`: on `wasm32`, `WasmClock` and `WasmRuntime`.
  - `WasmClock`: `performance.now()`, `Date.now()` and `setTimeout`.
  - `WasmRuntime`: spawns abortable tasks on the JavaScript event loop.
- `rda-rt`: `Supervised` runs a long-running task and restarts it after a panic. It waits with exponential backoff, reports each panic to an `on_panic` hook, and stops on normal return or cancellation.
- `rda-rt`: `TestClock` (feature `test-util`).
  - Monotonic time is tokio's paused time, so `advance` moves the clock and every timer together.
  - Wall time is set by the test; `jump_wall` and `suspend` simulate NTP steps and system suspend, and report the jumps at once.

- Cargo workspace with the initial crate layout. The crates have no public API
  yet and are not published.
- `rda-base`: the `Clock` trait with the `Mono`, `Wall` and `Boot` instant
  types, re-armable `Sleep` timers and clock-jump notifications; the
  `Runtime` trait with `TaskHandle`; the `MaybeSend`/`MaybeSync` bounds for
  native and WebAssembly targets; and the `RetryClass`/`Culprit` error
  classification axes.
- `rda-model`: typed snowflake IDs (`Id<Marker>` with `UserId`, `GuildId`
  and others) that accept IDs as strings or numbers and expose their
  creation time, and `Timestamp`, which parses every ISO 8601 form Discord
  sends (0 to 9 fractional digits, any offset) and stores milliseconds.
- `rda-model`: `Permissions`, all 52 Discord permission flags as a 128-bit field
  that keeps unknown bits and serializes as Discord's decimal string.
- `rda-model`: `Str`, a compact immutable string that stores short values
  inline, and `ImageHash`, which stores standard CDN hashes in 16 bytes and
  keeps any other value verbatim instead of failing to parse.
- `rda-model`: `Secret<T>` and the bot `Token`, with a redacted `Debug`, no
  `Display` or `Serialize`, constant-time equality and zeroing on drop.
  `Token::new` trims whitespace and a pasted `Bot ` prefix and explains
  what is wrong with an invalid token without echoing it.
- `rda-model`: all 91 enums from Discord's API schema (channel types, message
  types, guild features, locales and more), generated into public domain
  modules (`channel`, `guild`, `message`, `user`, ...). Every enum has an
  `Unknown` variant holding an opaque `UnknownValue`, so values added by
  Discord later never fail to parse. `ChannelType::GuildMedia`, missing from
  the schema, is included.
- `rda-model`: 250 response objects from Discord's API schema (`User`,
  `GuildRole`, `Message`, ...), with typed IDs (`UserId`, `GuildId`, ...),
  timestamps, image hashes and permissions. Unknown fields are skipped, absent
  or `null` optional fields are `None`, and a missing required field is an
  error naming it. All model types also implement `Serialize`.
- `rda-model`: 18 unions of object shapes (`MessageComponent`, `Sticker`,
  `AutoModerationAction`, ...), told apart by their `type`-like field. A shape
  this version does not know parses as `Unknown { kind, raw }` with the whole
  object, so new Discord features never fail the surrounding payload.
- `rda-model`: `FromJson`, the parsing entry point for every type a Discord
  endpoint returns (and lists of them), compiled once inside the model.
  `JsonError` names the type that failed. The `json-simd` and `json-sonic`
  features select a SIMD JSON backend (`json-sonic` wins if both are on);
  `json::BACKEND` reports the one in use.
- `rda-model`: response unions for whole endpoint results: `Channel`,
  `DmChannel`, `Invite` and `Integration`. `GUILD_MEDIA` channels parse as
  guild channels.
- `rda-model`: tolerance for what Discord actually sends. Flag keys sent as
  `null` (`premium_subscriber`, ...) are `bool`s. A forum tag's `"0"` emoji
  ID is `None`. Message nonces are a `Nonce` (integer or string). In
  frequently received types (messages, users, guilds, channels, roles,
  emojis, stickers, members), a missing required field with an obvious
  default (string, number, flag, list) no longer fails the whole object.
- `rda-model`: every response struct has an `extra` field with the keys
  this version of RDA has no field for (`raw::RawObject`). It is filled only
  with the new `retain-unknown` feature and written back on serialization;
  without the feature it is always `None` and costs nothing to parse.
- `rda-model`: gateway dispatch events. `gateway::EventKind` names all 79
  events, `DispatchEvent::from_json` parses a payload into a typed (boxed)
  value, and `DispatchEvent::key` gives its ordering `Key` (channel, guild,
  guild and user, user, barrier, low priority, interaction, shard).
  `Intents` has all 21 intent bits, the two older aliases and `PRIVILEGED`;
  `EventKind::intents` tells which intents deliver an event. Payload structs
  such as `MessageCreate`, `GuildCreate`, `Presence` and `Ready` live in
  `gateway`. `INTERACTION_CREATE` is raw JSON until interactions are typed.
- `rda-model`: `GUILD_CREATE` parses as `gateway::GuildCreate`, either
  `Available` (the guild with its whole state) or `Unavailable`. Channels,
  threads, voice states and presences inside it, and threads in
  `THREAD_LIST_SYNC`, always have `guild_id` set: RDA fills it while parsing
  where Discord leaves it out.
- `rda-model`: `limits`, Discord's maximum lengths and counts (message
  content, embeds, components, modals, commands), mostly read from Discord's
  OpenAPI schema; values where the schema and the docs disagree are marked
  provisional.
- `rda-model`: `RawValue`, an owned JSON value for data the model does not
  type (it can be deserialized into any model type), and ID kinds for attachments, commands, entitlements, lobbies, SKUs,
  subscriptions, tags and more.
- `rda::jobs`: dead jobs. A job whose attempts are used up, that returned
  `GiveUp`, or whose saved payload cannot be read moves to a dead set
  instead of being dropped, keeping its payload, checkpoint, the reason
  (`DeadReason`) and its newest ten errors (attempt, time, message).
  `Jobs::dead` lists them, `Jobs::retry_dead` puts one back with fresh
  attempts, `Jobs::delete_dead` and `Jobs::purge_dead` remove them, and
  the worker deletes dead jobs after `Worker::dead_retention` (30 days).
- `rda::jobs`: inspecting and controlling the queue. `Jobs::list` pages
  through waiting and running jobs (`QueuedJob`) filtered by name and
  `JobState` (`Scheduled`, `Due`, `Running`) with a `JobFilter`, by ID
  cursor (`JobPage::next`); `Jobs::list_dead` pages through dead jobs
  the same way; `Jobs::retry_all_dead` puts every dead job (of one type,
  and given a time only those that died since) back; `Jobs::stats`
  counts jobs by state with the lag of the oldest due job. Completed
  jobs are not kept: `Jobs::counters` counts them.
- `rda_base::metrics`: the job metrics `jobs_enqueued_total`,
  `jobs_claimed_total`, `jobs_finished_total`, `jobs_due`,
  `jobs_running`, `jobs_dead` and `job_lease_lost_total`, and the
  `queue` label. `rda::jobs::JobCounters` (`Jobs::counters`) counts
  what the jobs of a process went through under those names, and
  `JobStats` (`Jobs::stats`) gives the gauges.
- `rda_store::QueueStore`: `list_after` and `dead_after` page through a
  queue's jobs and dead jobs by ID (a skipped unreadable record does not
  shorten a page), and `stats` counts jobs that are scheduled, due,
  running and dead with the time the oldest due job became due
  (`QueueStats`). The defaults work from `list` and `dead`; `Memory` and
  `LocalStore` answer in one pass. `JobInfo` carries the job's `payload`
  and its newest `errors`. The `conformance::inspection` suite checks
  them.
- `rda_store::QueueStore`: `fail` (release after a failed attempt,
  recording the error), `bury` (move to the dead set), `dead`,
  `retry_dead`, `delete_dead` and `purge_dead`, with defaults for
  backends without a dead set, and the `conformance::dead_jobs` suite.
  `Memory` and `LocalStore` implement them.
- `rda::jobs`: misfire policies for jobs picked up late. `Misfire`
  (`fire_now`, the default, `fire_within(max_late)`, `skip` and
  `skip_after(threshold)`) is set with `JobOptions::misfire` or
  `#[job(misfire = ..)]`; a job that is too late expires without running.
  `JobCtx::late_by` tells a run how late it is, and
  `rda_store::queue::ClaimedJob::due_at` when the claimed job became due.
- Job priorities: `JobPriority` (`High`, `Normal`, `Low`, `Bulk`) on
  `rda_store::queue::NewJob`, with `QueueStore::claim` handing out due
  jobs by priority with aging (one level per 10 minutes overdue), and the
  `conformance::priorities` suite. In `rda::jobs`, set it per job type
  with `JobOptions::priority` or `#[job(priority = ..)]` and per job with
  `Schedule::priority`; `JobCtx::priority` reads it.
- `rda::jobs`: payload versions. `JobHandler::VERSION` is saved with each
  job and `JobHandler::migrate` reads older ones;
  `#[job(version = n, migrate_from = [V1, V2])]` writes both from a chain
  of `From` conversions. A worker leaves jobs of a newer version on the
  queue without using an attempt, and moves a job of a type no worker has
  registered to the dead jobs (`DeadReason::UnknownKind`) a day after a
  worker or drain first met it; that first sighting is noted in the
  job's errors, so the day counts across workers and restarts.
  `DeadJob::version` gives the saved version.
- `rda::jobs`: `#[job(unique = args)]` and `JobOptions::unique_args`
  deduplicate jobs by their payload.
- `rda_store`: `Memory` and `LocalStore` log a warning (through
  `tracing`) with the queue and job ID when `QueueStore::claim`
  quarantines a job record that cannot be read, instead of skipping it
  silently.

### Changed

- The worker API is stable: the features `broker`, `nats` and `kafka` of
  `rda` (replacing `unstable-broker`, `unstable-nats` and
  `unstable-kafka`), `rda::broker` and the settings of `rda-nats` and
  `rda-kafka` follow the semver promise, and what workers and the gateway
  proxy write to the broker is covered like stored data. The gateway's
  event source API stays unstable: `ClientBuilder::source` takes the
  sealed `rda::broker::Source` (the sources of `Broker`), and a source of
  your own goes through `Broker::custom` (feature
  `unstable-event-source`), as does `Broker::log`. `rda::broker` re-exports
  `EnvelopeKeys`, `KeyError` and `MIN_SECRET_BYTES`; `KeyError`'s length
  is read with `secret_len()`. `rda-nats` and `rda-kafka` no longer
  re-export the gateway's log types, and `rda_nats::DEFAULT_MAX_LEN` is a
  `u64` like `NatsLogBuilder::max_len`.
- The `kind` label of `rda_handler_errors_total` is the error code:
  `rate-limited`, `handler-timeout`, `wait-timed-out` and so on, instead
  of `rate_limited`, `timeout` and `timed_out`.
- **Breaking:** the struct variants of `rda_http::error::HttpError`
  (`RateLimited`, `Status`, `CircuitOpen` and the others) are
  `#[non_exhaustive]`, so fields can be added later without a breaking
  release. Patterns that name their fields need `..`
  (`HttpError::RateLimited { retry_after, .. }`); the variants can no
  longer be built outside `rda-http`.
- **Breaking:** `ShardId` keeps its fields private and is always valid
  (`total` at least 1, `number` below it). Build it with
  `ShardId::new(number, total)`, which returns `None` for a pair Discord
  would refuse, or use `ShardId::SINGLE`; read it with `number()` and
  `total()`.
- A REST pager without a priority of its own sends its first page with
  the default priority and the pages after it as
  `Priority::Background` (outside of a `Priority::scope`), so a long
  walk no longer competes with the bot's replies at the same weight
  under a contended rate limit; `.priority(Priority::Realtime)` keeps
  every page realtime.
- `FromJson::from_json` and `from_json_reported` of a single object (not
  a list) parse it straight into a box and move it out once at the end,
  instead of moving it by value through every layer of the parse.
  Parsing the 2.4 KB response to creating a message takes a quarter
  fewer instructions (102,000 instead of 135,500), half of the memory
  copying gone; the box is one more short-lived allocation. The smallest
  responses (a single number) cost about 90 instructions more.
  Signatures and parse results are unchanged.
- The interaction worker reads an interaction's typed data, invoker and
  entitlements from the payload it keeps, instead of cloning the parts
  first: reading the data and details of a slash command with four
  options and a resolved user and member takes 14 allocations instead of
  39 and about half the instructions (19,000 instead of 36,200). The
  interaction parsers copy out only what the typed data keeps. When a
  key is repeated in an interaction's `data`, its first value is read
  everywhere, as `RawValue::get` reads it.
- Gateway events are parsed straight into the box their `DispatchEvent`
  variant holds, and boxed fields (such as `referenced_message`) into
  theirs: a large payload is copied into the heap once, where the parser
  builds it, instead of being moved by value through every layer of the
  parse first. A typical `MESSAGE_CREATE` (an 11 KB value) takes about a
  third of the instructions through the processing task (52,000 instead
  of 155,000) and about 45% fewer to parse alone. Public types and
  parse results are unchanged.
- `rda-proxy rest` keeps its counters in an `rda_base::metrics::Registry`:
  `/metrics` lists metrics in name order and series in label order, and
  a metric without any series yet is left out instead of shown as an
  empty header. Names, labels, help texts and values are unchanged.
- `rda-proxy gateway` records its own counters and gauges into the same
  registry as its shards' metrics; `/metrics` is likewise in name order,
  with unchanged names, labels, help texts and values.
- `Route::recognize`, which the REST proxy runs for every request it
  forwards, takes about a tenth of the instructions: templates are
  grouped by their first segment and pre-split, and nothing but the
  route's own path is allocated. Results are unchanged.
- `rda-proxy rest` checks a request path for encoded separators
  (`%2F`, `%5C`, `%2E`, in either case) by scanning it in place instead
  of lowercasing a copy of the path for every request. Which requests
  are refused is unchanged.
- Comparing a command lock (`command_lock::compare`, the `rda-test`
  lock check, `rda check`) takes about a third of the instructions:
  unchanged commands are recognized in the lock's text without being
  parsed again, and `CommandSpec::normalized` builds the normalized
  form directly, which also speeds up command sync. The reported
  differences are unchanged.
- Parsing gateway events and responses allocates less: lists are
  sized to fit instead of growing from four elements, strings of
  buffered union fields are moved instead of copied, and the processing
  stage no longer slices the frame for known events. A rich 2.8 KB
  `MESSAGE_CREATE` takes 24 allocations instead of 31 and 17 KB
  instead of 21 KB.
- Objects told apart by a kind field (`type`, or `trigger_type` for
  auto moderation rules: message components, auto moderation rules and
  actions, integrations, application command options, scheduled events,
  membership screening fields and the other generated unions) no longer
  buffer a field whose type depends on the kind, such as an action
  row's or a container's `components`, once the kind has been read:
  with the kind first, as Discord sends it, the field is parsed directly
  as that kind's type. Fields before the kind are still buffered, so any
  key order parses to the same value. A second kind key in one object
  is now an error instead of the last one winning. A rich
  `MESSAGE_CREATE` with a row of three buttons takes 20 allocations
  instead of 24.
- `Error::reference` inside an event or interaction handler is now the
  trace's correlation ID, the first six hex digits of the trace ID the
  handler's span records as `trace_id`, so the reference shown to a user
  finds every log line of the failed work. Outside a handler it is
  derived from the error as before.
- When the startup check finds privileged intents that are not enabled
  for the application, `Client::run` now fails with a configuration error
  (`Culprit::Config`, exit code 78 under `#[rda::main]`) instead of an
  internal one, as when the gateway closes with 4014, so crash-loop
  protection records it and the next start waits.
- Voice calls no longer start an OS thread each: their audio runs on a
  pool of mixer threads per voice manager, up to one per CPU core.
- Components on the answers of prefix commands now work: `ctx.reply_view`,
  `ctx.open_view`, `ctx.views()`, persistent Views,
  `ctx.wait_for_component`, `ctx.collect_components`,
  `handle.wait_for_click()`, `ctx.paginate` and `ctx.confirm` no longer
  fail with `ErrorKind::NeedsInteraction` for a use from a message. The
  clicks on the bot's message are interactions and are answered as for a
  slash command; View owners and `only_invoker` are the message's author.
  Waits end shortly before the event handler time limit, and the custom
  IDs of `paginate` and `confirm` carry the invoking message's ID.
  `confirm(..).in_place()`, modals and Activities still need an
  interaction.
- The permission preflight (`check_member` with `MemberAction::Timeout`,
  and so `guild_id.timeout(&ctx, user, duration)`) now applies the role
  hierarchy to timeouts as it does to kicks and bans: a member whose
  highest role is not below the bot's is refused before the request is
  sent, unless the bot owns the server. `moderatable` already did, so
  both now agree.
- The `rda new --template moderation` project and the moderation
  cookbook recipe check the moderator and the bot with
  `moderation_block_by` and `moderation_block` instead of comparing
  roles by hand, so the bot's own rank is checked without the preflight
  and a timeout of an Administrator is refused with a clear message.
- `is_timed_out(now)` on members (`Member` and every `MemberData` type)
  takes `impl Into<Wall>`, so a context's clock reading works directly:
  `member.is_timed_out(ctx.now())`. `Timestamp` converts into `Wall`.
- **Breaking:** the two timeout kinds of `rda::ErrorKind` have distinct
  names: `Timeout { limit }` (a handler ran past its time limit and was
  cancelled) is now `HandlerTimeout { limit }`, and `TimedOut` (waiting
  for the user ran out, such as a modal closed without sending) is now
  `WaitTimedOut`. The metric labels stay `timeout` and `timed_out`.
- **Breaking:** permission overwrite and position helpers live in one
  place each: the request builders `EditOverwrite`, `SetRolePosition`
  and `SetChannelPosition` moved from `rda::ext` to
  `rda::helpers::overwrites` and `rda::helpers::positions`, next to the
  `OverwriteEdit` and the move planners they use.
- **Breaking:** `rda::messages`, the texts RDA itself shows users and
  their `rda-` translation keys, is now `rda::texts`; the
  `rda::interaction::messages` re-export is gone. The old name read
  like Discord messages or i18n messages.
- The prelude now has every attribute macro the enabled features offer:
  `#[task]` (feature `gateway`), `#[job]` and `#[flow]` (feature
  `flows`) join `#[command]`, `#[group]`, `#[component]`, `#[modal]`,
  `#[view]` and `#[action]`, so `use rda::prelude::*;` is enough for
  each of them.
- **Breaking:** the permission preflight is on by default for a client
  with a cache. `ClientBuilder::preflight` takes a `bool` like the other
  on-by-default switches (`.preflight(false)` turns it off), and
  `preflight_if` is removed.
- **Breaking:** `View` and `PersistentView` share one handler shape.
  `View::on_action(&mut self, ctx: ComponentCtx, action)` returns
  `rda::Result` and is written as an `async fn`; it gets the click's
  `ComponentCtx` instead of the raw `IncomingInteraction`. An action's
  error goes to the router's error handlers (`on_error`) as a command's
  would, and the message keeps its old render. `PersistentView` is now
  an extension of `View`: implement `View` for `render` and `on_action`,
  and `PersistentView` only for `NAME`, `VERSION`, `STATE_IN_KV`,
  `REMOVE_ON_EXPIRY` and `ttl`. `Views::dispatch` returns the action's
  error, and the interaction worker runs View clicks through the new
  `InteractionHandler::handle_view`, so `TestBot` waits for them like
  any other handler.
- **Breaking:** View actions are typed. `View` has an associated
  `type Action: ViewAction`, `on_action` receives a `Self::Action` and
  `render` takes a `Ui<Self>`. `ViewAction` writes an action into a
  custom ID and parses it back from a click; it is implemented for
  `String`, so `type Action = String` keeps string actions, and by hand
  for actions that carry data (`Page(u32)`). A click whose action no
  longer parses gets "This button is no longer valid.". `Ui` methods
  take the action type (or a `&str` name when the actions are
  `String`s) and chain: `ui.button(label, action)` adds a primary button
  that shares a row with the next ones (up to five),
  `ui.button_with(action, |id| Button::danger(..))` any other button,
  `ui.end_row()` starts a new row. `Ui::custom_id` takes `&mut self`.
  `Views::open` and `Ctx::open_view` return `Result`, since a render can
  name an action that is not the View's. Flow prompts use `Ui` with
  `NamedActions`, so `flow.ask(..)` is unchanged.
- The `persistent-views` feature is gone: persistent Views
  (`rda::interaction::persistent`, `ClientBuilder::view`,
  `ClientBuilder::custom_id_signer`) are part of `gateway`. Their signing
  uses the TLS backend's library, so this adds no dependency. Remove
  `persistent-views` from the feature list.
- TLS backend selection is a feature: `tls-aws-lc` is a new default
  feature of `rda` (and of `rda-http`, `rda-gateway`, `rda-voice`,
  `rda-lavalink`, `rda-nats`, `rda-kafka` and `rda-test`). A native
  build with `default-features = false` must enable `tls-aws-lc` or
  `tls-ring`: `rda_rt::crypto` and the gateway do not build without one,
  and `ReqwestTransport::new` fails. When both are enabled, aws-lc-rs is
  used.
- Every TLS connection (REST, gateway, voice, Lavalink, Postgres, NATS)
  uses a rustls configuration with its crypto provider named explicitly,
  never rustls's process-wide default, so enabling both backends (or a
  dependency that enables rustls's other provider) no longer makes the
  first connection panic. The Redis client cannot be given a
  configuration: with both backends and no provider installed by the
  application, a `rediss://` store now fails to connect with an error
  that says what to do, instead of panicking.
- `rda-redis` and `rda-postgres` gain `tls-aws-lc` and `tls-ring`
  (each implies `tls`); `tls` alone no longer selects aws-lc-rs.
- `rda::Error` converts from anything that converts into
  `Box<dyn std::error::Error + Send + Sync>` (on wasm32,
  `Box<dyn std::error::Error>`), not only from `std::error::Error`
  types: `anyhow::Error`, boxed errors, `String` and `&str` now work with
  `?` too, as internal errors.
- **Breaking:** `channel_id()` on `Ctx`, `ComponentCtx`, `ModalCtx`,
  `AutocompleteCtx` and `InteractionContext` returns `ChannelId` instead
  of `Option<ChannelId>`: Discord names a channel for every interaction
  but a PING, so `.or_user("Use this in a channel.")` is no longer
  needed. The channel is read from `channel_id`, else the partial
  `channel` object, else a component's message; `Ctx::new` fails with an
  internal error for an interaction without one. `rda-test` invocations
  come from `DEFAULT_CHANNEL_ID` unless `.channel(..)` sets another.
- **Breaking:** `Ctx::member()` returns `Result<&Member>`, with the user
  error "This only works in a server." outside a server, so `?` replaces
  `.or_user(..)`; use `.ok()` where a DM is fine. `InteractionContext`
  gains `user()` and `member()`.
- **Breaking:** `Context::http()` returns `&Http` instead of
  `Result<&Http>`, as on the interaction contexts, and `Context::resolve()`
  returns the `Resolver` directly. Task runners and job workers now take
  their REST client when they are built, so `TaskCtx::http()`,
  `JobCtx::http()` and their `resolve()` cannot fail and `TaskCtx` and
  `JobCtx` no longer panic when passed to the message helpers:
  `Tasks::runner(clock, http)`, `Jobs::worker(http)` and
  `Jobs::drain(http)` replace `Runner::http`, `Worker::http` and
  `Drain::http`. The Cloudflare Workers `JobQueue` fails to start
  without the bot token secret instead of running jobs without a client.
- **Breaking:** one member type and a `Role` name in the prelude. The
  prelude no longer exports `GuildMember`, `GuildRole` and `MemberData`
  by name: `Member` (the member a handler reads from an interaction) is
  the member type it offers, and `MemberData` is imported anonymously,
  so `id()`, `roles()`, `display_name()` and the other trait methods
  still work on event, cache and REST members. `GuildMember` stays in
  `rda::model::guild`.
- `rda_model::guild::Role`, a short name for `GuildRole`, is in the
  prelude and works as a slash or prefix command option type.
- **Breaking:** `MemberData::user_id()` is now `MemberData::id()`, the
  same name `Member::id()` has; `AnyMember::user_id()` is now
  `AnyMember::id()`. `CachedMember::user_id` stays a field.
- **Breaking:** the `Section` and `File` variants of
  `rda_model::component::MessageComponent` and `ContainerChild` hold
  their component in a `Box` (`Section(Box<SectionComponent>)`). They
  are about 300 bytes while the other components are under 80, and a
  list of components took the size of its largest variant for every
  element: a `MessageComponent` is now 80 bytes instead of 328, a
  `ContainerChild` 64 instead of 328. Matching and field access work as
  before; code that builds these variants wraps the component in
  `Box::new`.
- The timeouts of in-memory Views share one coarse `TimerService` per
  View store on native targets instead of running a task per open View,
  so many open Views cost a timer slot each rather than a task. A View
  now closes up to a quarter of a second after its deadline.
- A coalesced `GET` (identical requests in flight at once, sent once)
  goes with the most urgent priority of the callers that joined it, not
  only the first caller's: a handler that joins a background job's
  lookup raises it, from its next pass through the rate limiter. The
  new `rest_coalesced_total{route}` counter counts the callers that
  joined a request already in flight.
- Jobs, tasks (`#[task]`) and HTTP-mode cron handlers run inside a
  `Priority::Background` scope, so their REST requests yield to event
  handlers when both compete for the global rate limit; a request that
  sets its own `.priority(..)` keeps it. Tasks started with a context's
  `spawn` keep the default priority of the code that spawned them.
- **Breaking:** `MessageExt::clear_reactions(via, Option<&str>)` is split
  in two: `clear_reactions(via)` removes every reaction, and the new
  `clear_reaction(via, emoji)` removes one emoji's, taking any
  `impl Into<ReactionEmoji>` like `react` and `unreact` do (a guild
  `Emoji`, an `EmojiId` with its name, a received reaction's emoji).
- **Breaking:** the `MessageCreate` event no longer has inherent
  `react(emoji)` and `delete()` methods. They shadowed the `MessageExt`
  methods of the same name, so `message.react(&ctx, ..)` did not compile
  on the event, and they skipped the permission preflight. Take an
  `EventCtx` in the handler and call `message.react(&ctx, emoji)` and
  `message.delete(&ctx)`, as on every other message type.
- Every setter and constructor argument of the generated `rda-http`
  request bodies is documented with what the field does, its limits and
  units, and what happens when it is left unset, instead of a generic
  one-line description.
- `RedisStore` records the format version of the data under its prefix
  in the hash `<prefix>format` (with the rda-redis release that wrote
  it) and checks it on connect. A new prefix, or one with data written
  before the record existed, gets the current version 1; data in a
  newer format makes `connect` fail with a `Corrupt` error that names
  the release that wrote it and says to upgrade or use another prefix,
  instead of misreading it. An ACL user for the store also needs
  `TYPE`.
- `PostgresStore` limits each of its statements to 30 seconds
  (`DEFAULT_STATEMENT_TIMEOUT`), sent as `statement_timeout` in the
  connections' startup options, so a statement stuck on a lock or an
  overloaded server fails with `Unavailable` instead of holding up the
  calls pipelined behind it. Change it with
  `PostgresStoreBuilder::statement_timeout`, or pass `None` to keep the
  server's setting (needed behind a pooler that rejects the `options`
  startup parameter). A `statement_timeout` in the URL's `options` wins;
  migrations at connect run without a limit.
- Every `PostgresStore` connection, not only the one that listens for
  new jobs, sends TCP keepalives after 30 seconds of silence (then every
  10 seconds, giving up after 3), so a server that vanished is noticed
  within about a minute. Keepalive settings in the URL take precedence.
- Messages that tasks and jobs send or edit through their context
  (`channel.send(&ctx, ..)`, `message.edit(&ctx, ..)` with a `TaskCtx`
  or `JobCtx`) now pass the client's outgoing middleware, as they do
  from handler contexts. Runners, workers and drains started by hand
  without a client still have none.
- **Breaking:** `GuildEmojisUpdate` and `GuildStickersUpdate` are update
  events with public `old` and `new` fields instead of wrappers of the
  payload: they still deref to the new payload, but `payload()` and
  `into_payload()` are gone; read `new` instead.
- At the invalid-request brake's `Warning` level (80 % of the limit),
  `Http` now also paces `Background` requests to half the global limit
  (25 per second by default) besides refusing `Bulk` ones. Each
  background request waits for its turn on the client's clock; one that
  cannot wait that long within its `max_wait` fails with
  `HttpError::RateLimited`. `Interaction` and `Realtime` requests are not
  slowed, and background work goes at full speed again once the level
  falls back to `Normal`.
- A `CacheCommand::Refresh` that replaces a guild's data now leaves it
  `Partial` instead of `Ready`, and skips a guild that is `Partial`
  already, as it skips a `Ready` one. The client's suspect-guild
  refresher stops at `Partial`; health readiness still counts the guild
  as arrived (`CommandOutcome::GuildRefilled` and
  `Lifecycle::GuildRefilled` are reported as before). Code that waited
  for such a guild to be `Ready` should check
  `state().has_structure()`, or wait for its next `GUILD_CREATE`.
- `LocalStore` (and any `TableStore` backend) migrates a file written by
  an older version of RDA in place when it opens it, in one transaction,
  instead of refusing to start: key-value entries, leases, jobs and dead
  jobs are kept, and the migration is logged at `info`. Files from the
  earlier format versions 1 and 2 are brought up to version 3 (jobs get
  `Normal` priority and an empty error list, and the due index is
  rebuilt). Only a file written by a newer version of RDA is refused,
  with an error that names both format versions and the file and says
  to upgrade RDA or use a different file.
- `rda_gateway::persist::resume_from` checks a saved session's
  watermark against its last received sequence number: a record whose
  watermark is past it is refused with the new
  `Ineligible::Inconsistent`, and the shard identifies, instead of
  resuming from a position that would skip events the shard never saw.
  The resume log line reports how many received events were unfinished
  and are replayed.
- Persisted gateway sessions record the bot token as an HMAC-SHA-256
  fingerprint under a fixed, domain-separating key instead of a fast
  non-cryptographic hash, so two tokens can no longer share a
  fingerprint. The session record format moves to version 2; a record
  saved by an earlier version is read as no record (logged at INFO), so
  the first start after the upgrade identifies instead of resuming.
- `MessageExt::react`, `unreact` and `reaction_users` and the
  `MessageCreate` event's `react` take any `impl Into<ReactionEmoji>`:
  text as before, a guild `Emoji`, an `EmojiId` with its name, or a
  received reaction's emoji. `clear_reactions` also accepts the
  `<:name:id>` form.
- **Breaking:** request bodies take typed IDs where Discord's schema leaves them
  generic: `CreateGuildChannelRequest::parent_id` and
  `UpdateGuildChannelRequestPartial::parent_id` take a `ChannelId`,
  `CreatePrivateChannelRequest::recipient_id` and
  `CreateGuildInviteRequest::target_user_id` a `UserId`,
  `CreateGuildInviteRequest::target_application_id` an `ApplicationId`,
  `BulkBanUsersRequest` user IDs, `MessageAllowedMentionsRequest::users`
  `UserId`s, `BulkDeleteMessagesRequest` `MessageId`s,
  `FollowChannelRequest::webhook_channel_id` a `ChannelId`, and the
  message bodies' `sticker_ids` `StickerId`s. Pass the ID directly
  instead of `.cast()`ing it; code that passed a `GenericId` needs a
  `.cast()` now.
- `rda::resolve::ResolvedMember`, the member `Resolver::member` returns,
  is renamed to `AnyMember`, so it is no longer confused with the
  interaction's `rda::model::interaction::ResolvedMember`. The old name
  remains as a deprecated alias.
- **Breaking:** `GuildMemberUpdate`, `GuildRoleUpdate` and
  `VoiceStateUpdate` are update events with public `old` and `new`
  fields instead of wrappers of the payload: they still deref to the
  new payload, but `payload()` and `into_payload()` are gone; read
  `new` instead.
- **Breaking:** `ClientBuilder::build` no longer reads `RDA_DEV_GUILD`
  itself. Before, a debug build without a dev guild fell back to the
  variable and silently ignored a value that was not a guild ID; now a
  bot started with `Client::builder(token)` and no configuration syncs
  globally whatever the variable holds. Use `Client::from_env()`, which
  reads and validates the variable, `.dev_guild(..)`, or a `Config`
  (`dev_guild` in `rda.toml`, `RDA_DEV_GUILD`, `--dev-guild`).
- `rda new` (the standard template) opens its store with
  `Store::local("data/bot.redb")?` and depends on `rda` with the
  `persist` and `local-store` features only, instead of `rda-rt` and
  `rda-store` as well.
- The `minimal` and `standard` templates of `rda new` start the bot with
  `#[rda::main]` and `Client::from_env()`, so an invalid
  `RDA_DEV_GUILD` is reported at start-up, and the generated projects
  no longer depend on `tokio`. The examples use the same start and the
  shorter reply forms (`ctx.reply(..).ephemeral()`, `.mention()`).
- **Breaking:** `ParkedSession::record` no longer takes a `saved_at`
  time: the record's `saved_at` is now the wall time the shard's
  connection closed (`ParkedSession::parked_at`), so a long drain at
  shutdown no longer makes a saved session look younger than it is and
  `Persistence::max_session_age` counts from the disconnect.
  `ParkedSession::new` is public and takes that time.
- **Breaking:** message validation (`Reply::validate`,
  `component::validate`) checks where components sit: a message
  without Components V2 has only action rows at the top, at most 5; an
  action row holds one to five buttons or a single select menu and no
  other row; buttons, select menus and thumbnails never sit bare at the
  top; a section's accessory is a button or a thumbnail; a container
  holds no container. Such messages used to pass and be rejected by
  Discord. The new `component::validate_message` takes whether the
  message uses Components V2, so a reply that sets the flag itself is
  checked as one.
- **Breaking:** translated messages no longer wrap their arguments in
  Unicode isolation marks (U+2068, U+2069) by default. The marks broke
  Discord markup built from arguments, such as `<@{ $user }>`,
  `<t:{ $time }:R>`, custom emoji, links and custom IDs, while Discord's
  clients lay out mixed-direction text on their own. Turn them back on
  with the new `Locales::isolating(true)`, or isolate single values
  with `format::isolate`.
- **Breaking:** component waits built from a handler's context
  (`Ctx::wait_for_component`, `Ctx::collect_components`,
  `ReplyHandle::wait_for_click`, `ReplyHandle::clicks`) are registered
  at the `.await` or `stream()`, with every filter set by then, instead
  of when they are created. A click that arrived while `.user()`,
  `.only_invoker()` or `.filter()` was still being set could be taken
  without the filter, such as another user's click on a wait meant for
  the invoker. Clicks before the registration go to the handlers; the
  timeout still counts from the creation. The docs now point out that a
  wait by custom ID takes the clicks on every message with that ID, and
  the examples wait on the sent message.
- **Breaking:** `EventCtx::collect` holds at most `COLLECT_CAPACITY`
  (256) events its collector has not taken yet. A matching event that
  finds it full ends the collection; `CollectStream::overflowed` tells
  this end apart. It used to buffer without bound.
- `EventCtx::collect` counts its timeout from the call that started the
  collection, as the wait is registered then; it used to start at the
  `.await` or `stream()`.
- **Breaking:** `EntitlementExt::is_test` now goes by the entitlement
  type only (`TEST_MODE_PURCHASE`). It used to count every entitlement
  without a start date as a test, which marked every entitlement read
  from a webhook event (those carry no dates) as one.
- **Breaking:** `EntitlementExt::is_guild_subscription` is true only for
  an entitlement with a `guild_id` and no `user_id`. A user's entitlement
  can name the guild it was bought in and used to count as a guild
  subscription.
- **Breaking:** awaiting `OAuth::exchange` without a redirect URI (on
  the client or the exchange) now fails with `HttpError::InvalidBody`
  before sending, instead of spending the single-use code on a request
  Discord rejects.
- **Breaking:** a token response whose `token_type` is not `Bearer`
  (compared ignoring case) fails with the new
  `HttpError::UnsupportedTokenType` instead of producing a grant whose
  token `OAuthHttp` would send as a bearer token.
- **Breaking:** `SendWebhookMessage` with both `thread` and
  `thread_name` fails with `HttpError::InvalidBody` before sending.
- `Route::recognize` (and so `Http::raw` and the REST proxy) classifies
  paths with a webhook token as `RouteKind::Webhook` and
  `POST /oauth2/token` and `POST /oauth2/token/revoke` as
  `RouteKind::OAuth`. Raw requests on webhook-token paths no longer carry
  the bot token, a `401` on them no longer starts the bot-token check,
  and they no longer count against the bot's global rate limit; the REST
  proxy forwards them without the bot token.
- **Breaking:** the owners of an application that belongs to a team, as
  read at start-up for `owners_only` commands (`Capabilities::owners`),
  are the team's owner and its accepted members with the admin or
  developer role. Every accepted member used to count, so a read-only
  member, who may only view the application in the Developer Portal,
  could run owner commands such as the `register` and `servers`
  built-ins. `ClientBuilder::owners` documents the rule and still
  sets the list explicitly.
- **Breaking:** context-menu and entry point commands read their
  translations from keys of their own: `user-cmd-<name>-name` for a user
  menu, `msg-cmd-<name>-name` for a message menu and
  `entry-cmd-<name>-name`/`-desc` for an entry point, instead of
  `cmd-<name>-name`. Discord lets a slash command and menus share a
  name, and they used to read the same key (the `/report` command and a
  `Report` message menu both took `cmd-report-name`), so one
  translation applied to both. Slash command keys are unchanged; rename
  the menu keys in your Fluent files. The new
  `rda_model::command::localization_prefix` gives the prefix of each
  kind; `i18n!` makes no structs for the new prefixes and
  `rda i18n check` treats them like `cmd-` keys.
- **Breaking:** a subcommand can no longer carry settings that Discord
  applies only to a whole command (default member permissions,
  contexts, installation types, the age restriction). They used to be
  dropped without a word when the command became a subcommand, so a
  subcommand declared with `default_permissions = BAN_MEMBERS` was shown
  to everyone. `#[group]` now fails to compile when a listed subcommand
  or nested group sets `guild_only`, `nsfw`, `default_permissions`,
  `contexts` or `install`, and `CommandSpec::validate` (run when the
  client is built, so it covers `GroupBuilder`) rejects a definition
  whose subcommand was made from a command with such settings. The new
  `CommandSpec::has_top_level_settings` tells whether a command has
  them. Move the settings to the top-level command.
- **Breaking:** the `GatewayIntegration` variants that
  `INTEGRATION_CREATE` and `INTEGRATION_UPDATE` carry no longer have a
  `user` field. Discord leaves the user out of these events, and the
  external connection variant (Twitch, YouTube) required it, so such an
  event failed to parse and was lost. Fetch the guild's integrations over
  REST where the user who added one is needed.
- **Breaking:** `rda_model::gateway::GuildMembersChunk::not_found` is
  now `Option<Vec<Id<UserMarker>>>` instead of
  `Option<Vec<RawValue>>`. IDs Discord echoes back as JSON numbers
  (because the request sent them as numbers) read as user IDs too.
  `rda::members::MemberChunks::not_found` yields `UserId` values instead
  of `&RawValue`.
- **Breaking:** `rda_model::gateway::Activity::buttons` is now
  `Option<Vec<ActivityButton>>` instead of `Option<Vec<RawValue>>`.
  The new `ActivityButton` reads the button labels Discord sends to bots
  (`Label`), the `{label, url}` objects clients send (`Link`), and keeps
  any other value as `Unknown`, so an unexpected shape never fails a
  presence; `label()` and `url()` read either form.
- **Breaking:** `rda_model::gateway::InviteCreate::target_application`
  is now `Option<PartialApplication>` instead of `Option<RawValue>`. The
  new `rda_model::gateway::PartialApplication` requires only `id`; its
  other documented fields (name, icon, description, flags, ...) are
  optional, and unknown keys are kept with `retain-unknown`.
- **Breaking:** `rda_model::gateway::RateLimited::meta` is now
  `RateLimitMetadata` instead of `RawValue`: `RequestGuildMembers` with
  the typed `RequestGuildMembersRateLimit` (`guild_id`, `nonce`) for a
  refused member request, or `Unknown` with the metadata of any other
  shape as Discord sent it. `RateLimited::request_guild_members()`
  returns the member request metadata only for opcode 8.
- **Breaking:** `rda_model::gateway::VoiceChannelEffectSend::sound_id`
  is now `Option<Id<SoundboardSoundMarker>>` instead of
  `Option<RawValue>`. Discord sends it as a string or a JSON number; both
  read as the ID, which serializes as a string.
- **Breaking:** `rda_model::gateway::VoiceChannelEffectSend::emoji` is
  now `Option<MessageReactionEmoji>` instead of `Option<guild::Emoji>`.
  The guild emoji type requires an ID, so an effect with a Unicode emoji,
  which Discord sends with `"id": null`, failed to parse and the whole
  event was lost. Read the ID with `emoji.id` (an `Option`) and the
  character or custom name with `emoji.name`.
- **Breaking:** `rda_model::message::Poll::results` is now
  `Option<PollResults>` instead of `PollResults`. Discord leaves the
  results out of some responses where it did not fetch them, and a
  message whose poll had no `results` failed to parse, so the whole
  message (or `MESSAGE_CREATE`/`MESSAGE_UPDATE`) was lost. `None` means
  unknown results, not zero votes; ended polls always carry them. Read
  them with `poll.results.as_ref()`. The cache keeps the vote counts it
  had for a poll when an update arrives without results
  (`CachedPoll::poll.results` is then `None`).
- **Breaking:** `rda_model::channel::ThreadMember::id` is now
  `Option<ChannelId>` instead of `Id<GenericMarker>`, and
  `ThreadMember::user_id` is now `Option<UserId>` instead of `UserId`.
  Discord leaves both out of the bot's member object inside each thread
  of `GUILD_CREATE`, so a guild with a thread the bot had joined failed
  to parse and the whole `GUILD_CREATE` was lost. They are present in
  thread member lists such as `THREAD_LIST_SYNC` and the REST thread
  member endpoints; read them with `if let Some(id) = member.id` (no
  `.cast()` is needed any more). `gateway::ThreadMemberUpdate` and
  `gateway::ThreadMemberWithPresence`, which Discord always sends with
  both IDs, keep them as plain `ChannelId` and `UserId`.
- **Breaking:** `rda_model::guild::Guild::stickers` is now
  `Option<Vec<GuildSticker>>`: `None` when the guild object has no
  `stickers` key, which Discord documents as optional, instead of an
  empty list. Migration: read it with `guild.stickers.as_deref()
  .unwrap_or_default()` where a slice is needed. The guild metadata a
  cache holds has `stickers: None`; the stickers are in their own map.
- **Breaking:** `joined_at` of `rda_model::guild::GuildMember`,
  `gateway::GuildMemberAdd` and `gateway::PartialMember` is now
  `Option<Timestamp>` instead of `Timestamp`. Discord sends `null` for a
  member invited as a guest, so a `VOICE_STATE_UPDATE` with a guest
  member (and any message, chunk or guild carrying one) failed to parse
  and was lost. `None` means the member has no join time. Migration:
  read it with `if let Some(joined) = member.joined_at`. The Redis
  projection now stores a member update whose join time is unknown
  instead of skipping it.
- **Breaking:** `max_members`, `max_video_channel_users`,
  `max_stage_video_channel_users` and `premium_subscription_count` of
  `rda_model::guild::Guild`, `guild::GuildWithCounts` and
  `gateway::AvailableGuild` are now `Option<i64>` instead of `i64`,
  `widget_enabled` is `Option<bool>` instead of `bool`, and the
  deprecated `region` is `Option<Str>` instead of `Str`. Discord
  documents these as optional: a guild object without them read as a
  limit of 0, no boosts and a turned-off widget, and a guild whose region
  was `null` failed to parse, losing the `GUILD_UPDATE` or REST
  response. `None` means unknown. Migration: read them with
  `guild.max_members` as an `Option`, e.g.
  `guild.widget_enabled.unwrap_or(false)` where a plain value is needed.
- **Breaking:** `flags` and `public_flags` of `rda_model::user::User`,
  `user::UserPii` and `gateway::UserWithMember` are now `Option<i64>`
  instead of `i64`. Discord documents both as optional; a user object
  without them read as `0`, which claimed the user had no flags, and a
  current user (`GET /users/@me`) without them failed to parse. `None` means unknown. Migration: use
  `user.public_flags.unwrap_or(0)` where a plain bit set is needed.
- **Breaking:** `rda_model::message::Poll::expiry` is now
  `Option<Timestamp>` and `rda_model::guild::OnboardingPromptOption::
  description` is now `Option<Str>`. Discord documents both as nullable
  (`expiry` for polls that never end, which Discord does not create
  yet), and a `null` failed the whole message or onboarding response.
  Migration: read them as `Option`s, e.g. `if let Some(end) =
  poll.expiry`.
- **Breaking:** `rda_model::guild::BasicGuildMember::joined_at` and
  `rda_model::guild::PrivateGuildMember::joined_at` are now
  `Option<Timestamp>` (were `Timestamp`), like the other member types:
  Discord sends `null` for a member invited as a guest, and such a
  member failed to parse, so a resolved interaction member read as
  missing and `GET /users/@me/guilds/{guild.id}/member` failed. `None`
  means the member has no join time. Migration: match on the `Option`,
  e.g. `if let Some(joined) = member.joined_at`.
- **Breaking:** `rda_model::invite::GuildInvite::channel` and
  `rda_model::invite::GroupDmInvite::channel` are now
  `Option<InviteChannel>`, the webhook `name` fields
  (`rda_model::webhook::GuildIncomingWebhook`, `ChannelFollowerWebhook`
  and `ApplicationIncomingWebhook`) are now `Option<Str>`, and
  `rda_model::lobby::LobbyMember::flags` is now `Option<i64>`. Discord
  documents the invite channel and the webhook name as nullable and a
  lobby member's flags as optional; a `null` (or missing flags) failed
  the whole invite, webhook list or lobby. Migration: read them as
  `Option`s, e.g. `webhook.name.as_deref().unwrap_or("")` or
  `member.flags.unwrap_or(0)` where unknown flags may count as none.
- **Breaking:** `rda_model::message::MessageEmbed::kind` and
  `MessageEmbedProvider::name` are now `Option<Str>` (were `Str`), and
  `MessageEmbedField::inline` is now `Option<bool>` (was `bool`).
  Discord documents all three as optional, and link previews and embeds
  from other bots and webhooks leave them out; such an embed failed the
  whole message (`MESSAGE_CREATE`, `MESSAGE_UPDATE`, fetched messages
  and search results). `None` means Discord left the field out, and it
  is written back left out. Migration: compare with
  `embed.kind.as_deref() == Some("rich")`, read the provider name with
  `provider.name.as_deref()`, and use the new
  `MessageEmbedField::is_inline` for Discord's default of `false`.
- **Breaking:** `rda_model::message::MessageReference::kind` is now
  `Option<MessageReferenceType>` (was `MessageReferenceType`). Discord
  documents the type as optional, meaning a plain reference when unset,
  and a reference without it failed the whole message. Migration: use
  the new `MessageReference::reference_type`, which reads a missing type
  as `MessageReferenceType::Default`.
- **Breaking:** `rda_model::invite::InviteGuild::premium_subscription_count`
  is now `Option<i64>` (was `i64`), and `pending` of
  `rda_model::guild::BasicGuildMember` and `guild::PrivateGuildMember`
  is now `Option<bool>` (was `bool`). Discord documents the boost count
  and `pending` as optional and leaves `pending` out outside `GUILD_`
  events; an invite guild without the count failed the whole invite, and
  a member without `pending` failed the current member response and read
  a resolved interaction member as missing. Migration:
  `guild.premium_subscription_count.unwrap_or(0)` and
  `member.pending.unwrap_or(false)` where a plain value is needed.
- **Breaking:** `flags` (now `Option<i64>`) and `flags_new` (now
  `Option<Str>`) of `rda_model::application::Application`,
  `application::BasicApplicationResponseWithBot`,
  `application::PrivateApplication`, `invite::InviteApplication` and
  `guild::IntegrationApplication` were `i64` and `Str`. Discord
  documents an application's flags as optional, and documents only the
  ID, name, icon, description and bot of an integration's application;
  a partial application without flags failed the whole message, invite,
  `INTEGRATION_CREATE`/`INTEGRATION_UPDATE` or integrations list.
  `None` means unknown, not "no flags". Migration:
  `application.flags.unwrap_or(0)` and
  `application.flags_new.as_deref()` where needed.
- **Breaking:** `rda_model::guild::Emoji::available` and
  `guild::GuildSticker::available` are now `Option<bool>` (were `bool`).
  Discord documents both as optional; a missing flag read as `false`,
  which called a usable emoji or sticker unavailable. Migration: use the
  new `Emoji::is_available` and `GuildSticker::is_available`, which read
  a missing flag as usable.

- **Breaking:** `rda_model::gateway::GuildMemberUpdate::deaf`, `mute`,
  `pending` (now `Option<bool>`) and `flags` (now `Option<i64>`) are
  `None` when Discord leaves them out of the event, instead of reading
  as `false` and `0`. Migration: use `update.deaf.unwrap_or(false)` (or
  the previously known value) where a plain value is needed.

- **Breaking:** closures are no longer plugins through
  `ClientBuilder::plugin`; add them with the new
  `ClientBuilder::plugin_fn` (and `App::plugin_fn` inside a plugin).
  `Plugin` lost its hidden `is_closure` method, so implementing the trait
  needs only `build` (and optionally `name`). Closure plugins keep their
  behaviour: they are named after the enclosing function and may share
  that name. Migration: replace `.plugin(|app: &mut App| ..)` with
  `.plugin_fn(|app: &mut App| ..)`.
- **Breaking:** `Config` and `ConfigWatch` left the prelude: the names
  clash with a bot's own configuration type. Import them from
  `rda::config`.
- **Breaking:** `Select::min` and `Select::max` replace
  `Select::values(min, max)`, and `Select::string(id).options(..)`
  replaces `Select::strings(id, options)`.
- **Breaking:** the modal inputs set their ranges with one setter per
  bound, like `Select`: `CheckboxGroup::min` and `CheckboxGroup::max`
  replace `CheckboxGroup::values(min, max)`, `FileUpload::min` and
  `FileUpload::max` replace `FileUpload::files(min, max)`, and
  `TextInput::min_length` and `TextInput::max_length` replace
  `TextInput::length(min, max)`. Either bound can now be set alone,
  leaving the other at Discord's default.
- **Breaking:** `rda::interaction::Interaction` is renamed to
  `rda::interaction::IncomingInteraction`, so it no longer shares its
  name with the data object `rda_model::interaction::Interaction`. It is
  the received interaction with its responder, taken by handlers that
  use the raw interaction instead of `Ctx`. Migration: replace
  `use rda::interaction::Interaction` and `interaction: Interaction`
  parameters with `IncomingInteraction`; nothing else changes.
- **Breaking:** `rda::event::Event`, `rda::interaction::ctx::Entry` and
  `rda::interaction::resolved::FileTypes` are sealed. They stay usable as
  bounds (`fn f<E: Event>()`), and `Event::KINDS` and
  `Event::from_dispatch` stay public; the internal items (how an event is
  made from a cache or client payload, and how a context is converted
  into a handler's first parameter) moved to private supertraits and are
  no longer part of the public API. `rda::event::ClientSignal` is no
  longer public. `Entry` and `FileTypes` are now documented instead of
  hidden. None of these traits can be implemented outside RDA.
- **Breaking:** message flags are typed. `Reply::flags` and
  `ReplyBuilder::flags` take `MessageFlags` instead of `i64`; the
  `flags` fields of `Message`, `BasicMessage`, `MinimalContentMessage`,
  `SearchMessage`, `LobbyMessage`, the gateway `MessageCreate` and the
  cached message, and the `flags` setters of the message, webhook and
  interaction request bodies use it too. The constants
  `rda_http::builders::EPHEMERAL` and `IS_COMPONENTS_V2` are removed.
  Migration: `.flags(4)` becomes `.flags(MessageFlags::SUPPRESS_EMBEDS)`,
  `message.flags & 32 != 0` becomes
  `message.flags.contains(MessageFlags::HAS_THREAD)`;
  `MessageFlags::from_bits_retain(raw)` and `.bits()` convert raw values.
- **Breaking:** the answers of a handler return an awaited builder and a
  handle to the sent message. `Ctx::reply`, `Ctx::followup`,
  `ComponentCtx::update`, `ModalCtx::update` and `ErrorCtx::reply` now
  return `rda::interaction::ReplyBuilder`: chain `.ephemeral()`,
  `.embed(..)`, `.component(..)`, `.file(..)`, `.mentions(..)` and the
  other `Reply` options on it, then `.await` it. A `Reply` value is still
  accepted, so `ctx.reply(Reply::new().content("x").ephemeral())` keeps
  working next to `ctx.reply("x").ephemeral()`. Awaiting gives a
  `rda::interaction::ReplyHandle` instead of `Option<Message>` (and
  instead of `()` for `ErrorCtx::reply`), the same for slash commands,
  components, modals and prefix commands: `handle.edit(..)`,
  `handle.delete()`, `handle.message()` (the message, fetched when
  Discord did not return it), `handle.fetch()` and `handle.followup(..)`.
  It knows the 15 minute limit of the interaction token: afterwards a
  public reply is changed with the bot token, and an ephemeral one fails
  with the new `ResponseError::TokenExpired`. `Responder::reply`,
  `Responder::followup` and `Responder::update` return a `ReplyHandle`
  too, as do `Ctx::reply_view` and `Ctx::reply_persistent_view`.
  Migration: code that only awaited an answer does not change; replace
  `ctx.reply(..).await?.ok_or_else(..)?` (or a match on the `Option`)
  with `ctx.reply(..).await?.message().await?`, and edit or delete
  through the handle instead of the `Message`.
- `rda-test`: `TestBot` answers the requests a `ReplyHandle` makes
  (fetching, editing and deleting the original response and followups by
  ID) and records them; `TestOutcome::edits` and `TestOutcome::deleted`
  inspect them.
- `ReplyHandle::message` lets `Ctx::reply_persistent_view` schedule the
  expiry of a View sent as the body of an HTTP-mode response, which was
  skipped before because the message was unknown.
- **Breaking:** the endpoint methods of `rda_http::client::Http` (one per
  Discord REST operation, generated or hand-written) moved to the new
  `rda_http::client::Api` view returned by `Http::api()`. Add `.api()`
  before the call: `http.create_message(channel, body)` becomes
  `http.api().create_message(channel, body)`. This includes
  `create_interaction_response(_with_callback)`, the original response and
  followup message methods, `list_skus`, `bulk_update_guild_roles`,
  `bulk_update_guild_channels` and
  `update_application_role_connections_metadata`. `Http` keeps its
  configuration, raw requests and multi-request helpers (the pagers,
  `sync_commands`, `create_test_entitlement`, ...). `Api` is `Copy` and
  borrows the client; the requests it returns borrow the client, not the
  view, so they can still be stored and awaited later. A new Discord
  operation can no longer collide with a method of `Http`.
- **Breaking:** the features that expose the event source API carry the
  `unstable-` prefix, like `unstable-event-source` itself, and the
  `rda-nats` and `rda-kafka` crates are documented as unstable: all of
  them may change in a minor release until they are stabilized.

  | Crate | Old feature | New feature |
  |---|---|---|
  | `rda` | `broker` | `unstable-broker` |
  | `rda` | `nats` | `unstable-nats` |
  | `rda` | `kafka` | `unstable-kafka` |
  | `rda-redis` | `broker` | `unstable-broker` |
  | `rda-gateway` | `conformance` | `unstable-conformance` |

  `rda-test`'s `replay` keeps its name: it uses the event source only
  internally, and none of its types appear in `rda_test::replay`.
- **Breaking:** a shard whose connection keeps failing the same way no
  longer stops for good. When the reconnect budget runs out (the same
  failure five times in ten minutes, or an unknown close code three
  times), the shard logs an error, stays offline for 30 minutes
  (`rda_gateway::shard::governor::BUDGET_EXHAUSTED_BACKOFF`, on the
  client's clock, cut short by shutdown) and then starts over with a new
  session and a fresh escalation window; identifies still go through the
  identify queue and the session start gate. The governor reports this
  as `Plan::budget_exhausted` instead of
  `CloseAction::Fatal(FatalReason::ReconnectBudgetExhausted)`, and the
  `FatalReason::ReconnectBudgetExhausted` variant is removed. Close codes
  no retry can fix (4004, 4010-4014) and
  `FatalReason::SessionStartsExhausted` still stop the shard.

- `rda-voice`, `rda-cli` and `rda-proxy` are released with the other
  crates, with the same version, licenses and docs.rs metadata.
- Switches that are off by default and only ever turned on take no
  argument, like `ClientBuilder::strict_accessibility()` and
  `ClientBuilder::allow_mass_identify()` already did:
  `ClientBuilder::preflight()`, `HttpBuilder::strict_accessibility()`,
  `SessionStartGate::allow_mass_identify()`, `NodeConfig::secure()`
  (rda-lavalink) and `VoiceBuilder::receive()` (rda-voice). Settings that
  are on by default, or mirror a Discord field, keep their `bool`.
- Hooks of generated code are no longer reachable from the public
  modules: `rda::interaction::command::{subcommand_at,
  unknown_subcommand, param}`, `component::{split_custom_id,
  parse_segment}`, `ctx::{require_interaction, take_interaction}`,
  `modal::{submitted_text, required_text, optional_text}`,
  `prefix::param`, `autocomplete::withhold_suggestions`,
  `jobs::unsupported_version`, `error::{UserError, UserErrorFromText,
  UserErrorFromMessage}`, `Ctx::{command_cooldown,
  command_concurrency}`, `Client::serve` and
  `rda_http::request::{parse_json, join, segment}`. The macros reach
  them through `__private`, which is not covered by semver.
- Hand-written builders take typed values instead of raw ones:
  `Container::accent_color` and the embed builder's `RichEmbed::color`
  take `impl Into<Color>` (a `Color` constant or a `u32` such as
  `0x5865F2_u32`; `RichEmbed::color` took an `i64` before), and
  `Reply::mentions`, `Reply::default_mentions` and
  `ClientBuilder::allowed_mentions` take an `AllowedMentions` instead of
  the generated `MessageAllowedMentionsRequest`.
- Renamed types whose names clashed with other public types:
  `rda_model::guild::Permissions` (Discord's `PermissionsResponse`, the
  answer of the command permission endpoints) is now
  `rda_model::guild::PermissionsResponse`, next to the
  `rda_model::permissions::Permissions` bit set;
  `rda_model::utils::args::Token` is now `ArgToken`, next to the bot
  token `rda_model::secret::Token`;
  `rda_gateway::dispatch::EventParseError` is now `DispatchParseError`,
  next to the `rda::event::EventParseError` event;
  `rda_gateway::shard::outbound::CommandError` (re-exported as
  `rda::client::CommandError`) is now `GatewayCommandError`, next to the
  slash command definition error `rda_model::command::CommandError`;
  `rda::interaction::cooldown::Scope` is now `CooldownScope`;
  `rda::tasks::Scope` and `rda::tasks::Misfire` are now `TaskScope` and
  `TaskMisfire`, next to `rda::interaction::scope::Scope` and
  `rda::jobs::Misfire`.
- `rda_base::time::millis` is removed (also from `rda::prelude`): use
  `ms`, which is the same function. Duration expressions in macro
  attributes use `ms(..)` as well.
- `rda_store`: the records backends return and the growable enums are
  `#[non_exhaustive]` (`KvEntry`, `Lease`, `NewJob`, `ClaimedJob`,
  `JobInfo`, `DeadJob`, `Retry`, `AttemptError`, `JobPriority`,
  `JobState`, `Enqueued`), so later releases can add fields and
  variants. Backends build them with the new constructors and setters
  (`KvEntry::new`, `Lease::new`, `ClaimedJob::new`, `JobInfo::new`,
  `DeadJob::new`, `AttemptError::new`); `Expect` stays exhaustive.
- More public types are `#[non_exhaustive]`: `rda::event::{ChannelHidden,
  ChannelRevealed}`, `rda::interaction::autocomplete::Suggestion`,
  `rda::interaction::command::{Focused, OptionError}`,
  `rda::helpers::overwrites::OverwriteTarget`, `rda::plugin::Toggle`,
  `rda_base::time::ClockJump` (new `ClockJump::new`),
  `rda_cache::EventPosition`, `rda_gateway::pipeline::budget::BudgetFull`,
  `rda_gateway::source::conformance::TestConsumer` (new
  `TestConsumer::new`), `rda_http::commands::RegisteredCommand` (new
  `RegisteredCommand::new`), `rda_http::route::RouteKey` (new
  `RouteKey::new`), `rda_http::ratelimit::TooMany` (new `TooMany::new`),
  `rda_http::client::Body` (new `Body::new`),
  `rda_http::monetization::EntitlementOwner`,
  `rda_model::command::CommandError`, `rda_model::sku_lock::SkuLockError`,
  `rda_rt::timer::Deadline` and `rda_test::bot::Response`. Match them with
  `..` or a wildcard arm and build them with their constructors.
- `rda_lavalink::model::filters`: `Timescale`, `Oscillation`, `Rotation`,
  `ChannelMix` and `LowPass` are `#[non_exhaustive]` and have `new`
  constructors (`Timescale::new(1.2, 1.2, 1.0)`); `Timescale` and
  `ChannelMix` implement `Default` (no change to the sound). `Karaoke`,
  which could not be built outside the crate, gains `Karaoke::new`.
- `rda_rt::timer::TimerService` keeps its timers in a timer wheel of its
  own instead of a delay queue plus a map: a waiting timer costs about
  40 bytes of heap instead of about 160, and insert, reset and cancel
  take a short lock on the shard instead of a message to its task
  (20-80 ns each instead of 300-380 ns, measured with 1,000,000
  timers). Behaviour is unchanged.
- The framework's public bounds are `MaybeSend`/`MaybeSync` instead of
  `Send`/`Sync` (`Command`, `Component`, `View`, `Middleware`, handler
  closures and futures, `Extract`, router states). They mean the same on
  native targets and nothing on `wasm32`, where the REST client and
  handler futures are not `Send`.
- On `wasm32`, `rda::Error` converts from any `std::error::Error`
  (`rda::error::ErrorSource`), including JavaScript errors that are not
  `Send`.

- The `http-mode` feature of `rda` no longer enables `gateway`: an
  HTTP-interactions-only bot builds with `default-features = false,
  features = ["http-mode"]` and contains no gateway client. The command
  and component framework moved behind a new `framework` feature, which
  both `gateway` and `http-mode` enable (and the defaults include), so
  existing feature sets keep compiling. Without `gateway`, event
  handlers, prefix commands, tasks, jobs, collectors and awaited modals
  are not compiled. `IntoCommands`, `IntoComponents` and `BuildError` are
  also exported from `rda::http_mode`.
- **Breaking (unstable broker API):** `RedisBroker::publish` returns the
  stream entry IDs of the published envelopes. A worker no longer
  applies an external source's `READY` to its cache's guild list; the
  proxy's per-partition guild lists do that. `rda-proxy gateway` resumes
  a saved session only together with the cache snapshot saved with it,
  so the first start after the upgrade identifies.
- The `unstable-broker` feature of `rda` enables the cache's snapshot support.
- The `queue` label of the job metrics is the job queue's name
  (`default`) instead of the store queue (`rda:jobs`); the gauges are
  reported per queue.
- **Breaking:** `Ctx::check_cooldown` is `async`, so it can count
  shared cooldowns in the store: add `.await`.
- The health server answers `/metrics` (on loopback, or anywhere with
  `metrics_public`) instead of `404`. `rda-proxy`'s `/metrics` output
  has `# HELP` lines and lists the labels of `rda_rest_requests_total`
  in catalog order (`route`, `method`, `status`), as the bot does.
- **Breaking:** `Ctx::locale` and `Ctx::guild_locale` return
  `Option<&Locale>` instead of the raw tag; `Locale::value()` gives the
  tag. An unknown tag is kept in `Locale::Unknown`, and a value that is
  not a string is `None`.
- **Breaking:** `LocalStore` files use format version 3 (dead jobs and job
  priorities). A file written by an earlier version is refused when opened,
  with an error naming both versions; nothing in it is changed. There is
  no migration: start from a new file.

- **Breaking:** `Ctx::interaction` returns `Option<&Interaction>`: `None`
  for a prefix command use, which has no interaction, instead of
  panicking. It replaces `Ctx::try_interaction`. `Ctx::into_interaction`
  returns `Result<Interaction, Ctx>` and gives the context back for a
  prefix use. In a slash-only command,
  `ctx.interaction().ok_or_else(Error::needs_interaction)?` answers the
  user if the command is ever reached from a message. `ComponentCtx`,
  `ModalCtx` and `AutocompleteCtx` always answer an interaction and
  gain their own `interaction()` that returns it directly.
- `rda_test::gateway::FakeGateway::accept` skips a connection whose
  WebSocket handshake fails and waits for the next one, instead of
  returning the error. A shard that gave up on a stalled attempt no longer
  makes the test fail when its retry arrives.

- **Breaking:** `PresenceUpdate` is an update event like `GuildUpdate`: it has `old`
  (the cached presence, with presence caching on) and `new` instead of
  `payload()` and `into_payload()`; fields still read through `Deref`.
- Autocomplete requests of a registered command now run its cheap
  built-in checks before the completer: required user and bot
  permissions, `owners_only`, `requires_sku` and the `check` functions of
  the command and its groups. A user who may not run the command gets an
  empty list (never an error message), so an owner-only command's
  suggestions no longer leak. Cooldowns and concurrency limits still do
  not apply to autocomplete.
- **Breaking:** `Redirect::verify` refuses a redirect without an `iss`
  parameter with the new `RedirectError::MissingIssuer`: Discord sends
  `iss=https://discord.com` with every authorization response.
  `Redirect::allow_missing_issuer` accepts a missing one again, for apps
  behind a proxy that strips it.
- Prefix commands honour a server's command permission overwrites
  (Server Settings > Integrations), which Discord applies only to the
  slash form: a prefix use is refused when any overwrite of the command
  or the application denies the user, one of their roles, `@everyone`,
  the channel, a thread's parent or all channels (Administrators pass;
  allow overwrites grant nothing from messages). The overwrites are read
  with the bot token, kept per server for a minute and refreshed on
  `APPLICATION_COMMAND_PERMISSIONS_UPDATE`; unreadable overwrites refuse
  the use. `PrefixConfig::command_permissions(false)` turns this off.

- **Breaking:** `ErrorCtx` also serves prefix command uses:
  `ErrorCtx::interaction` and `ErrorCtx::responder` return `Option`
  (`None` for a message). New `ErrorCtx::reply` answers either kind,
  `ErrorCtx::message` gives the invoking message and
  `ErrorCtx::command_name` the command.

- **Breaking:** `RequiredPermissions::sku` is replaced by
  `RequiredPermissions::skus()`, since a command can require several
  SKUs (its own and its groups').

- **Breaking:** `Entitlement::user_id` is an `Option`: an entitlement
  granted to a guild may come without a user, which failed to parse.
- Slash command options, resolved objects and context-menu targets are
  read from the typed interaction data. `Resolved::new` takes a
  `ResolvedData`; `Resolved::get` is replaced by typed lookups (`user`,
  `member`, `role`, `channel`, `message`, `attachment`) that return
  `Parsed` entries. `ResolvedChannel` moved to `rda-model` (still
  re-exported from `rda::interaction::resolved`), lost its `raw` field
  and gained `app_permissions` and `last_pin_timestamp`. New
  `Options::from_data`, `Options::data` and `Ctx::command_data`. A
  resolved entry RDA cannot read gives the option error "could not be
  read" while the other options still work.
- Component clicks and modal submissions are read from the typed data
  too: `ComponentCtx::data` and `ModalCtx::data` expose it, and select
  values, text inputs, radio groups, checkboxes and file uploads read
  as before.
- **Breaking:** `oneOf` fields in generated request bodies are typed
  instead of `RawValue`. Message component lists (message create and
  edit, webhook and interaction message bodies, action rows, containers,
  section accessories) take `builders::component::Component`, and modal
  components take `builders::modal::ModalComponent`. Command options use
  the new `api::ApplicationCommandOptionRequest` and
  `api::SubcommandOptionRequest`, auto moderation actions
  `api::AutoModerationActionRequest`, autocomplete data
  `api::AutocompleteCallbackData`, modal label children
  `api::LabelInputForModalRequest` and mentionable select defaults
  `api::MentionableDefaultValueRequest`; each has a `Raw(RawValue)`
  variant for shapes RDA has no type for, and setters accept anything
  that converts into the union. Request `nonce` fields take
  `rda_model::message::Nonce`.
- `ErrorKind::MissingPermissions` now carries the missing permissions
  and who lacks them (`PermissionHolder::{User, Bot}`), so error handlers
  can answer without parsing the message. Discord's error 50013 does not
  name the permissions; it reports an empty set.

- `EntitlementEvents` attached to a client now runs reconciliation
  hourly by default (`DEFAULT_RECONCILE_INTERVAL`); turn it off with
  the new `no_reconciliation`. It is the only source that delivers a
  change again after its handlers failed: the gateway never repeats an
  event, and the webhook receiver acknowledges events before their
  handlers run. The docs no longer promise redelivery by webhook
  retries.

### Fixed

- The REST rate limiter no longer keeps an entry for every route and
  bucket it has seen. Each interaction token, webhook token and OAuth2
  user is a bucket of its own, so a long-running bot's memory grew
  without bound; buckets whose window has ended are now dropped once
  there are a few thousand, and their routes are learned again.
- A global 429 on a webhook or OAuth2 bearer route no longer holds the
  bot's own requests: those routes are limited separately from the
  bot token, so only the route that got the 429 waits.
- A request whose string path parameter is empty (an emoji name, a
  webhook or interaction token) now fails with `HttpError::InvalidBody`
  before it is sent, instead of reaching another endpoint than meant:
  an empty emoji turned `/reactions/{emoji}` into `/reactions/`.
- A dispatch whose sequence number jumps far ahead no longer stalls the
  shard: the event tracker stepped over the skipped numbers one at a
  time, so a jump of billions kept the task busy long enough to miss
  heartbeats. A gap is now passed in one step.
- Lavalink nodes: opening the websocket times out after 10 seconds, a
  connection silent for two and a half minutes (a node sends stats every
  minute) counts as dead and is reopened, so players move to another
  node instead of going quiet, and the reconnect backoff is reset only
  once a session is ready. Messages over 4 MiB are refused.
- Voice connections: sends time out after 5 seconds and closing after 2,
  so a stalled TCP stream no longer blocks heartbeats or keeps a left
  call's task alive. Messages over 4 MiB are refused.
- Shared cooldowns declared on a group and on its subcommands no longer
  share one count. They were all stored under the top-level command's
  name, so a group's short cooldown refused its subcommands and one
  subcommand's long cooldown held its siblings. An unnamed shared
  command cooldown is now named after the command and its Rust type;
  renaming or moving the command's function starts its counts afresh.
- Credentials stay out of `Debug` output: request bodies with an OAuth2
  access token or a client secret (`BotAddGuildMemberRequest`,
  `PartnerSdkTokenRequest` and others), `Body` and `RawResponse` (which
  now show the length instead of the bytes) and `InteractionTarget`
  print `<redacted>` in their place. Recordings also replace the token
  in webhook URLs.
- Redis store: purging dead jobs deletes them in pages of 1,000 instead
  of one script over the whole dead set, which could block the server
  (and every lease, rate limit and broker read on it) for seconds. A
  key-value entry or lease with a very long TTL (`Duration::MAX`) no
  longer reads back as corrupt. On Redis Cluster, an enqueue the client
  sent again after a lost reply reports its job created instead of an
  error.
- The OAuth2 redirect decoder kept `%+1` as the byte 0x01: a percent
  escape is now decoded only when both characters are hex digits.
- A prefix command's channel argument no longer resolves a channel the
  member may not see while the cache cannot yet tell their permissions
  (roles or overwrites not cached, a message without its member); it
  counts as not found. Without a cache the channel is resolved as
  Discord returns it.
- `timestamp_window` of `HttpBot` and the webhook events listener is
  capped at five minutes, so a captured request cannot stay valid for
  days and the replay record no longer grows with an absurd window.
- A handler's panic breaker forgets its trips after an hour without
  one, so a single early burst of panics no longer keeps later trips at
  the longest cooldown.
- Redis broker: the overview now says that a partition is handed over
  after half a lease TTL even with events in flight, which the new
  owner then handles again; clones of a consumer with an explicit name
  share its partitions.
- The built-in HTTP server (interactions, webhook events) stops keeping
  connections alive once three quarters of its 256 connection slots are
  taken, so idle keep-alive connections cannot leave no room for
  Discord's requests.
- `rda-postgres`: a URL that names `sslmode=prefer` fails to connect
  with an error that says to use `require` or `disable`, instead of
  connecting without TLS.
- Command macros refuse names with combining marks of the generic
  combining blocks (such as U+0345), which Discord refuses at
  registration.
- A file that contains every multipart boundary the client can choose
  from (there are now eight) fails with an error that says so, instead
  of "the message body cannot carry files".
- `rda-proxy` remembers a Cloudflare ban: until it ends, requests other
  than interaction responses are refused with `x-rda-proxy: ratelimited`
  and the time left, instead of being sent on and prolonging the ban.
- An interaction still waiting for a free handler slot when the bot
  shuts down gets the short "something went wrong" note instead of
  failing without a word in Discord.
- A READY larger than the gateway message limit stops the shard with
  the new `FatalReason::ReadyTooLarge`, which says to raise
  `ShardOptions::max_message`. The shard used to wait for the READY it
  had dropped, time out and identify again, spending a session start on
  every round.
- A compressed gateway message that decompresses to more than 16 times
  the message limit (at least 512 MiB) counts as a broken stream and the
  connection is replaced, instead of keeping the shard's task busy
  decompressing bytes it then drops.
- A 429's wait is capped at one hour, so a broken proxy reporting an
  absurd `retry_after` can no longer close a bucket or the global gate
  until the process restarts.
- A failing or panicking component or modal handler is logged and
  reported under its route label (the registered custom ID prefix), no
  longer under the full custom ID, which can carry signed flow state and
  user input.
- `channel::Threads` reads a response without `has_more` (as `false`)
  and without `threads` or `members` (as empty lists). List Active
  Guild Threads documents only `threads` and `members`, so a response
  that leaves the flag out no longer fails `guild.active_threads(&ctx)`
  and the guild refresh that restores a cached guild over REST.
- The count of `GUILD_CREATE`s a guild lost in a row is kept per bot
  instead of per shard: every shard of a gateway client counts into
  one `LostGuildCreates`, which also survives a live reshard, so a large
  guild that moved to another shard is still reported on its third lost
  `GUILD_CREATE` rather than starting over. The new
  `Stages::lost_guild_creates(counts)` shares the counts between the
  stages of several shards; `rda_gateway::pipeline::lost_guilds` is now
  public for processes that count outside the stages.
- A guild restored over REST (`Partial`) knows the bot's own voice
  state again: `helpers::refresh_guild`, and with it the client's
  refetch of suspect guilds and of lost `GUILD_CREATE`s, also sends
  `GET /guilds/{id}/voice-states/@me`. The bot's state is stored when
  it is in a voice channel and removed when Discord answers
  `Unknown Voice State`; any other failure of that request leaves the
  cached state alone and the rest of the refresh goes ahead. The new
  `GuildRefresh::with_current_voice_state(state)` carries it to the
  cache, which applies it only when nothing changed the guild during
  the fetch; the bot's own `VOICE_STATE_UPDATE` now counts as such a
  change.
- `rda-proxy gateway` counts lost `GUILD_CREATE`s too: an oversized
  or unparsable `GUILD_CREATE` marks the guild for a refetch as before
  and now also counts towards the third-loss `error` and
  `rda_gateway_guild_oversized_repeated_total{shard}` on its metrics
  port, with one count per guild across all the proxy's shards.
- The `Responder` no longer sends an initial response a second time
  after an ambiguous failure (a server error or a dropped connection)
  when the interaction is already past 2.8 seconds by Discord's clock:
  the time it spent reaching the bot (`age_at_receipt`, from the clock
  skew estimate) now counts toward that budget, as it already did for
  the automatic defer.
- A gateway client with an entitlement stream
  (`ClientBuilder::entitlement_events`) no longer waits ten seconds at
  shutdown and then reports handlers still running: the stream kept the
  client's REST client alive, whose background task shutdown waits for.
  The stream now lets go of the client's REST client and cache when the
  client stops.
- The guide's compatibility page lists every feature flag of `rda`
  (`memstats`, `persistent-views`, `flows`, `config-file`, `persist`,
  `cron`, `local-store`, `redis`, `postgres` and `tokio-postgres-07`
  were missing), and the deploying guide's limits describe `rda-voice`
  instead of saying there is no voice support.
- A job worker under a global limit (`Jobs::global_limit`) waited for
  its queue slot renewals without a time limit, so a store that stopped
  answering held up the whole worker, and the claims of its running jobs
  could lapse. Each slot renewal is now bounded by three fifths of the
  visibility since the slot was last renewed; a slot that cannot be
  renewed by then (or that another worker took) is given up, and the
  worker stops its most recently started jobs beyond the slots it still
  holds, so the queue no longer runs more jobs than its limit. The
  stopped jobs count as lost and run again once their claims lapse.
- `RealClock::boot` now counts the time the system spent suspended, as
  `Boot` promises: `CLOCK_BOOTTIME` on Linux and Android,
  `CLOCK_MONOTONIC` on Apple platforms and `QueryPerformanceCounter` on
  Windows. Before, it equalled `mono`, which stops during suspend on
  Linux and Apple platforms, so a process waking from suspend could take
  an expired lease for a valid one. `boot` never goes backwards and is
  never behind `mono`; on other targets (wasm32 included) it still
  equals `mono`.
- `rda_recording_dropped_total` is exported: it was written as a gauge,
  which the metrics registry ignores for a counter, so the series never
  appeared. It now grows with the recorder's dropped entries.
- With persisted sessions, a shard whose session lease was lost (the
  store reports it taken over, or no renewal succeeded for three fifths
  of `Persistence::lease_ttl`) kept running, so another process could
  start the same shard and events were handled twice. The client now
  stops that shard at once, ending its session with close code 1000 and
  saving nothing for it, logs the loss as an error and counts it in the
  new `rda_gateway_session_lease_lost_total{shard,reason}` metric. Once
  it holds the lease again (waiting while another process has it), it
  removes any session saved for the shard meanwhile and starts the shard
  with a new session. The other shards are not affected.
- `Api::trigger_typing_indicator` failed with a JSON error on Discord's
  usual answer, a 204 without a body. An empty 204 now reads as an
  empty object, so models whose fields are all optional parse from it.
- `ctx.guild()`, `CurrentGuild` and `Resolver::guild` returned a cached
  guild with empty `roles` and `emojis` and no `stickers`, while the same
  guild fetched over REST had them. The cached guild now has them filled
  in from the cache, through the new `GuildStructure::to_guild`.
- `MessageUpdate::old` was always `None`, although the message cache
  keeps the message before the edit. It now carries the cached message,
  like `MessageDelete::old`, when `CachePolicy::messages` is on.
  **Breaking:** the field is now `Option<Arc<rda::cache::CachedMessage>>`
  (it was `Option<Arc<MessageCreate>>`) and exists only with the `cache`
  feature.
- The log broker's `LogConsumer` (used by the NATS JetStream and Kafka
  brokers) no longer lets two workers deliver one partition at the same
  time when the partition moves. A worker giving a partition up released
  it as soon as no event it had handed out was still being handled, while
  its reader could still be in the middle of a batch (waiting for room in
  a full pipeline), and that reader went on handing out the rest of the
  batch after the release, while the new owner delivered the same events
  from the committed offset. The reader is now stopped at once, also
  between two events of a batch and while it waits for room, and the
  partition is released only after it has returned. The commit written at
  the release counts only the events actually handed out as delivered, so
  the rest of an interrupted batch reaches the new owner as a first
  delivery instead of a redelivery. The conformance suite gains a
  `handover` test for this case.
- The Redis broker's `RedisConsumer` keeps a partition's events in order
  when the partition moves to another worker. A worker could give a
  partition up while one of its blocking reads still listed it; Redis
  then handed that read the partition's next event, which stayed pending
  at the old worker while the new owner read the later events, so the
  event arrived last (or only after the partition moved again). A worker
  now keeps a partition until no read of it is outstanding and every
  event it delivered there was acknowledged, delivers events a late read
  returns for a partition it is giving up, and, for a while after taking
  a partition, claims older events pending at another consumer before
  delivering what it read. On taking a partition it also claims events
  left pending at itself from an earlier hold.
- The Redis broker's `RedisConsumer` no longer lets a slow event handler
  block a partition's handover indefinitely. A worker giving a partition
  up kept it until the read that returned its events had handed every
  one of them out, so a worker waiting for room in a full pipeline never
  released the partition, not even at the half-TTL deadline, and the new
  owner never got it. The worker now stops handing out a partition's
  events as soon as the partition belongs to another worker (or is lost
  or fenced), also between two events of a batch and while it waits for
  room; the events it did not hand out stay pending, with their delivery
  counts set back, and the new owner claims them in order before reading
  new ones. A partition stuck behind another partition's full pipeline is
  released just as quickly. The Redis suite now runs the `handover`
  conformance test.
- The `persist` module docs explain that a `LocalStore` supports only
  stop-then-start deploys (its file lock makes a second process fail to
  open it) and that overlapping deploys need a shared store such as
  Redis or PostgreSQL.
- With `persist_sessions`, cache snapshots and session records that are
  never used no longer stay in a `LocalStore` file for good: a snapshot
  is deleted when its session record cannot be saved (or when a later
  run has no cache), and every start purges the store's expired
  entries. The `SnapshotStore` docs no longer claim that expiry alone
  frees the space.
- With `persist_sessions`, a lease renewal that fails because the store
  is briefly unavailable is retried instead of giving the shard's lease
  up for the rest of the run. A lease is now given up only when the
  store reports it lost or no renewal was confirmed for 0.6 of the TTL,
  and that is logged as an error.
- With `persist_sessions`, a shutdown whose drain takes longer than
  the lease TTL saves the sessions again: the shard leases are now
  renewed from the moment they are taken until the sessions are saved,
  instead of only until shutdown began, so they no longer expire during
  the drain (or while startup waits for another shard's lease).
- `rda-proxy gateway` keeps its shards' session leases until the
  sessions are saved. Renewal used to stop when shutdown began, so a
  drain longer than the 30 s lease (the default `--shutdown-grace` alone
  is 30 s) let the leases expire and the sessions went unsaved; leases
  taken first could also expire while startup waited for a later
  shard's lease. A renewal Redis cannot answer is now retried every 3 s
  instead of at the next regular renewal, and a lease is given up (the
  proxy stops, and that shard's session is neither saved nor its lease
  released) only when Redis reports it lost or no renewal was confirmed
  for 18 s.
- `rda-proxy gateway` no longer leaves a cache snapshot behind when the
  session record that should point at it cannot be saved; it is deleted
  instead of waiting for Redis to expire it. A saved session record is
  now removed when the next start reads it, together with its snapshot,
  so a crash later in that run identifies instead of trying a resume
  from the old watermark.
- The `rda-proxy` binary failed to compile on its own (`cargo build -p
  rda-proxy`, `cargo install`): it uses `rda-gateway`'s cache support
  without turning on that crate's `cache` feature, which only the test
  dependencies enabled.
- `SnapshotStore::get` no longer reserves memory for the length a
  damaged manifest claims; a length larger than the manifest's chunks can
  hold fails with `StoreErrorKind::Corrupt` instead of aborting the
  process.
- Restoring a cache snapshot whose header has a damaged body length no
  longer tries to allocate that length (which aborted the process): the
  length is checked against what the stored bytes can decompress to
  first, and a damaged snapshot fails with `SnapshotError::Corrupt`.
  Item counts inside the body no longer reserve memory beyond a small
  bound either.
- A shard resuming a session from a store (`ShardOptions::resume`,
  `persist_sessions`) only connects to its stored resume URL when it is
  `wss://` on Discord's gateway domain (`discord.gg`) or on the same
  origin as the configured gateway URL; otherwise it identifies. A
  resume sends the bot token, so a tampered store could redirect it.
- A shard's watermark no longer passes events that are still running
  when more events are outstanding than its ring has slots (4096). The
  ring used to give up on the oldest of them, so a session saved at
  shutdown could resume after events that never finished and they were
  not replayed; such events are now tracked until they finish, and the
  watermark stays below the oldest. `Watermark::abandoned` counts the
  numbers the ring moved past.
- Select menu validation checks Discord's limits: placeholders up to 150
  characters, option labels, values and descriptions up to 100,
  `min_values` 0 to 25 and `max_values` 1 to 25 with the minimum not
  above the maximum (both default to 1), a string menu with 1 to 25
  options and at least `min_values` of them, and default values no
  fewer than `min_values`. In a modal, a select menu cannot be
  disabled, and `min_values` 0 needs the new `Select::optional` (sent
  as `required: false`); a text input's `min_length` must not exceed
  its `max_length`, which is at least 1. The limits are exported as
  `MAX_SELECT_OPTIONS`, `MAX_SELECT_PLACEHOLDER_CHARS` and
  `MAX_SELECT_OPTION_CHARS`.
- `u64`, `i64`, `usize` and `isize` message arguments beyond 2^53 are
  passed to Fluent as text, so they keep every digit; they used to be
  rounded through `f64`, which changed the last digits of snowflakes.
  Discord IDs (`Id<T>`) are now message arguments too, always as text.
- Rendering a persistent View with an action name too long for a custom
  ID no longer writes a store record before failing, and reports the
  action name instead of asking for a store when there is none.
- In-memory View IDs start at a random value per store, so the IDs of a
  restarted bot no longer tend to match the IDs on its old messages. The
  start used to depend only on the monotonic clock and the process ID.
- `Ctx::reply_view` closes the View again when its reply cannot be
  sent, instead of keeping an unreachable View open until its timeout.
  Failures to answer a click on a View are now logged as warnings
  instead of being dropped silently.
- The notes the interaction worker and in-memory Views send on their
  own (an expired or someone else's View, a handler that panicked or
  timed out) now use the client's translations; they used to come in
  the built-in English or German only.
- A submission of a modal opened with `Ctx::modal` that does not match
  the form's struct is now answered with the short ephemeral failure
  note before the error is returned; the user used to be left on
  "thinking…" since no handler receives such a submission.
- The `ModalCtx` that `Ctx::modal` returns sees the handler's shared
  values: `state` no longer fails, and `t` uses the client's
  translations.
- A finished `EventCtx::collect` stream lets go of its wait at once, so
  later matching events are no longer buffered for a collection nobody
  reads.
- A filter of `EventCtx::wait_for` or `EventCtx::collect` that panics no
  longer stops the shard's event processing: the panic is caught, logged
  and ends only that wait. Filters also run without the lock of the
  whole wait list, so a filter may start another wait.
- An event that the handler executor had no room for no longer reaches
  `EventCtx::wait_for` and `EventCtx::collect` again each time the
  pipeline offers it once more: a collection got duplicates, and the
  audit log entries kept for `EventCtx::audit_for` were stored twice.
- `HttpError`'s `Debug` output no longer includes raw response bodies,
  only their length: a failed OAuth2 token request or webhook request
  could print access, refresh or webhook tokens into logs.
- The `Debug` output of a generated union's `Unknown` variant hides the
  keys its known variants keep secret: a `Webhook` of an unknown type
  no longer prints its `token` and `url`.
- The `requires_sku` gate (`has_entitlement`) no longer grants a SKU
  whose entitlement has a `starts_at` or `ends_at` that is not a valid
  timestamp; it used to read such a date as no limit.
- A `TokenGrant`'s expiry is counted from when the token request was
  started, not from when the answer arrived after rate-limit waits, so
  it never ends after the real token.
- `OAuth::refresh` keeps the refresh token it was sent with when
  Discord's answer has none (RFC 6749, section 6), so the grant can be
  refreshed again.
- `#[command]` and `#[derive(Args)]` reject `channel_types` on a
  `TextChannel`, `VoiceChannel`, `Thread` or `ForumChannel` parameter
  (or an `Option` of one) at compile time. These types register their
  own channel types; the key replaced them, so Discord offered channels
  the type could not read, and picking one failed the use with an
  internal mismatch error instead of reaching the handler. Take
  `ResolvedChannel` or `ChannelId` with `channel_types` instead.
- Slash command and option names are checked closer to Discord's
  naming pattern, in `CommandSpec::validate` and in `#[command]` and
  `#[group]`: titlecase letters (such as `ǅ`) are rejected like capital
  letters, since they have a lowercase form, and the Devanagari and
  Thai scripts are matched by their exact ranges, so the Thai currency
  sign and unassigned code points are no longer accepted. Combining
  marks of other scripts that Unicode counts as alphabetic (such as
  Bengali or Tamil vowel signs) still pass the check and are rejected
  by Discord when the commands are registered.
- `#[command]` no longer refuses to compile a command with 25 options
  and extractors besides: the 25-option limit counted every parameter,
  extractors included, and an `Args` group as one option. It now counts
  only parameters that are one option each; `Args` groups are counted
  when the command is validated at start-up, where their fields are
  known.
- Autocomplete answers leave out suggestions Discord would reject the
  whole answer for: one with an empty name, or a text value longer than
  100 characters (a value cannot be shortened like a name, since the
  shortened value would be another one). Up to 25 of the remaining
  suggestions are sent, so a dropped one makes room for the next.
- `CommandSpec::validate` (run when the client is built) catches option
  definitions Discord rejects at registration: choices or autocomplete
  on options other than string, integer and number; a choice value of
  another type than its option; `min_value`/`max_value` on other
  options, fractional or beyond ±(2^53 - 1) on an integer option, or a
  minimum above the maximum; `min_length`/`max_length` on other options,
  outside 0-6000 and 1-6000, or out of order; channel types on
  non-channel options and file types on non-attachment options;
  choice-name translations for locales Discord does not have; and
  translated context-menu and entry point names over 32 characters.
  `#[command]` rejects a fractional `min` or `max` on an integer
  parameter at compile time.
- Integer options use Discord's documented range, -(2^53 - 1) to
  2^53 - 1. A `u64` parameter used to register a maximum of 2^53, out of
  range, and sent it as `9007199254740992.0` because normalization kept
  whole numbers of 2^53 as floats. `#[derive(Choice)]` integer choices
  and `CommandSpec::validate` use the same range, and normalized
  commands write whole numbers up to 2^53 as integers.
- Command sync no longer sees a change, and re-registers every start,
  where Discord fills in or reorders values the definition leaves to it:
  - a guild sync (including the debug-build development guild) compares
    and sends commands without `contexts` and `integration_types`,
    which Discord uses only for global commands
    (`NormalizedCommand::guild_scoped`);
  - `contexts`, `integration_types` and an option's `channel_types`
    compare in any order and without duplicates;
  - a command without `integration_types` takes the registered
    command's value, which Discord fills in from the application's
    configured installation contexts
    (`NormalizedCommand::with_registered_defaults`). Set the field to
    change the installation types of a registered command. Normalized
    commands therefore keep an explicit `integration_types: [0]`, so a
    command can be moved back to server installation only.
  `rda commands diff` compares the same way.
- Command sync no longer re-registers commands on every start because a
  translation equals the default text. Discord ignores such translations
  and never returns them, so the local definition always differed from
  the registered one and each start sent a bulk overwrite. Normalized
  commands now leave these translations out, locally and for what
  Discord returns.
- Health readiness counts a guild whose `GUILD_CREATE` did not parse or
  was too large once the cache's refresher has restored it over REST.
  Such a guild used to hold its shard in `Loading` until the 15-second
  guild wait ran out. A refresh that replaces a guild's data and makes it
  `Ready` now reports the new `CommandOutcome::GuildRefilled` through
  `Cache::run_commands_with`, and the gateway pipeline dispatches the new
  `Lifecycle::GuildRefilled { guild_id }` notice for it, which the health
  monitor takes as the guild's arrival.
- The REST client remembers sublimits. A 429 without rate limit headers
  (a sublimit, such as two channel renames per ten minutes) used to be
  forgotten after its retry, so every later request of the same kind
  was sent and answered with another 429, each counted toward the
  invalid request limit. Its reset is now remembered per route, major
  parameter and request shape: later requests with the same shape wait
  for it within their `max_wait` or fail with `HttpError::RateLimited`
  without being sent, while other requests on the route go as before.
  `PATCH /channels/{channel_id}` has two shapes (the body changes `name`
  or `topic`, or neither); on every other route a sublimit holds the
  whole route for that channel, guild or webhook until it resets.
- A guild removed from the cache because a REST refresh showed the bot
  is no longer in it (its `GUILD_DELETE` did not parse) is now announced
  like a real removal: the gateway pipeline dispatches a `GUILD_DELETE`
  for it (`unavailable` unset, no sequence number, the removed guild as
  the old value), so per-guild handler state is dropped, health
  readiness stops waiting for the guild, and `GuildDelete` handlers run.
  The new `Cache::run_commands_with` reports such changes as
  `CommandOutcome::GuildRemoved`.
- With the built-in HTTP server (`HttpBot::serve`), a handler's first
  answer in HTTP mode completes only once the response was written to
  the connection in full. A write that fails or times out (the request
  went away) makes the answer fail with `ResponseError::Expired`, where
  it used to count as sent as soon as the body was encoded. An
  `InteractionHandler` embedded in another server, and Cloudflare
  Workers, still complete it when the encoded response is handed over,
  since they cannot see the write.
- `PostgresStore` keeps listing a queue (`list`, `dead`) and claiming
  its jobs when a row was edited by hand into a form the store never
  writes. A negative `attempt` reads as 0, and a claim counts on from 0
  instead of failing the whole batch; `errors` entries that are not
  `{"attempt": u32, "at": i64 ms, "message": text}`, or an `errors`
  value that is no array, are left out of the reported errors. Each case
  logs a warning. Such rows used to make the query or its decoding fail
  for every job of the queue.
- `RedisStore`'s queue statistics (`QueueStore::stats`) no longer count
  job records that cannot be read, waiting or dead, which `list`, `dead`
  and `claim` skip, so the numbers agree with a listing. The count now
  walks the queue in pages of 1,000 jobs, one script each, instead of
  reading the index sizes; it costs time in the length of the queue but
  never blocks Redis for long. `conformance::corrupt_records` checks
  `stats` as well.
- `Drain::time_budget` is measured on the monotonic clock. It used the
  wall clock, so a forward step of the system time (an NTP correction)
  ended a drain early and a backward step let it start jobs past its
  budget.
- A job worker whose claim renewal hangs (a stalled store connection
  without a timeout) now stops the job at three fifths of the
  visibility, as for a failing renewal. Each renewal is bounded on the
  clock by the time left until its job's fence, and jobs are renewed in
  fence order, so a call that never returns no longer lets the claim
  lapse while the job keeps running.
- `workers::serve` (and `workers::handle`) no longer buffers a request
  body of any size before the 1 MiB check: a `Content-Length` above it
  is refused with `413` before the body is read, a longer body without
  one is read only up to the limit, and the body of a request that is
  not a `POST` is not read.
- `workers::D1ReplayStore` treats a D1 result without a count of
  changed rows as a store failure, so the interaction is handled after
  the local replay check. It used to count it as a replay and silently
  drop every interaction.
- An armed automatic defer (`Responder::arm_auto_defer`) ends as soon as
  the interaction is answered instead of waiting for its 2.5 s deadline.
  The waiting task kept `InteractionHandler::running` above zero, so a
  Cloudflare Worker stayed alive after every fast answer.
- In HTTP mode the first answer of a handler completes only once the
  endpoint has made it the HTTP response body. An answer that cannot be
  encoded (the endpoint replies `500`) or whose request went away now
  fails with `ResponseError::Expired` and leaves the interaction
  expired, where the responder used to take it as sent and route later
  answers to a message that never existed. Answers sent after it over
  REST now also wait until the body exists.
- A replay store (`HttpBotBuilder::replay_store`) that hangs no longer
  makes every interaction miss Discord's three seconds: it has until
  the new `http_mode::REPLAY_STORE_TIMEOUT` (500 ms after the request
  arrived) to answer, after which the request is handled after the local
  replay check only, as when the store fails.
- Shutting down the built-in HTTP server (`HttpBot::serve`,
  `WebhookEvents::serve`) no longer drops the requests it is answering.
  It stops accepting, closes idle keep-alive connections at once, lets
  each request in flight get its answer (with `Connection: close`, for
  up to five seconds) and only then cancels the running handlers.
  Interactions that arrived just before a shutdown used to fail for the
  user, and their automatic defers were cancelled.
- A panic in an interaction or webhook event endpoint of the built-in
  HTTP server is answered with `500 Internal Server Error` instead of
  closing the connection without a word, and no longer leaks one of the
  256 connection slots: enough panics used to make the server refuse
  every connection.
- The built-in HTTP server of `http_mode` and `webhook_events` no longer
  sends `Content-Length` with a `204 No Content` (or another status
  without a body), which RFC 9110 forbids and strict proxies refuse.
- Received audio of a member whose client starts its RTP sequence
  numbers anew on the same SSRC (for example after a restart) is no
  longer dropped for good. The jitter buffer took every packet of the
  new count for a late one; after ten such packets in a row it now
  releases what it holds and follows the new sequence numbers.

- `rda-voice` IP discovery no longer gives up on an ICMP error. A
  connected UDP socket reports a stray ICMP "port unreachable" as a
  reset (Windows) or refused connection on its next receive, which
  ended the discovery and with it the voice connection attempt; it now
  keeps sending and waiting until its attempts are used up.

- An `rda-voice` connection no longer panics on a voice server Hello
  with an absurd heartbeat interval (huge or infinite). The interval is
  kept between one second and five minutes, and one that is not a
  number uses the usual 41.25 seconds.

- Lavalink players stay on a node whose connection drops for a moment.
  The client moved a node's players to another node as soon as its
  websocket dropped, although the node keeps them playing and a resumed
  session would have kept them, so every short drop restarted their
  tracks elsewhere. Players now wait for a grace period (the node's
  resume timeout, at most five seconds) and move only if the node has
  not come back by then; a zero resume timeout moves them at once as
  before.

- Leaving voice and joining again at once with `rda-voice` no longer
  ends the new call as `Kicked`. The voice state of the leave (no
  channel) could arrive after the new join and was taken as a
  disconnect of the new call. A call now ignores voice states without a
  channel until it has seen one with a channel since its join.

- An `rda-voice` call whose voice session cannot be resumed joins again
  for a new session instead of ending. After five failed resume
  attempts the call ended with `DisconnectReason::Unreachable`, although
  a fresh join (which may name another voice server) usually works. Now
  the call rejoins its channel and waits for new credentials within the
  join timeout; it ends with `Unreachable` only after three new sessions
  in a row failed without getting ready.

- The Lavalink client no longer sends a node a stale voice connection.
  After a join to another channel or a new main gateway session it
  waits for the new voice session and server before it sends them (it
  sent the new channel's voice state with the old token), sends of one
  guild take turns so an older one can no longer land after a newer one,
  and a voice event that changes nothing for the node (such as a mute or
  deafen change) no longer sends the voice connection again.

- A Lavalink player that moved to another node is no longer changed by
  the node it left. When that node came back and resumed its session,
  its `playerUpdate`s and track events for the old copy of the player
  overwrote the position and track of the player on its new node, and
  its events reached `Lavalink::events` (and queues) as if they were the
  player's. Messages are now taken only from the player's own node. A
  `TrackEnd` also clears the player's track only when it is about that
  track, so the end of a replaced track no longer forgets the track that
  replaced it.

- `rda-voice` calls wait for both halves of Discord's answer before they
  connect. When the `VOICE_SERVER_UPDATE` came before the
  `VOICE_STATE_UPDATE` after a new main gateway session or a move to
  another channel, the call connected with the old voice session ID (or
  the old channel's server) and stayed on it, since the later voice
  state did not trigger a new connection. A join to another channel and
  a new gateway session now forget the old session ID and server, and a
  voice state whose session or channel differs from the running
  connection's sets the connection up again.

- Voice backends hear each voice event once. When the event dispatcher
  was full, a shard offered the same event again every 10 ms, and the
  client handed it to the voice connector each time: a `READY` made every
  call (and every Lavalink player) rejoin its channel every 10 ms, and a
  `VOICE_SERVER_UPDATE` restarted the voice connection every 10 ms until
  the dispatcher took the event. `rda-voice` calls also ignore a voice
  server update for the server their connection already uses.

- Jobs time everything they compare with or write to the store on the
  store's clock, so a host whose wall clock is off by minutes from the
  Redis or PostgreSQL server no longer mistimes jobs. Lateness (for
  `Misfire` policies and `JobCtx::late_by`) is the claim's store time
  minus the job's due time, where it was the local time minus the due
  time: a host two minutes ahead completed jobs with `Misfire::skip()` or
  `fire_within` without running them. Retry times, `Schedule::after`,
  shutdown and snooze put-backs, `Jobs::retry_dead`, dead-job purging and
  the worker's wait for the next due job now use the store's time,
  estimated from the local clock and the difference measured on each
  claim and renewal (and, for `Schedule::after` without a recent
  measurement, by reading the store's clock); before, a host behind the
  store wrote retries that were already due, skipping their backoff. A
  store on the process's own clock (memory) behaves as before.

- A jobs `Worker` stops a running job whose claim it cannot renew. When
  renewals fail (the store is unreachable or times out) for three fifths
  of the `visibility`, the job's `JobCtx::stopping` completes and its run
  is dropped, before the claim lapses and another worker may claim the
  job; the job runs again once the claim lapses. Before, the worker only
  logged the failed renewals and kept running the job, so a store outage
  longer than the visibility let the job run twice at the same time.

- A jobs `Worker` that shuts down no longer puts back a job that finished
  while the shutdown grace ran out (for example while a claim renewal was
  in flight). It now stops the remaining runs, collects the result of
  every run that ended before its stop took effect and settles it, and
  only then puts back the jobs that were really stopped; before, such a
  finished job was released and ran a second time.

- The Redis job queue skips and quarantines job records it cannot read,
  as the `QueueStore` contract requires, instead of failing. One damaged
  record (a field that is not a number, an unknown priority, a missing
  payload, text that is not UTF-8, a malformed error entry) made every
  listing of the queue fail, and a non-numeric attempt count made every
  claim fail, so the queue stopped. Listings now leave such records out
  without letting them take a place on a page, a claim moves them to the
  queue's quarantine set (logging a warning) and goes on with the next
  due jobs, their unique keys can be used again, and `remove` deletes
  them. Unreadable dead jobs are left out of `dead_after`, and
  `retry_dead` reports them as `Corrupt`. The attempt count now
  saturates at `u32::MAX`. The check is available to every backend as
  `conformance::corrupt_records`, with a hook that plants the damage.
- The Postgres job queue accepts times at the end of the range. A job
  with a run time near `i64::MAX` ms could not be enqueued (its claim
  order index overflowed bigint), and a claim or heartbeat for a long
  visibility such as `Duration::MAX` failed with `bigint out of range`.
  Lapses now saturate at `i64::MAX` ms like on the other backends, and
  migration 6 rebuilds the claim order index on a capped due time.
- The Redis job queue keeps job times exact at any size. Run times
  beyond about 10^14 ms (or far in the past) and claim lapses from long
  visibilities were written as rounded floats such as
  `9.2233720368548e+18`, after which listing the queue failed as corrupt
  and a claim returned a wrong lapse. Times now travel as decimal text,
  a lapse past `i64::MAX` ms saturates there as on the other backends,
  due times come from the job's record instead of its index score, and a
  claim or listing of `usize::MAX` jobs no longer fails. The new
  `conformance::extreme_times`, part of `conformance::all`, checks the
  edges of the time range on every backend.
- The bot client no longer retries a suspect guild the bot has left
  forever. When a refresh finds the bot is no longer in the guild
  (`Unknown Guild` from any of its requests, or `Missing Access` from
  `GET /guilds/{id}` itself), the guild is removed from the cache as a
  `GUILD_DELETE` would remove it (its `GUILD_DELETE` may not have parsed)
  and is not fetched again. The removal goes through the guild's writer
  as the new `CacheCommand::RemoveGuild`, which keeps the guild if events
  changed it since the request, for example because the bot was added
  back. `helpers::refresh_guild` queues it and returns the new
  `RefreshError::Gone` (`RefreshError::is_gone`), and such refreshes count
  as `gone` in `rda_cache_refresh_total{outcome}`. New guild cache
  entries now start at a version of their own, so an entry that replaces
  a removed one never shares its version.

- Cache: a `GUILD_UPDATE` without the optional `stickers` list no longer
  clears the guild's cached stickers; they are replaced only when the
  list is sent. `rda_redis::RedisCacheProjection` keeps the stored
  stickers the same way.

- Cache: `GUILD_MEMBER_UPDATE` no longer resets a member's `deaf`,
  `mute`, `pending` and `flags` when the event leaves them out (for
  example a deafened member changing their nickname read as not
  deafened). The cached values are kept, as `joined_at` already was.
  `rda_redis::RedisCacheProjection` keeps the stored values the same way.

- Cache: `CacheCommand::Refresh` no longer undoes gateway events that
  arrived while its REST requests were in flight. Before, a channel
  deleted in that window came back as a ghost no event would remove, and
  a channel or role created in it vanished, while the guild was marked
  `Ready`. Guilds now carry a change counter, `GuildCache::version`; a
  refresh built with `GuildRefresh::with_base_version` (as
  `rda::helpers::refresh_guild` does) replaces the guild only if the
  version did not move. Otherwise, or without a base version, it only
  adds missing channels, roles and threads and leaves the guild in its
  state, so it can be fetched again. Recently deleted channels, roles
  and threads are never added back.
- Interactions: a click whose custom ID starts with `v:` but is not a
  View's (no View number after the prefix) now gets the ephemeral
  "expired" note. The worker hands every `v:` custom ID to the
  in-memory Views, which returned without answering such a click, so
  the user saw "This interaction failed". The client and HTTP-mode
  builders now also refuse component and modal routes whose prefix
  starts with `v:`, as they would never receive a click.

- Interactions: a slash command and a user or message context menu
  command with the same name now each reach their own handler. The
  router kept commands by name only, so the one registered last took
  every use of both, and a context menu command also replaced the slash
  command's autocomplete. Commands are now routed by kind and name,
  read from the new `InteractionCore::command_type` (`data.type`);
  handlers added with `Router::command` still take every kind. A shared
  cooldown without its own name is counted under `user/{name}` or
  `message/{name}` for a context menu command, apart from the slash
  command's.

- Gateway: an uncompressed message larger than `ShardOptions::max_message`
  no longer makes the shard reconnect and resume over and over. The
  WebSocket layer refused such a message unread, the shard resumed, and
  Discord replayed the same message. The socket now accepts messages up
  to twice the limit, so one over the limit is dropped (logged and
  counted) and the connection goes on; a message larger still ends the
  connection with the new `Failure::Oversized`, which starts a new
  session instead of resuming. Repeats within ten minutes use the
  reconnect budget up after two new sessions.

- Gateway: when Discord keeps sending op 7 (Reconnect) within ten
  seconds of each reconnect, the shard now waits before reconnecting
  (1 second, doubling up to a minute) instead of reconnecting in a tight
  loop. A single op 7 still reconnects at once.

- Gateway: a message dropped for being larger than the message limit is
  now counted in `rda_gateway_oversized_total{event}` (the metric was
  declared but never recorded), and its warning gives its size and, when
  the message was not compressed, its sequence number and event, and
  says that the event is lost.

- Gateway: with `zlib-stream` compression, compressed data that keeps
  arriving without the end-of-message marker is no longer buffered
  without bound; past the message size limit (plus room for deflate's
  overhead) the stream counts as corrupt and the shard reconnects.

- REST: after a Cloudflare ban, the client now refuses every request
  except interaction responses with `HttpError::CloudflareBan` (and the
  time left) until the ban is over, without sending them. Before, only
  the request that got the ban failed and other requests kept going out
  to the blocked IP.

- REST: a 429 the rate limiter does not gate (a sublimit without rate
  limit headers, or a global 429 on a webhook or OAuth route) is now
  retried only after its `retry_after`, and only when that fits the
  request's `max_wait`; otherwise the request fails with `RateLimited`.
  Before, it was retried at once, drawing more 429s that count toward
  the invalid request limit.

- REST: when the request that started a token check after a 401 is
  cancelled while `GET /users/@me` is in flight, the check now ends as
  inconclusive (the token is kept). Before, the client stayed in the
  checking state for good: every later bot request was held for two
  seconds and a later 401 waited forever.

- REST rate limiter: a request cancelled just after the limiter granted
  it, before the grant reached it, now gives its slots back. Before, the
  grant was lost: a route whose bucket was still unknown stayed blocked
  until the client was rebuilt, and a known bucket and the global limit
  each lost a slot.

- REST rate limiter: a bucket whose window has passed now lets at most
  its limit of requests through until a response reports the new reset.
  Before, every request waiting on the bucket was let through at once
  after a reset, which drew 429s that count toward the invalid request
  limit.

- `Modal::validate` refuses a `FileUpload` or `CheckboxGroup` whose
  minimum is above its maximum, counting Discord's defaults (one file;
  all options), which Discord rejects.

- Cloudflare Workers: a storage error while the job queue object reads
  when the next job is due no longer deletes its alarm, which left
  queued jobs waiting for the next enqueue; the safety alarm stays and
  checks again a minute later.

- Cloudflare Workers: a request granted by the shared rate limits and
  dropped before its response (a cancelled handler, the end of
  `waitUntil`) is still reported, so its route is no longer held for
  10 seconds for every isolate. Wait times read from responses are capped
  at one hour, so a malformed `Retry-After` cannot overflow the
  object's time math or reopen a route early.

- Helm: `gatewayProxy.sessionStartReserve` set to `null` (or left
  without a value) now means the built-in default, as `""` does,
  instead of a reserve of 0.

- `GuildState` no longer keeps a value for a guild the bot left when a
  handler that still runs for it (a queued event of the guild, or a
  handler of the leave itself) uses `GuildState` after the eviction:
  such handlers get a fresh value that is not kept until the bot is in
  the guild again.

- `Jobs::drain` (durable jobs on Cloudflare Workers) takes one job per
  queue in turn, so a long backlog in one queue no longer holds up the
  due jobs of the other queues until it is empty.

- `rda-kafka`: a partition with new records no longer waits behind idle
  ones. Fetches used to wait up to 500 ms on the broker, and Kafka answers
  the requests of a connection one at a time, so with many partitions
  read through one broker a record could be noticed only after many such
  waits, and a reader whose fetch was cancelled each round could see none
  at all. Fetches now return at once and readers wait between empty
  fetches on their own: `KafkaLogBuilder::fetch_interval` (default
  200 ms) sets how long.

- `cargo doc -p rda` failed with the default features and with
  `--no-default-features --features http-mode`: links to items of a
  disabled feature did not resolve. They now point to the crate's new
  "Feature flags" section when the feature is off. On docs.rs every crate
  marks the items that need a feature ("Available on crate feature ...").
- Gateway: the client never counted session starts. The
  `session_start_limit` of `GET /gateway/bot` only fed the
  `rda_gateway_session_starts_remaining` gauge once at start-up, so a
  mass identify (start-up, every shard after an outage, a new generation
  of shards) could use up the daily limit, which makes Discord end every
  session and reset the bot token. The client now counts every IDENTIFY
  across its shards, refreshes the limit single-flight, refuses a
  startup or reshard that would dig into the reserve of
  `max(5, 2% of the shard count)` before any shard connects, stops with
  `SessionStartsExhausted` (and says when the limit resets) when a shard
  would use the reserve during a mass identify, and lets a lone shard
  with no start left wait offline for the reset.
- The message of `FatalReason::SessionStartsExhausted` says when the
  session start limit resets, and a mass identify is refused below the
  reserve even when no start is left at all.
- Gateway: a Discord outage longer than about half a minute stopped
  every shard for good (`ReconnectBudgetExhausted`) and shut the bot
  down: failed connection attempts escalated like other repeated
  failures, first throwing the resumable session away and then giving
  up. A shard with a session now keeps resuming at the capped one-minute
  backoff while Discord cannot be reached, so the sessions survive and
  no session starts are spent when Discord returns.
- A broker worker could handle a repeated event twice when the original
  was acknowledged between the two duplicate checks.
- Redis store: job IDs are unique in the store, as `JobId` documents,
  instead of per queue: they come from one counter
  (`<prefix>{jobs}:ids`, one more round trip per enqueue). The queue
  conformance suite checks it.
- A message whose interaction metadata came from a server installation
  used in a DM with the bot failed to parse: Discord sends `"0"` as the
  server installation's value there, which is not an ID. The
  `authorizing_integration_owners` fields of the generated interaction
  and metadata types now use `interaction::AuthorizingIntegrationOwners`,
  which reads `"0"` as "no server" and keeps unknown entries so writing
  the object back loses nothing. `AuthorizingIntegrationOwners` is no
  longer `Copy`.

- `Ctx::modal` and `Ctx::persistent_views` panicked in a command with the
  `prefix` key used from a message. They now fail with
  `ErrorKind::NeedsInteraction`, which the user sees as "This only works
  with the slash command.".
- A shard cancelled while connected now closes its connection with code
  4000, so its session stays resumable; it used to drop the socket
  without a close frame. Cancellation is also honoured while connecting.
- Events dropped by a shutdown before they were handled (buffered in the
  processing task, queued in the executor or held behind a guild
  barrier) no longer count as processed for the watermark.

- `Debug` output of model objects no longer prints credentials: the
  incoming webhook token and URL, provisional OAuth2 tokens and the voice
  server token show as `<redacted>`.

- The webhook event receiver now remembers events for at least twice its
  signature timestamp window, so a widened `timestamp_window` no longer
  lets a replayed event reach the handlers twice.

- The `Debug` output of `TokenGrant` and `TokenResponse` printed the
  token and URL of the incoming webhook created by the
  `webhook.incoming` scope. They now show only its ID and channel.

- `Redirect::verify` accepted an empty `state`, and an empty expected
  `state` matched a redirect with an empty one. An empty `state` is now
  refused as missing.

- The HTTP interactions and webhook events server accepted a bare CR or
  LF, NUL and other control bytes inside a request head, and a head of
  up to about 24 KiB. Such requests now get `400`, and a head larger
  than 16 KiB gets `431` however it arrives.

- `HttpBot` with a `timestamp_window` wider than 15 seconds ran a
  replayed interaction request again once 30 seconds had passed, though
  its signature still verified. Interaction IDs are now remembered for
  twice the signature window (at least 30 seconds).
- `rda_cache`: `Sweeper::ArchivedThreadMembers` no longer drops the
  member list of a thread the cache does not know, which may be active.
  It sweeps the lists of threads known to be archived, and of threads
  whose parent channel is gone.

- `rda_cache`: consumed entitlements no longer stay cached forever. They
  have no `ends_at`, so `Sweeper::ExpiredEntitlements` never removed
  them; it now removes consumed and deleted ones too, and an
  `ENTITLEMENT_UPDATE` marking one consumed drops it. `Cache::entitlement`
  documents that a `consume()` shows in the cache only once an event
  about the entitlement arrives.

- `rda_cache`: a member who leaves the guild, is kicked or is banned no
  longer keeps a cached presence (showing them online) or entries in
  thread member lists until the next `GUILD_CREATE`. A ban also removes
  the cached member, since without the `GUILD_MEMBERS` intent no member
  remove event follows it.
- Expired key-value entries (such as the state of persistent views
  that are never used again) are now purged: the jobs worker calls the
  new `Store::purge_expired` every hour, and bots without a worker can
  call it themselves. `Kv::purge_expired` is a new provided trait
  method, implemented by `Memory` and `LocalStore`.

- The jobs worker no longer runs a job twice at the same time when it
  claims a job it is still running (its claim lapsed after a wall clock
  jump or failed heartbeats). It keeps the running attempt under the
  new claim, renews claims before claiming new jobs, and records the
  run's result under the claim it holds.
- A job whose runs keep taking the process down (abort, stack overflow,
  kill) now stops after `max_attempts`, as documented: once it is
  claimed with more attempts counted than it has, it is dropped without
  running.
- `JobCtx::checkpoint` refuses progress larger than `MAX_PAYLOAD`.

- A slow read of a guild setting (`GuildConfig::load`) or a plugin
  toggle (`PluginToggles::is_enabled`) no longer overwrites a newer
  value in the store's cache: a value is only cached when no newer one
  was cached meanwhile, and a read that started before a delete or a
  reset no longer puts the deleted value back.
- `Store::cache_for` now works on a store that was already cloned and
  applies to every clone; it silently did nothing before.

- A job record that cannot be decoded no longer makes every
  `QueueStore::claim` and `list` of its queue fail. Both backends skip
  it: `claim` quarantines it (it stays stored but is never due again,
  and its unique key can be reused), `list` leaves it out, and `remove`
  deletes it.

- `LocalStore` reads the store time once an operation holds the write
  lock, not when it is queued. An operation that waited behind others
  no longer acts at an earlier time than one applied before it (a claim
  could see a just-renewed job as lapsed, and a TTL could start before
  its write). `Memory` reads the time under its lock as well.
- Prefix commands pass their plugin's and their own middleware and
  error handlers, not only the global middleware: a toggleable plugin
  switched off in a server no longer runs its prefix commands there,
  and plugin, command and global `on_error` handlers see prefix
  errors. Their answers also pass the scoped outgoing middleware.

- The entitlement pager no longer stops at a short page while SKU,
  ended or deleted filters are in effect (deleted entitlements are
  filtered by default): Discord does not document whether it filters
  before or after `limit`, so it pages until an empty page.

- A slow autocomplete handler is cancelled at its 2.5 second deadline
  instead of 10 seconds later, and a failed or timed-out autocomplete
  request no longer tries to answer with an error message, which
  Discord does not accept for it. `Responder::reply` refuses
  autocomplete interactions with `ResponseError::InvalidResponse`.

- Routed modal submissions and autocomplete requests pass through
  middleware, so a plugin's per-guild switch (`App::toggleable`) and
  scoped middleware also cover a plugin's modals (and withhold its
  suggestions). New middleware points `point::Modal`
  (`middleware::modal`, input `ModalCtx`) and `point::Autocomplete`
  (`middleware::autocomplete`, input `AutocompleteCtx`), both scopable.

- Prefix commands respect `contexts` in both directions: a command
  without the `guild` context is refused in servers ("This only works
  in DMs.", new message key `rda-dm-only`), and a DM with the bot counts
  as the `bot_dm` context only, not `private_channel`. New
  `PrefixSpec::dm_only`.

- A subcommand that requires a SKU no longer replaces the SKU its group
  requires: every `requires_sku` on the subcommand path must be owned,
  and the premium button offers the first one the user lacks.

- A failed attempt to fill a deferred "thinking..." placeholder no
  longer marks it filled: a retry fills it, instead of sending a
  followup next to an empty placeholder, and a failure note can still
  be shown.

- `#[option(min = ..)]` or `max` alone (and `min_length` / `max_length`
  alone) no longer clears the other bound, such as an integer type's
  own range. New `CommandOption::{min_value, max_value, min_length,
  max_length}` set one bound each.

- Applications owned by a team failed to parse: team members'
  `permissions` are permission names, not a bit set.

- An audit log entry with a null action type no longer fails its whole
  page: `AuditLogEntry::action_type` is an `Option`, and the audit log
  pager's `next` skips such entries.

- The generated webhook message methods of `Http` (`get_webhook_message`,
  `update_webhook_message`, `delete_webhook_message` and the other routes
  with a webhook token in the path) no longer send the bot token and no
  longer count against the bot's global rate limit; the token in the path
  authorizes them.

- `rda_cache`: `Cache::apply_at` and `Cache::old_value` no longer compare
  the position of an entitlement or subscription event with the position
  of a guild, and no longer store it on the guild. These events come on
  shard 0 only, so a guild-owned entitlement of a guild on another shard
  could be dropped as a repeat, or move that guild's position so far
  ahead that its own events were dropped.

- `rda_test::sim`: `check_per_key_ordering` failed valid runs with a
  reconnect, since sequence numbers start again in a new session.
  `Sim::dispatch` now records the connection's epoch (the new
  `Connection::epoch`) with each dispatch, and reports are ordered by
  epoch and sequence number. The dispatch is recorded before it is sent,
  so a report never comes before it.

- `rda_test::sim`: `check_no_lost_events` passed when events were
  dispatched but no handler reported any, which is also what a bot whose
  handlers never run looks like; it now fails. `INTERACTION_CREATE`
  dispatches need no report (the interactions oracle covers them) unless
  the scenario calls the new `Sim::expect_interaction_reports`.

- `rda_test::gateway`: `FakeGateway::accept` skipped failed handshakes
  silently and without limit, so a client that always sent a bad
  upgrade request only showed up as a test timeout, and a connection
  that never sent its request blocked the valid one behind it. Each
  handshake now has a timeout (`DEFAULT_HANDSHAKE_TIMEOUT`, 5 seconds,
  changed with `FakeGateway::handshake_timeout`), every skipped one is
  logged at debug level, and after `MAX_FAILED_HANDSHAKES` (3) failures
  in a row the last error is returned.

- The warning about a cache policy that needs a privileged intent the
  client does not ask for said the data "stays empty", but the bot's own
  member, members in voice channels and the bot's own thread memberships
  still arrive. It now comes once per missing intent and says which data
  is incomplete and why.
- `include_skus!` failed to compile for a SKU named "Lock": its constant
  `LOCK` clashed with `skus::LOCK`, the lock file's text. `LOCK` and `_`
  are now reserved names that `sku_lock::parse` and `include_skus!`
  refuse with a clear message, and `sku_lock::render` writes such SKUs
  as `SKU_LOCK`.

- `ConsumableLedger::redeem` no longer leaves a consumable that Discord
  deleted (refunded) after its credit failing on every call: a deleted
  entitlement is not consumed, Discord's Unknown Entitlement error
  (10029) on consume counts as done, and both are recorded as final.
- `ConsumableLedger::redeem` retries recording a given credit when the
  store fails, with growing pauses for up to half the claim TTL, instead
  of returning at once and letting the next sighting after the claim
  TTL credit again.
- A purchase met by an `EntitlementEvents` handler while another
  delivery was crediting it could stay uncredited for good: the
  handler's `InProgress` outcome marked the change delivered even if the
  other credit then failed. The new `ConsumableLedger::redeem_event`
  returns an error instead, so the change stays undelivered and
  reconciliation delivers it again; the stream examples use it.
- `EntitlementEvents` delivered a change twice when it arrived both on
  the gateway and as a webhook event: webhook payloads carry no
  `starts_at` or `ends_at`, so their fingerprint differed, and repairing
  the cache from them erased the cached dates. A payload without both
  now matches a known state with the same deleted and consumed flags,
  and the cache keeps its dates.
- An `EntitlementEvents` delivery that ran longer than `DELIVERY_CLAIM`
  and was taken over by another delivery no longer marks or removes the
  newer delivery's claim when it finishes.
- Reconciliation never recovered a missed subscription end: it lists
  only entitlements that have not ended. It now remembers the IDs each
  pass listed and fetches every one the next pass no longer lists,
  delivering its end as `Updated` (`Reconciled::vanished` counts them).
- A webhook entitlement event that arrived before the client attached
  its REST client to the `EntitlementEvents` stream failed with "no REST
  client"; `deliver` now waits up to `REST_CLIENT_WAIT` for one.
