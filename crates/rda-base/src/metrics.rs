//! Stable metric and label names.
//!
//! RDA reports what happens inside a bot (shard states, reconnects, REST
//! rate limits, handler errors, ...) under the names in this module. The
//! names are part of the public API: from this release on, renaming a
//! metric or one of its labels is a breaking change, so dashboards and
//! alerts written against them keep working across minor versions.
//!
//! Every name starts with [`PREFIX`] (`rda_`). Counters end in `_total`,
//! durations are measured in seconds and end in `_seconds`, and sizes are
//! measured in bytes and end in `_bytes`, following the Prometheus naming
//! conventions.
//!
//! # Labels
//!
//! Labels are kept to low cardinality, so a metric has a bounded number of
//! series however large the bot grows. The label names are in [`label`].
//! [`label::SHARD`] may be a label; guild IDs, user IDs, channel IDs, raw
//! request paths and user input never are. A REST [`label::ROUTE`] is always
//! the route template, such as `/channels/{channel_id}/messages`, never the
//! path with real IDs in it.
//!
//! # Recording and exporting
//!
//! RDA's subsystems report to a [`MetricsSink`]: they add to counters, set
//! gauges and observe histograms under the names of this module. The
//! [`Registry`] is the sink a bot client owns; it keeps the values in
//! memory, bounds how many series a metric may have, and
//! [renders](Registry::render) them in the Prometheus text format, which
//! the `rda` crate's health server serves on `/metrics`. Histograms use
//! fixed buckets ([`DURATION_BUCKETS`] for durations, [`COUNT_BUCKETS`]
//! otherwise), so no samples are kept between scrapes. The [`text`] module
//! writes the format for values kept elsewhere.
//!
//! To send the same values to another metrics system, give the registry
//! a [forward sink](Registry::with_forward): `MetricsFacade` (feature
//! `metrics-025`) forwards to the `metrics` 0.25 facade, `OtelMeterSink`
//! (feature `otel-033`) records into an OpenTelemetry 0.33 `Meter`.
//!
//! [`CATALOG`] lists every metric with its kind, labels and help text.
//! Each metric below says which labels it carries; a label name in braces
//! after a metric name, such as `{shard}`, means the metric has one series
//! per value of that label.
//!
//! ```
//! use rda_base::metrics::{self, MetricKind};
//!
//! assert_eq!(metrics::GATEWAY_RECONNECTS_TOTAL, "rda_gateway_reconnects_total");
//! let reconnects = metrics::find(metrics::GATEWAY_RECONNECTS_TOTAL).unwrap();
//! assert_eq!(reconnects.kind, MetricKind::Counter);
//! assert_eq!(reconnects.labels, &["shard", "code", "kind"]);
//! ```

#[cfg(feature = "metrics-025")]
mod facade;
mod histogram;
#[cfg(feature = "otel-033")]
mod otel;
mod registry;
pub mod text;

#[cfg(feature = "metrics-025")]
#[cfg_attr(docsrs, doc(cfg(feature = "metrics-025")))]
pub use self::facade::MetricsFacade;
pub use self::histogram::{COUNT_BUCKETS, DURATION_BUCKETS, Histogram, HistogramSnapshot};
#[cfg(feature = "otel-033")]
#[cfg_attr(docsrs, doc(cfg(feature = "otel-033")))]
pub use self::otel::OtelMeterSink;
pub use self::registry::{DEFAULT_SERIES_LIMIT, MetricsSink, OVERFLOW_LABEL, Registry};

/// The prefix every RDA metric name starts with.
pub const PREFIX: &str = "rda_";

/// Label names used by the metrics of this module.
///
/// The values of a label are documented on the metrics that carry it.
pub mod label {
    /// The shard number, such as `0`.
    pub const SHARD: &str = "shard";
    /// A state name, such as a shard's `ready` or a guild's cache state.
    pub const STATE: &str = "state";
    /// A gateway close code, such as `4000`, or `none` when the connection
    /// ended without one.
    pub const CODE: &str = "code";
    /// A kind or class of the counted thing; its values are listed on each
    /// metric.
    pub const KIND: &str = "kind";
    /// The scope of a measurement, such as `process` or `shard` for a byte
    /// count, or `global`, `user` or `shared` for a rate limit.
    pub const SCOPE: &str = "scope";
    /// A gateway event name as Discord sends it, such as `MESSAGE_CREATE`.
    pub const EVENT: &str = "event";
    /// Why something happened, such as why an event was dropped.
    pub const REASON: &str = "reason";
    /// The name of an event, command or component handler.
    pub const HANDLER: &str = "handler";
    /// The name of a supervised or recurring task.
    pub const TASK: &str = "task";
    /// The name of a degraded mode.
    pub const MODE: &str = "mode";
    /// The RDA version, such as `0.1.0`.
    pub const VERSION: &str = "version";
    /// The enabled crate features, comma-separated.
    pub const FEATURES: &str = "features";
    /// A cache resource type, such as `guild`, `channel` or `member`.
    pub const RESOURCE: &str = "resource";
    /// Which way a channel's visibility changed: `revealed` or `hidden`.
    pub const DIRECTION: &str = "direction";
    /// A REST route template, such as `/channels/{channel_id}/messages`.
    pub const ROUTE: &str = "route";
    /// An HTTP method, such as `GET`.
    pub const METHOD: &str = "method";
    /// An HTTP status code, such as `200`.
    pub const STATUS: &str = "status";
    /// A REST request priority: `interaction`, `realtime`, `background` or
    /// `bulk`.
    pub const PRIORITY: &str = "priority";
    /// A class of requests guarded by one circuit breaker.
    pub const CLASS: &str = "class";
    /// A deprecated API item that was used.
    pub const ITEM: &str = "item";
    /// The result of a run, such as `ok`, `error` or `skipped`.
    pub const OUTCOME: &str = "outcome";
    /// The name of a job queue.
    pub const QUEUE: &str = "queue";
    /// The Rust name of a model type, such as `Message` or `ChannelType`.
    pub const TYPE: &str = "type";
    /// The JSON name of a field of a model type, such as `content`.
    pub const FIELD: &str = "field";
    /// The name of a Lavalink node, as the bot's configuration gives it.
    pub const NODE: &str = "node";

    /// Every label name above.
    pub const ALL: &[&str] = &[
        SHARD, STATE, CODE, KIND, SCOPE, EVENT, REASON, HANDLER, TASK, MODE, VERSION, FEATURES,
        RESOURCE, DIRECTION, ROUTE, METHOD, STATUS, PRIORITY, CLASS, ITEM, OUTCOME, QUEUE, TYPE,
        FIELD, NODE,
    ];
}

/// What a metric measures and how its value changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MetricKind {
    /// A value that only goes up (until the process restarts), such as a
    /// number of reconnects. Graph its rate.
    Counter,
    /// A value that goes up and down, such as the number of active keys.
    Gauge,
    /// A distribution of observed values, such as request durations, in
    /// fixed buckets.
    Histogram,
}

/// One entry of the [`CATALOG`]: a metric's name, kind and labels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct MetricInfo {
    /// The full name, starting with [`PREFIX`].
    pub name: &'static str,
    /// Counter, gauge or histogram.
    pub kind: MetricKind,
    /// The label names, in the order they are documented (names from
    /// [`label`]).
    pub labels: &'static [&'static str],
    /// What the metric measures: the `# HELP` text of the Prometheus
    /// format, the same text as the constant's documentation.
    pub help: &'static str,
}

impl MetricInfo {
    /// The bucket bounds of a histogram: [`DURATION_BUCKETS`] for a
    /// metric measured in seconds (its name ends in `_seconds`),
    /// [`COUNT_BUCKETS`] otherwise. Meaningless for counters and gauges.
    pub fn buckets(&self) -> &'static [f64] {
        if self.name.ends_with("_seconds") {
            DURATION_BUCKETS
        } else {
            COUNT_BUCKETS
        }
    }
}

/// The name of a metric kind in a doc comment.
macro_rules! kind_name {
    (Counter) => {
        "counter"
    };
    (Gauge) => {
        "gauge"
    };
    (Histogram) => {
        "histogram"
    };
}

/// The label names of a metric in a doc comment.
macro_rules! label_list {
    () => {
        "none"
    };
    ($first:literal $(, $rest:literal)*) => {
        concat!("`", $first, "`" $(, ", `", $rest, "`")*)
    };
}

/// Declares the metric constants and the catalog listing them.
macro_rules! metrics {
    ($(
        $(#[doc = $doc:literal])+
        $name:ident = $value:literal, $kind:ident, [$($label:literal),*];
    )+) => {
        $(
            $(#[doc = $doc])+
            #[doc = ""]
            #[doc = concat!("Type: ", kind_name!($kind), ". Labels: ", label_list!($($label),*), ".")]
            pub const $name: &str = concat!("rda_", $value);
        )+

        /// Every metric of this module, in the order they are declared.
        pub const CATALOG: &[MetricInfo] = &[$(
            MetricInfo {
                name: $name,
                kind: MetricKind::$kind,
                labels: &[$($label),*],
                help: concat!($($doc),+),
            },
        )+];
    };
}

metrics! {
    // Gateway.
    /// The state of each shard: `1` for the series whose `state` label is
    /// the shard's current state, `0` for the others. The states are
    /// `connecting`, `loading`, `ready`, `resuming`, `backing_off` and
    /// `disconnected`.
    GATEWAY_SHARD_STATUS = "gateway_shard_status", Gauge, ["shard", "state"];
    /// The time between a heartbeat and Discord's acknowledgement.
    GATEWAY_LATENCY_SECONDS = "gateway_latency_seconds", Histogram, ["shard"];
    /// Reconnects of a shard, by close code and by kind (`resume`,
    /// `identify`, `connect_fail`, `zombie`, `backpressure`).
    GATEWAY_RECONNECTS_TOTAL = "gateway_reconnects_total", Counter, ["shard", "code", "kind"];
    /// Connections closed because Discord stopped acknowledging heartbeats.
    GATEWAY_ZOMBIE_TOTAL = "gateway_zombie_total", Counter, ["shard"];
    /// Times a shard used its reconnect budget up: the same failure kept
    /// repeating, so the shard stays offline for 30 minutes before it
    /// starts over with a new session. Worth an alert.
    GATEWAY_RECONNECT_BUDGET_EXHAUSTED_TOTAL = "gateway_reconnect_budget_exhausted_total", Counter, ["shard"];
    /// Times a process lost the session lease of one of its shards with
    /// persisted sessions, and stopped the shard so that it never runs in
    /// two processes at once, by reason: `conflict` (the store reports the
    /// lease expired or taken by another process) or `unconfirmed` (no
    /// renewal succeeded for three fifths of the lease's lifetime). The
    /// shard starts again with a new session once the lease is free.
    /// Worth an alert.
    GATEWAY_SESSION_LEASE_LOST_TOTAL = "gateway_session_lease_lost_total", Counter, ["shard", "reason"];
    /// The shard generation this process serves: 0 until the bot first
    /// resharded across its processes, then one more with every cut-over.
    GATEWAY_SHARD_GENERATION = "gateway_shard_generation", Gauge, [];
    /// Steps of resharding across processes, by `outcome`: `requested`
    /// (this process asked for a new shard generation), `cut_over` (this
    /// process switched to a new generation) and `aborted` (a generation
    /// this process was preparing was given up).
    GATEWAY_RESHARDS_TOTAL = "gateway_reshards_total", Counter, ["outcome"];
    /// Session starts (identifies) left in the current window.
    GATEWAY_SESSION_STARTS_REMAINING = "gateway_session_starts_remaining", Gauge, [];
    /// How long a shard waited in the identify queue.
    GATEWAY_IDENTIFY_QUEUE_WAIT_SECONDS = "gateway_identify_queue_wait_seconds", Histogram, [];
    /// Bytes of received events waiting for processing, for the whole
    /// process (`scope="process"`) or one shard (`scope="shard"`).
    /// Reserved: nothing records it yet.
    GATEWAY_BUFFERED_BYTES = "gateway_buffered_bytes", Gauge, ["scope"];
    /// How far a shard had to go because the bot's handlers fell behind:
    /// `0` it keeps up, `4` it closed its connection and waits offline, `5`
    /// the handlers caught up and it resumes, `6` they are still behind
    /// after a minute and it resumes all the same; back to `0` once the
    /// session goes on. The steps in between empty the queues of single
    /// keys, which belong to no shard: `rda_events_dropped_total` and
    /// `rda_events_abandoned_total` count those.
    GATEWAY_BACKPRESSURE_LEVEL = "gateway_backpressure_level", Gauge, ["shard"];
    /// Connections a shard closed with a resume to let processing catch up.
    GATEWAY_BACKPRESSURE_RESUMES_TOTAL = "gateway_backpressure_resumes_total", Counter, ["shard"];
    /// Dispatch events received, by event name.
    GATEWAY_EVENTS_TOTAL = "gateway_events_total", Counter, ["event"];
    /// Messages dropped because they were larger than the message limit.
    GATEWAY_OVERSIZED_TOTAL = "gateway_oversized_total", Counter, ["event"];
    /// Guilds whose `GUILD_CREATE` was lost (too large, or did not parse)
    /// three times in a row on a shard; counted once each time a guild
    /// reaches the third loss.
    GATEWAY_GUILD_OVERSIZED_REPEATED_TOTAL = "gateway_guild_oversized_repeated_total", Counter, ["shard"];
    /// Messages that could not be decompressed.
    GATEWAY_DECOMPRESS_ERRORS_TOTAL = "gateway_decompress_errors_total", Counter, ["shard"];
    /// Sequence numbers that skipped ahead.
    GATEWAY_SEQ_GAPS_TOTAL = "gateway_seq_gaps_total", Counter, ["shard"];
    /// Sequence numbers received twice.
    GATEWAY_SEQ_DUPLICATES_TOTAL = "gateway_seq_duplicates_total", Counter, ["shard"];
    /// How long an outgoing gateway command waited for the send limit.
    /// Reserved: nothing records it yet.
    GATEWAY_OUTBOUND_WAIT_SECONDS = "gateway_outbound_wait_seconds", Histogram, [];

    // Pipeline.
    /// Known events whose payload could not be parsed.
    EVENTS_PARSE_FAILED_TOTAL = "events_parse_failed_total", Counter, ["event"];
    /// Events of a type this version of RDA does not know.
    EVENTS_UNKNOWN_TOTAL = "events_unknown_total", Counter, [];
    /// Events dropped before reaching handlers, by reason: `oversized` (a
    /// message larger than the limit), `interactions_full` (too many
    /// interactions waited for a handler) or `low_priority` (too many
    /// presence and typing events waited; the oldest are dropped).
    EVENTS_DROPPED_TOTAL = "events_dropped_total", Counter, ["reason"];
    /// Queued events given up on because their handlers fell too far
    /// behind, by reason: `key_cap` (one key, such as a channel, had more
    /// bytes waiting than allowed, and its oldest events were removed),
    /// `budget` (the memory for received events was nearly full, and the
    /// key that held the most of it was emptied) or
    /// `pre_close` (the gateway pipeline had no room and the fullest key was
    /// emptied; the bot client's executor always has room, so only a
    /// dispatcher of your own around it can cause this).
    EVENTS_ABANDONED_TOTAL = "events_abandoned_total", Counter, ["reason"];
    /// Events quarantined because processing them panicked twice.
    EVENTS_QUARANTINED_TOTAL = "events_quarantined_total", Counter, [];
    /// How long a large event waited for the parse pool.
    /// Reserved: nothing records it yet; the pool's own counters
    /// (`ParsePool::stats` in `rda-gateway`) have the number of waits, their
    /// sum and the longest.
    LARGE_PARSE_WAIT_SECONDS = "large_parse_wait_seconds", Histogram, [];

    // Model.
    /// Fields that received objects lacked although RDA expects them, by
    /// model type and JSON field name. The object was kept and the field
    /// read as its default (empty text, zero, `false` or an empty list);
    /// only frequently received types are this lenient, others fail to
    /// parse. A count that keeps rising means Discord changed a payload:
    /// update RDA, or report it.
    MODEL_MISSING_FIELD_TOTAL = "model_missing_field_total", Counter, ["type", "field"];
    /// Parts of received payloads RDA could only read in part, by model
    /// type and reason: `dropped` (an element of a list did not parse and
    /// was left out, so the rest of the payload was kept), `unknown_value`
    /// (an enum value this version does not know, kept as `Unknown`) or
    /// `unknown_variant` (an object shape this version does not know,
    /// kept as `Unknown`). Rising counts mean Discord sends something new:
    /// update RDA, or report it.
    MODEL_ELEMENTS_DEGRADED_TOTAL = "model_elements_degraded_total", Counter, ["type", "reason"];

    // Executor.
    /// Ordering keys with queued or running events.
    EXECUTOR_ACTIVE_KEYS = "executor_active_keys", Gauge, [];
    /// How many events wait behind one key.
    EXECUTOR_KEY_QUEUE_DEPTH = "executor_key_queue_depth", Histogram, [];
    /// Keys whose running handler held them so long that later events
    /// waited.
    EXECUTOR_KEY_STUCK_TOTAL = "executor_key_stuck_total", Counter, [];
    /// How long a handler ran.
    HANDLER_DURATION_SECONDS = "handler_duration_seconds", Histogram, ["handler"];
    /// Errors handlers returned, by handler and error kind (`kind` is the
    /// error's stable code, such as `rate-limited`).
    HANDLER_ERRORS_TOTAL = "handler_errors_total", Counter, ["handler", "kind"];
    /// Handlers that panicked.
    HANDLER_PANICS_TOTAL = "handler_panics_total", Counter, ["handler"];
    /// `1` while a handler's circuit breaker is open, `0` otherwise.
    HANDLER_CIRCUIT_OPEN = "handler_circuit_open", Gauge, ["handler"];

    // Process.
    /// Tasks of RDA that panicked and were started again, by name:
    /// `shard` (the connection of a gateway shard, which resumes its
    /// session on a new one),
    /// `event_lane` (runs the queued events of one key, such as a channel;
    /// a handler that panics while it runs does not end it), or the name
    /// given to an `rda_rt::tokio::Supervised` that has a sink.
    TASK_RESTARTS_TOTAL = "task_restarts_total", Counter, ["task"];
    /// How long the async runtime was blocked, measured by a timer firing
    /// more than two seconds late; shorter blocks are not recorded. A
    /// client with a clock of its own does not measure it. On Windows,
    /// waking up from standby counts too.
    RUNTIME_STALL_SECONDS = "runtime_stall_seconds", Histogram, [];
    /// The memory pressure on the bot, from the Linux kernel's pressure
    /// stall information for its control group (or, without one, the whole
    /// machine), over the last ten seconds: `0` none, `1` some task waited
    /// for memory at least 10% of the time, `2` every task did at once.
    /// Not reported on other systems or when the kernel does not measure
    /// it.
    MEMORY_PRESSURE_LEVEL = "memory_pressure_level", Gauge, [];
    /// `1` while the bot runs in a degraded mode, `0` otherwise.
    DEGRADED_MODE = "degraded_mode", Gauge, ["mode"];
    /// `1` once the bot stopped for a reason it cannot recover from, such
    /// as a revoked token.
    FATAL_STATE = "fatal_state", Gauge, ["reason"];
    /// Always `1`; its labels carry the RDA version and enabled features.
    BUILD_INFO = "build_info", Gauge, ["version", "features"];
    /// `1` while the bot writes a recording of its traffic, `0` otherwise.
    RECORDING_ACTIVE = "recording_active", Gauge, [];
    /// `1` while the bot runs a dry run (changing REST calls are not
    /// sent), `0` otherwise.
    DRY_RUN = "dry_run", Gauge, [];
    /// Entries a recording dropped because its writer fell behind.
    RECORDING_DROPPED_TOTAL = "recording_dropped_total", Counter, [];

    // Cache.
    /// Cached entities, by resource type.
    CACHE_ENTITIES = "cache_entities", Gauge, ["resource"];
    /// The estimated memory the cache uses, by resource type.
    CACHE_BYTES_ESTIMATE = "cache_bytes_estimate", Gauge, ["resource"];
    /// Entities removed by cache sweepers or limits, by resource type.
    CACHE_EVICTIONS_TOTAL = "cache_evictions_total", Counter, ["resource"];
    /// Cached guilds per cache state.
    CACHE_GUILDS = "cache_guilds", Gauge, ["state"];
    /// Refreshes of suspect cached guilds over REST, by outcome:
    /// `fetched` (the guild was fetched and handed to the cache) or
    /// `failed` (a request failed or the cache could not take it) or `gone`
    /// (the bot is no longer in the guild, which is removed from the
    /// cache).
    CACHE_REFRESH_TOTAL = "cache_refresh_total", Counter, ["outcome"];
    /// Channels that became visible (`revealed`) or hidden (`hidden`) to
    /// the bot.
    CHANNEL_VISIBILITY_CHANGES_TOTAL = "channel_visibility_changes_total", Counter, ["direction"];

    // REST.
    /// REST requests, by route template, method and response status.
    REST_REQUESTS_TOTAL = "rest_requests_total", Counter, ["route", "method", "status"];
    /// How long REST requests took, by route template.
    REST_REQUEST_DURATION_SECONDS = "rest_request_duration_seconds", Histogram, ["route"];
    /// How long requests waited for the rate limiter, by priority.
    REST_RATELIMIT_WAIT_SECONDS = "rest_ratelimit_wait_seconds", Histogram, ["priority"];
    /// `429 Too Many Requests` responses, by scope (`user`, `global`,
    /// `shared`).
    REST_429_TOTAL = "rest_429_total", Counter, ["scope"];
    /// Invalid requests (responses 401, 403 and 429, except a 429 of the
    /// `shared` scope) in the current 10-minute window; Discord bans an IP
    /// address that reaches 10,000.
    // discord: topics/rate-limits.mdx, "Invalid Request Limit".
    REST_INVALID_REQUESTS_WINDOW = "rest_invalid_requests_window", Gauge, [];
    /// Requests sent again after a retryable failure.
    REST_RETRIES_TOTAL = "rest_retries_total", Counter, [];
    /// `GET` requests that joined an identical one already in flight
    /// instead of being sent, by route template.
    REST_COALESCED_TOTAL = "rest_coalesced_total", Counter, ["route"];
    /// Changing requests a dry run refused, by method.
    REST_DRY_RUN_BLOCKED_TOTAL = "rest_dry_run_blocked_total", Counter, ["method"];
    /// Requests that timed out.
    REST_TIMEOUTS_TOTAL = "rest_timeouts_total", Counter, [];
    /// The state of a REST circuit breaker: `0` closed, `1` half-open, `2`
    /// open.
    REST_CIRCUIT_STATE = "rest_circuit_state", Gauge, ["class"];
    /// Message sends, edits and reactions waiting for the REST circuit
    /// breakers to close while the bot is gateway-only (every bot-token
    /// request is refused).
    REST_GATEWAY_ONLY_QUEUED = "rest_gateway_only_queued", Gauge, [];
    /// Requests that waited while the bot was gateway-only and were given
    /// up, by reason: `expired` (the breakers stayed open past the
    /// request's wait, at most 30 seconds) or `queue_full` (1,000 requests
    /// were already waiting).
    REST_GATEWAY_ONLY_DROPPED_TOTAL = "rest_gateway_only_dropped_total", Counter, ["reason"];
    /// Responses that looked like a Cloudflare ban.
    CLOUDFLARE_BAN_TOTAL = "cloudflare_ban_total", Counter, [];
    /// Failed DNS lookups, for REST requests (by the built-in transport),
    /// the gateway and voice servers.
    DNS_FAILURES_TOTAL = "dns_failures_total", Counter, [];
    /// Failed TLS handshakes with REST, gateway and voice servers, by kind:
    /// `certificate` (the server's certificate was not accepted), `alert`
    /// (the server refused the connection), `incompatible` (no common
    /// protocol version or cipher), `protocol` (the answer was not valid
    /// TLS, as from a proxy in between), `setup` (TLS could not be set up in
    /// the bot) or `other`.
    TLS_FAILURES_TOTAL = "tls_failures_total", Counter, ["kind"];
    /// Requests with the bot token that Discord answered with 401 although
    /// the token works (`GET /users/@me` accepted it right after), by route:
    /// the route needs other credentials.
    REST_AUTH_MISMATCH_TOTAL = "rest_auth_mismatch_total", Counter, ["route"];
    /// Pages fetched by paginated requests, by route template.
    REST_PAGINATION_PAGES_TOTAL = "rest_pagination_pages_total", Counter, ["route"];
    /// Uses of deprecated API items.
    DEPRECATED_USAGE_TOTAL = "deprecated_usage_total", Counter, ["item"];

    // Interactions.
    /// The time from receiving an interaction to acknowledging it, by
    /// interaction kind.
    INTERACTION_ACK_LATENCY_SECONDS = "interaction_ack_latency_seconds", Histogram, ["kind"];
    /// Interactions RDA deferred because the handler had not answered in
    /// time.
    INTERACTIONS_AUTODEFERRED_TOTAL = "interactions_autodeferred_total", Counter, [];
    /// Interactions a worker found already deferred by the gateway proxy
    /// when it went to send their initial response: it lost the
    /// interaction's claim and continued on the deferred path.
    INTERACTION_CLAIMS_LOST_TOTAL = "interaction_claims_lost_total", Counter, [];
    /// Interactions whose response window passed before they were answered.
    INTERACTIONS_EXPIRED_TOTAL = "interactions_expired_total", Counter, [];
    /// Interaction callbacks Discord rejected.
    INTERACTION_CALLBACK_FAILURES_TOTAL = "interaction_callback_failures_total", Counter, [];
    /// Interactions with a part of their data RDA could not read; their
    /// handlers ran with that part left unparsed.
    INTERACTION_PARSE_PARTIAL_TOTAL = "interaction_parse_partial_total", Counter, [];
    /// Edits RDA left out when it wanted to remove the buttons of its own
    /// message, of a closed View, a finished prompt or a flow that timed
    /// out, by reason: `token_expired` (an ephemeral answer cannot be edited
    /// 15 minutes after the interaction), `message_gone` (deleted, or
    /// ephemeral and out of the bot token's reach) or `failed` (any other
    /// error).
    EDITS_SKIPPED_TOTAL = "edits_skipped_total", Counter, ["reason"];
    /// Collectors waiting for events.
    COLLECTORS_ACTIVE = "collectors_active", Gauge, [];
    /// In-memory views waiting for interactions.
    VIEWS_ACTIVE = "views_active", Gauge, [];
    /// Collectors refused because too many were active.
    COLLECTORS_REJECTED_TOTAL = "collectors_rejected_total", Counter, [];

    // Clock.
    /// The estimated difference between the local clock and Discord's.
    CLOCK_SKEW_SECONDS = "clock_skew_seconds", Gauge, [];

    // Tasks.
    /// Runs of recurring tasks, by task and outcome.
    TASK_RUNS_TOTAL = "task_runs_total", Counter, ["task", "outcome"];
    /// Runs of recurring tasks that were still going when the next was due.
    TASK_OVERRUNS_TOTAL = "task_overruns_total", Counter, ["task"];

    // Jobs.
    /// Jobs saved by an enqueue, by job name.
    JOBS_ENQUEUED_TOTAL = "jobs_enqueued_total", Counter, ["kind"];
    /// Jobs claimed by workers, by queue.
    JOBS_CLAIMED_TOTAL = "jobs_claimed_total", Counter, ["queue"];
    /// Claimed jobs settled, by job name and outcome: `done`, `retry`,
    /// `snooze` (put back without using an attempt), `cancel`, `dead`,
    /// `expired` (too late for its misfire policy) or `fenced` (the claim
    /// was lost, so the result was dropped).
    JOBS_FINISHED_TOTAL = "jobs_finished_total", Counter, ["kind", "outcome"];
    /// Jobs due and waiting for a worker, by queue.
    JOBS_DUE = "jobs_due", Gauge, ["queue"];
    /// Jobs being run, by queue.
    JOBS_RUNNING = "jobs_running", Gauge, ["queue"];
    /// Jobs in the dead set, by queue. A rising value needs attention.
    JOBS_DEAD = "jobs_dead", Gauge, ["queue"];
    /// `1` while a worker of the queue is in catch-up mode (it fell behind
    /// and paces job starts until it has caught up), else `0`, by queue.
    JOBS_CATCH_UP = "jobs_catch_up", Gauge, ["queue"];
    /// Runs whose claim on their job was lost to a cancellation or another
    /// worker, by job name.
    JOB_LEASE_LOST_TOTAL = "job_lease_lost_total", Counter, ["kind"];
    /// How long job runs took, from the start of a run to its end
    /// (success, failure, panic or timeout), by job name. Runs stopped
    /// because their claim was lost are not measured.
    JOB_DURATION_SECONDS = "job_duration_seconds", Histogram, ["kind"];
    /// How late claimed jobs were picked up, by queue: the time between
    /// the moment a job became due (its run time, or the lapse of an
    /// earlier claim) and its claim, both on the store's clock. A lag that
    /// grows means the workers do not keep up.
    JOB_SCHEDULE_LAG_SECONDS = "job_schedule_lag_seconds", Histogram, ["queue"];
    /// How many attempts jobs used, by job name, observed once per job
    /// when a run ends it for good: it completed, or it moved to the dead
    /// set.
    JOB_ATTEMPTS = "job_attempts", Histogram, ["kind"];

    // Voice.
    /// DAVE (end-to-end encryption) transitions executed in voice calls:
    /// protocol version changes and new MLS epochs, which happen when
    /// members join or leave.
    VOICE_DAVE_TRANSITIONS_TOTAL = "voice_dave_transitions_total", Counter, [];
    /// DAVE failures in voice calls, by kind: `encrypt` (an outgoing frame
    /// could not be encrypted), `decrypt` (a received frame could not be
    /// decrypted outside a key change), `commit` (a group change from
    /// the voice server could not be applied, and the bot asked to be
    /// added again), `transition` (a transition could not be prepared or
    /// executed) or `recovery` (received frames kept failing, and the bot
    /// rejoined the group).
    VOICE_DAVE_FAILURES_TOTAL = "voice_dave_failures_total", Counter, ["kind"];
    /// Voice connections refused because the channel requires DAVE and the
    /// bot was built without it (close code 4017).
    VOICE_DAVE_REQUIRED_TOTAL = "voice_dave_required_total", Counter, [];

    // Lavalink.
    /// Whether the bot is connected to a Lavalink node (1) or not (0). New
    /// players go to connected nodes only. Worth an alert when it stays 0.
    LAVALINK_NODE_UP = "lavalink_node_up", Gauge, ["node"];
    /// Connections to a Lavalink node that failed, by kind: `connect_fail`
    /// (it could not be opened) or `closed` (it ended, or the node sent
    /// nothing for too long). The client connects again each time.
    LAVALINK_NODE_FAILURES_TOTAL = "lavalink_node_failures_total", Counter, ["node", "kind"];
    /// Players that play a track on a Lavalink node, of all its clients, as
    /// the node reports it once a minute.
    LAVALINK_NODE_PLAYING_PLAYERS = "lavalink_node_playing_players", Gauge, ["node"];
    /// The load score of a Lavalink node, from what it reports once a
    /// minute: the playing players, plus penalties for processor load and for
    /// missing audio frames. New players go to the node with the lowest one.
    LAVALINK_NODE_PENALTY = "lavalink_node_penalty", Gauge, ["node"];
    /// Players moved away from a Lavalink node (the `node` label) because it
    /// was down.
    LAVALINK_PLAYERS_MOVED_TOTAL = "lavalink_players_moved_total", Counter, ["node"];
    /// Tracks that went wrong on a Lavalink node, by kind: `exception`
    /// (loading or decoding failed) or `stuck` (no audio came for too long;
    /// it may still go on).
    LAVALINK_TRACK_FAILURES_TOTAL = "lavalink_track_failures_total", Counter, ["node", "kind"];

    // Proxy. `rda-proxy` serves these on its own `/metrics` (and exports
    // them over OTLP); a bot never reports them. Their text is the help
    // the proxies have always served, so it stays as it is.
    /// Requests the proxy answered itself instead of forwarding them, by
    /// reason.
    PROXY_REFUSALS_TOTAL = "proxy_refusals_total", Counter, ["reason"];
    /// Requests the proxy could not exchange with Discord.
    PROXY_UPSTREAM_ERRORS_TOTAL = "proxy_upstream_errors_total", Counter, [];
    /// Whether the last call to the rate limits shared in Redis succeeded
    /// (1) or the proxy uses its fallback (0).
    PROXY_SHARED_LIMITS_UP = "proxy_shared_limits_up", Gauge, [];
    /// Times a request waited because a bucket or the global limit was
    /// used up across the proxy cluster.
    PROXY_SHARED_LIMIT_WAITS_TOTAL = "proxy_shared_limit_waits_total", Counter, [];
    /// Calls to the rate limits shared in Redis that failed.
    PROXY_SHARED_LIMIT_ERRORS_TOTAL = "proxy_shared_limit_errors_total", Counter, [];
    /// Gateway events the proxy stored in the broker.
    PROXY_GATEWAY_PUBLISHED_TOTAL = "proxy_gateway_published_total", Counter, [];
    /// Publish round trips to the broker that failed and were retried.
    PROXY_GATEWAY_PUBLISH_FAILURES_TOTAL = "proxy_gateway_publish_failures_total", Counter, [];
    /// Batches of events the proxy could not write to the cache
    /// projection in Redis.
    PROXY_GATEWAY_PROJECTION_FAILURES_TOTAL = "proxy_gateway_projection_failures_total", Counter, [];
    /// Gateway commands from workers, by outcome: sent on the shard,
    /// failed, stale (waited too long), rejected (did not decode).
    PROXY_GATEWAY_COMMANDS_TOTAL = "proxy_gateway_commands_total", Counter, ["outcome"];
    /// Shards this proxy runs.
    PROXY_GATEWAY_SHARDS = "proxy_gateway_shards", Gauge, [];
    /// Shards of this proxy with a gateway session.
    PROXY_GATEWAY_SHARDS_CONNECTED = "proxy_gateway_shards_connected", Gauge, [];
    /// Interactions the gateway proxy's automatic defer
    /// (`rda-proxy gateway --auto-defer-after`) decided on, by outcome:
    /// `sent` (deferred by the proxy), `failed` (Discord refused the defer
    /// or it could not be sent; the claim was released so a worker can
    /// still answer), `read` (a worker read it in time), `answered` (a
    /// worker answered first), `late` (no decision in time, or Redis
    /// failed), `skipped` (the workers' registry does not allow it) or
    /// `dropped` (too many waiting). Served by the proxy's own `/metrics`.
    PROXY_GATEWAY_AUTO_DEFER_TOTAL = "proxy_gateway_auto_defer_total", Counter, ["outcome"];

    // Monetization.
    /// Entitlement changes not delivered again because another source
    /// (the gateway or webhook events) or an earlier delivery already
    /// reported them, or because they arrived after a later change.
    ENTITLEMENT_DUPLICATES_TOTAL = "entitlement_duplicates_total", Counter, [];
    /// Entitlement changes no event reported, found by listing the
    /// application's entitlements and delivered by reconciliation.
    ENTITLEMENT_RECONCILED_TOTAL = "entitlement_reconciled_total", Counter, [];
}

/// The catalog entry for the metric named `name`, or `None` if RDA has no
/// such metric.
pub fn find(name: &str) -> Option<&'static MetricInfo> {
    CATALOG.iter().find(|metric| metric.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_conventions_and_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for metric in CATALOG {
            let name = metric.name;
            assert!(seen.insert(name), "{name} is declared twice");
            assert!(name.starts_with(PREFIX), "{name}");
            assert!(
                name.bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'),
                "{name}"
            );
            assert_eq!(
                metric.kind == MetricKind::Counter,
                name.ends_with("_total"),
                "{name}: only counters end in _total"
            );
            for label in metric.labels {
                assert!(label::ALL.contains(label), "{name}: unknown label {label}");
            }
        }
    }

    #[test]
    fn find_returns_the_entry() {
        let status = find(GATEWAY_SHARD_STATUS).unwrap();
        assert_eq!(status.kind, MetricKind::Gauge);
        assert_eq!(status.labels, &[label::SHARD, label::STATE]);
        assert!(find("rda_unknown").is_none());
    }
}
