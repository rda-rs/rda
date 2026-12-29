//! Publishing one shard's dispatches to the broker.
//!
//! The shard task hands every dispatch over with its sequence token. The
//! publisher batches what is waiting, publishes the batch in one round
//! trip, and drops the tokens only once Redis has stored it: the shard's
//! watermark is therefore the highest sequence number up to which every
//! event is in the broker, and a restart resumes from there without losing
//! what was received but not yet published.
//!
//! Once a batch is stored, its events are applied to the proxy's minimal
//! cache at their stream entry IDs, the same positions workers order their
//! caches by: a partition snapshot from this cache tells a worker exactly
//! which events it already reflects. After a `READY`, the publisher adds a
//! control envelope per partition with the shard's guilds there (see
//! [`rda_gateway::source::control`]), so workers drop guilds the new
//! session no longer has. With the cache projection on, the same events
//! are then written to it.

use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;

use rda_base::metrics::{self, MetricsSink as _, Registry};
use rda_base::time::Clock;
use rda_cache::{Cache, EventPosition};
use rda_gateway::dispatch::Payload;
use rda_gateway::persist::generation::ReadyWatch;
use rda_gateway::pipeline::lost_guilds::{Loss, LostGuildCreates};
use rda_gateway::pipeline::process::{mark_unparsed, parse};
use rda_gateway::pipeline::watermark::SeqToken;
use rda_gateway::shard::peek::peek;
use rda_gateway::shard::task::ShardEvent;
use rda_gateway::source::EventEnvelope;
use rda_gateway::source::control::{SHARD_GUILDS, ShardGuilds};
use rda_model::gateway::{DispatchEvent, EventKind, GuildCreate};
use rda_redis::RedisCacheProjection;
use rda_redis::broker::EntryId;
use rda_rt::tokio::Cancellation;
use rda_store::{StoreError, StoreErrorKind};
use serde::Deserialize;
use tokio::sync::mpsc;

use super::bus::Bus;
use super::commands::Routes;
use super::defer::DeferQueue;
use super::health::GatewayStats;

/// Events published in one round trip at most.
const BATCH: usize = 256;
/// The first wait after a failed publish; it doubles up to [`MAX_BACKOFF`].
const BACKOFF: Duration = Duration::from_millis(200);
const MAX_BACKOFF: Duration = Duration::from_secs(5);

/// Events that never change what the minimal cache keeps (guild
/// structure, the bot's member and voice state) and are frequent: they are
/// not parsed for it.
const NOT_CACHED: &[&str] = &[
    "MESSAGE_CREATE",
    "MESSAGE_UPDATE",
    "MESSAGE_DELETE",
    "MESSAGE_DELETE_BULK",
    "MESSAGE_REACTION_ADD",
    "MESSAGE_REACTION_REMOVE",
    "MESSAGE_REACTION_REMOVE_ALL",
    "MESSAGE_REACTION_REMOVE_EMOJI",
    "MESSAGE_POLL_VOTE_ADD",
    "MESSAGE_POLL_VOTE_REMOVE",
    "TYPING_START",
    "PRESENCE_UPDATE",
    "INTERACTION_CREATE",
    "GUILD_MEMBERS_CHUNK",
    "GUILD_AUDIT_LOG_ENTRY_CREATE",
    "VOICE_SERVER_UPDATE",
    "VOICE_CHANNEL_EFFECT_SEND",
    "RESUMED",
];

/// The policy of the proxy's cache: guild structure (metadata, roles,
/// channels, threads, emojis, stickers, stage instances, scheduled
/// events) and the bot's own member and voice state. Nothing personal
/// beyond the bot itself.
pub(crate) fn minimal_policy() -> rda_cache::CachePolicy {
    rda_cache::CachePolicy::default()
        .members(rda_cache::MemberPolicy::own())
        .entitlements(false)
        .subscriptions(false)
}

/// What READY's payload says about the session.
#[derive(Deserialize)]
struct Ready<'a> {
    #[serde(borrow)]
    session_id: &'a str,
}

/// What a `GUILD_MEMBERS_CHUNK` says about the request it answers.
// discord: discord-api-docs developers/events/gateway-events.mdx, "Guild
// Members Chunk": chunk_index, chunk_count and the request's nonce.
#[derive(Deserialize)]
struct Chunk<'a> {
    #[serde(borrow)]
    nonce: Option<Cow<'a, str>>,
    chunk_index: Option<u64>,
    chunk_count: Option<u64>,
}

/// What a `RATE_LIMITED` says about the refused request.
// discord: discord-api-docs developers/events/gateway-events.mdx, "Rate
// Limited": for opcode 8, `meta` holds the guild and the nonce.
#[derive(Deserialize)]
struct Limited<'a> {
    #[serde(borrow)]
    meta: Option<LimitedMeta<'a>>,
}

#[derive(Deserialize)]
struct LimitedMeta<'a> {
    #[serde(borrow)]
    nonce: Option<Cow<'a, str>>,
}

/// Where the published events are applied: the proxy's own cache and,
/// when it is on, the cache projection in Redis.
pub(crate) struct Caches {
    pub(crate) cache: Arc<Cache>,
    pub(crate) projection: Option<Arc<RedisCacheProjection>>,
    /// The `GUILD_CREATE`s each guild lost in a row, shared by all shards
    /// of the proxy: a guild whose `GUILD_CREATE` is lost every time is
    /// reported loudly on the third loss.
    pub(crate) lost: Arc<LostGuildCreates>,
    /// Where the third loss is counted
    /// (`rda_gateway_guild_oversized_repeated_total{shard}`).
    pub(crate) metrics: Arc<Registry>,
}

/// Publishes the dispatches of shard `shard` of `total` from `events` until
/// the shard task ends and everything it sent is published, and applies
/// them to `caches`. `session_id` is the session the shard resumes, if any;
/// READY replaces it.
///
/// The answers to member requests of workers go to the partition `routes`
/// names for their nonce.
///
/// Every stored `INTERACTION_CREATE` is handed to `defer`, when the proxy
/// defers interactions (`--auto-defer-after`).
///
/// While `hold` holds the shard's generation (a new generation prepared
/// next to the serving one during a reshard), its events are dropped:
/// neither published nor applied to the caches. Their sequence numbers
/// complete, so the shard's watermark passes them; the serving generation
/// publishes the same events.
///
/// When `stop` fires, the publisher gives up: what is still unpublished is
/// dropped unfinished, so the watermark stays before it and the next start
/// resumes from there.
///
/// Returns the highest session epoch it saw: a session started later in the
/// shard's place counts from above it.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run(
    (shard, total): (u32, u32),
    mut events: mpsc::Receiver<ShardEvent>,
    broker: Bus,
    caches: Caches,
    mut session_id: Option<String>,
    clock: Arc<dyn Clock>,
    stats: Arc<GatewayStats>,
    routes: Arc<Routes>,
    defer: Option<DeferQueue>,
    hold: Option<Arc<ReadyWatch>>,
    stop: Cancellation,
) -> u64 {
    let mut epoch = 0;
    let mut envelopes = Vec::with_capacity(BATCH);
    // Per envelope: whether to apply it to the cache once stored.
    let mut apply = Vec::with_capacity(BATCH);
    let mut held = Vec::with_capacity(BATCH);
    // Members in chunks are not parsed for the cache, but the projection
    // keeps them when it keeps members.
    let chunks = caches
        .projection
        .as_ref()
        .is_some_and(|projection| projection.keeps_members());
    let mut projected = Vec::new();
    loop {
        let first = tokio::select! {
            biased;
            () = stop.cancelled() => None,
            event = events.recv() => event,
        };
        let Some(first) = first else { break };
        let mut next = Some(first);
        while let Some(event) = next.take() {
            if let ShardEvent::Dispatch { seq: Some(seq), .. } = &event {
                epoch = epoch.max(seq.epoch());
            }
            if hold.as_ref().is_some_and(|hold| hold.is_held()) {
                // Withheld: the serving generation publishes it. The
                // session it starts is still the one later events belong to.
                if let ShardEvent::Dispatch { frame, .. } = &event
                    && let Some(started) = ready_session(frame)
                {
                    session_id = Some(started);
                }
                drop(event);
                if envelopes.len() < BATCH {
                    next = events.try_recv().ok();
                }
                continue;
            }
            if let ShardEvent::Disconnected { .. } = event {
                stats.set_session((shard, total), false);
            }
            // A guild whose GUILD_CREATE was too large was never filled.
            if let ShardEvent::Oversized(dropped) = &event
                && dropped.event == Some(EventKind::GuildCreate)
                && let Some(guild) = dropped.guild_id
            {
                caches.cache.mark_for_refetch(guild);
                caches.lost.lost(
                    shard,
                    guild,
                    Loss::Oversized,
                    dropped.bytes,
                    Some(&*caches.metrics),
                );
            }
            if let ShardEvent::Dispatch {
                frame, seq, charge, ..
            } = event
            {
                if let Some(envelope) = envelope(
                    shard,
                    &broker,
                    &frame,
                    seq.as_ref(),
                    &mut session_id,
                    &routes,
                    &*clock,
                ) {
                    // discord: discord-api-docs developers/events/gateway.mdx:
                    // READY starts a session, RESUMED continues one.
                    if matches!(&*envelope.t, "READY" | "RESUMED") {
                        stats.set_session((shard, total), true);
                    }
                    let controls = if &*envelope.t == "READY" {
                        controls(&envelope, total, broker.partition_count())
                    } else {
                        Vec::new()
                    };
                    apply.push(
                        !NOT_CACHED.contains(&&*envelope.t)
                            || (chunks && &*envelope.t == "GUILD_MEMBERS_CHUNK"),
                    );
                    envelopes.push(envelope);
                    // Right behind READY in every partition, before the
                    // new session's other events.
                    for control in controls {
                        apply.push(false);
                        envelopes.push(control);
                    }
                }
                held.push((seq, charge));
            }
            if envelopes.len() < BATCH {
                next = events.try_recv().ok();
            }
        }
        if envelopes.is_empty() {
            // Nothing to publish (a held generation's events, or no
            // dispatch): the sequence numbers complete now.
            apply.clear();
            held.clear();
            continue;
        }
        let Some(ids) = publish(&broker, &envelopes, &*clock, &stats, &stop).await else {
            break;
        };
        for ((envelope, id), apply) in envelopes.iter().zip(ids).zip(&apply) {
            let Some(id) = id else {
                too_large(&caches, envelope);
                continue;
            };
            if let Some(defer) = &defer
                && &*envelope.t == "INTERACTION_CREATE"
                && let Ok(peeked) = peek(&envelope.raw)
                && let Some(data) = peeked.data(&envelope.raw)
            {
                defer.offer(envelope.partition, id, data);
            }
            if *apply
                && let Some(event) = apply_to(&caches, envelope, id)
                && caches.projection.is_some()
            {
                projected.push((event, EventPosition::new(id.millis, id.seq)));
            }
        }
        if let Some(projection) = &caches.projection
            && !projected.is_empty()
        {
            let events: Vec<_> = projected.iter().map(|(event, at)| (event, *at)).collect();
            if let Err(error) = projection.apply(&events).await {
                stats.projection_failure();
                tracing::warn!(
                    %error,
                    shard,
                    "cannot write to the cache projection; its guilds are removed from it once \
                     Redis answers again"
                );
            }
            projected.clear();
        }
        envelopes.clear();
        apply.clear();
        // Stored: the watermark may pass these now.
        held.clear();
    }
    events.close();
    for (seq, _) in held.drain(..) {
        if let Some(seq) = seq {
            seq.leave_unfinished();
        }
    }
    while let Ok(event) = events.try_recv() {
        event.leave_unfinished();
    }
    epoch
}

/// The envelope of a dispatch frame; `None` for a frame that is not a
/// dispatch (it cannot be, as the shard task peeked it).
fn envelope(
    shard: u32,
    broker: &Bus,
    frame: &bytes::Bytes,
    seq: Option<&SeqToken>,
    session_id: &mut Option<String>,
    routes: &Routes,
    clock: &dyn Clock,
) -> Option<EventEnvelope> {
    let peeked = peek(frame).ok()?;
    let name = peeked
        .event_name(frame)
        .and_then(|name| std::str::from_utf8(name).ok())?
        .to_owned();
    if name == "READY"
        && let Some(started) = ready_session(frame)
    {
        *session_id = Some(started);
    }
    let (epoch, number) = match seq {
        Some(token) => (token.epoch(), token.seq()),
        None => (0, peeked.seq.unwrap_or(0)),
    };
    let routed = if routes.is_empty() {
        None
    } else {
        peeked
            .data(frame)
            .and_then(|data| reply_route(shard, &name, data, routes, clock))
    };
    let mut envelope = EventEnvelope::new(
        shard,
        session_id.as_deref().unwrap_or_default(),
        epoch,
        number,
        routed.unwrap_or_else(|| broker.partition_of(shard, frame)),
        name,
        frame.clone(),
        clock.wall(),
    );
    // The event's trace starts here, where the gateway received it; the
    // worker that handles it continues the trace below this span (the one
    // exported, with span export on).
    let span = tracing::info_span!(
        "gateway.receive",
        shard,
        event = %envelope.t,
        seq = number,
        trace_id = tracing::field::Empty,
    );
    let trace = crate::telemetry::begin(&span, None);
    envelope.traceparent = Some(trace.traceparent().into());
    Some(envelope)
}

/// The session a `READY` frame starts; `None` for any other frame.
fn ready_session(frame: &[u8]) -> Option<String> {
    let peeked = peek(frame).ok()?;
    if peeked.event_name(frame)? != b"READY" {
        return None;
    }
    // discord: developers/events/gateway-events.mdx, "Ready": `d.session_id`.
    let ready = serde_json::from_slice::<Ready<'_>>(peeked.data(frame)?).ok()?;
    Some(ready.session_id.to_owned())
}

/// The control envelopes for the READY `ready` of a shard of `total`: one
/// per partition, with the shard's guilds there.
fn controls(ready: &EventEnvelope, total: u32, partitions: u32) -> Vec<EventEnvelope> {
    let Some(lists) = ShardGuilds::from_ready(&ready.raw, ready.shard, total, partitions) else {
        tracing::warn!(
            shard = ready.shard,
            "READY does not parse; workers keep their guild lists"
        );
        return Vec::new();
    };
    lists
        .into_iter()
        .map(|list| {
            let partition = list.partition;
            // Sequence number 0: its deduplication key never equals an
            // event's.
            EventEnvelope::new(
                ready.shard,
                ready.session_id.clone(),
                ready.session_epoch,
                0,
                partition,
                SHARD_GUILDS,
                list.frame(),
                ready.received_at,
            )
        })
        .collect()
}

/// Applies the stored event `envelope` to the proxy's cache in `caches` at
/// its entry ID `id`; returns the parsed event.
///
/// A `GUILD_CREATE` that does not parse counts as lost for its guild, one
/// that parses starts the guild's count over, and so does a `GUILD_DELETE`
/// for a guild the bot left.
fn apply_to(caches: &Caches, envelope: &EventEnvelope, id: EntryId) -> Option<DispatchEvent> {
    let cache = &*caches.cache;
    let event = match parse(envelope.raw.clone()) {
        Payload::Event(event) => event,
        // The cache misses what the event changed; its guild refills.
        Payload::ParseError(failed) => {
            mark_unparsed(cache, &failed);
            if failed.kind == EventKind::GuildCreate
                && let Some(guild) = failed.guild_id()
            {
                caches.lost.lost(
                    envelope.shard,
                    guild,
                    Loss::Unparsed,
                    failed.raw.len(),
                    Some(&*caches.metrics),
                );
            }
            return None;
        }
        _ => return None,
    };
    match &event {
        DispatchEvent::GuildCreate(created) => {
            if let GuildCreate::Available(guild) = &**created {
                caches.lost.forget(guild.id);
            }
        }
        // discord: developers/events/gateway-events.mdx, "Guild Delete":
        // `unavailable` unset means the bot left the guild.
        DispatchEvent::GuildDelete(deleted) if deleted.unavailable.is_none() => {
            caches.lost.forget(deleted.id);
        }
        _ => {}
    }
    let at = EventPosition::new(id.millis, id.seq);
    let applied = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = cache.apply_at(&event, at);
    }));
    if applied.is_err() {
        // The guild's data may be torn; a worker that loads it would
        // inherit that, so the guild is marked and refills.
        if let Some(guild) = event.guild_id() {
            cache.mark_suspect(guild);
        }
        tracing::error!(shard = envelope.shard, event = %envelope.t, "applying an event to the cache panicked");
    }
    Some(event)
}

/// The partition a worker asked the answer to its member request in, for
/// a `GUILD_MEMBERS_CHUNK` or `RATE_LIMITED` with `data`.
fn reply_route(
    shard: u32,
    name: &str,
    data: &[u8],
    routes: &Routes,
    clock: &dyn Clock,
) -> Option<u32> {
    let (nonce, last) = match name {
        "GUILD_MEMBERS_CHUNK" => {
            let chunk: Chunk<'_> = serde_json::from_slice(data).ok()?;
            let last = match (chunk.chunk_index, chunk.chunk_count) {
                (Some(index), Some(count)) => index + 1 >= count,
                _ => true,
            };
            (chunk.nonce?, last)
        }
        // A refused request gets no chunks.
        "RATE_LIMITED" => {
            let limited: Limited<'_> = serde_json::from_slice(data).ok()?;
            (limited.meta?.nonce?, true)
        }
        _ => return None,
    };
    routes.route(shard, &nonce, last, clock.mono())
}

/// An event the broker never takes was dropped: counts it, and marks its
/// guild, whose data misses it now.
fn too_large(caches: &Caches, envelope: &EventEnvelope) {
    let bytes = envelope.raw.len();
    tracing::error!(
        shard = envelope.shard,
        event = %envelope.t,
        bytes,
        "dropped an event larger than the broker accepts; raise the broker's message size limit"
    );
    caches
        .metrics
        .increment(metrics::EVENTS_DROPPED_TOTAL, &["oversized"]);
    let Payload::Event(event) = parse(envelope.raw.clone()) else {
        return;
    };
    let Some(guild) = event.guild_id() else {
        return;
    };
    caches.cache.mark_for_refetch(guild);
    if matches!(event, DispatchEvent::GuildCreate(_)) {
        caches.lost.lost(
            envelope.shard,
            guild,
            Loss::Oversized,
            bytes,
            Some(&*caches.metrics),
        );
    }
}

/// Publishes `envelopes`, retrying with backoff until the broker stores
/// them, and returns their entry IDs, with `None` for an envelope larger
/// than the broker accepts; `None` if `stop` fired first.
async fn publish(
    broker: &Bus,
    envelopes: &[EventEnvelope],
    clock: &dyn Clock,
    stats: &GatewayStats,
    stop: &Cancellation,
) -> Option<Vec<Option<EntryId>>> {
    let publish = |envelopes| broker.publish(envelopes);
    publish_with(publish, envelopes, clock, stats, stop).await
}

/// [`publish`] through the call `publish`.
async fn publish_with<'a, F>(
    publish: impl Fn(&'a [EventEnvelope]) -> F,
    envelopes: &'a [EventEnvelope],
    clock: &dyn Clock,
    stats: &GatewayStats,
    stop: &Cancellation,
) -> Option<Vec<Option<EntryId>>>
where
    F: Future<Output = Result<Vec<EntryId>, StoreError>>,
{
    // One request, unless one of the envelopes is too large: then each on
    // its own. Those stored already are repeats, which workers drop.
    if let Some(ids) = publish_batch(&publish, envelopes, clock, stats, stop).await? {
        return Some(ids.into_iter().map(Some).collect());
    }
    if envelopes.len() == 1 {
        return Some(vec![None]);
    }
    let mut out = Vec::with_capacity(envelopes.len());
    for envelope in envelopes.chunks(1) {
        let stored = publish_batch(&publish, envelope, clock, stats, stop).await?;
        out.push(stored.and_then(|ids| ids.into_iter().next()));
    }
    Some(out)
}

/// Publishes `envelopes` in one request, retrying; the inner `None` when
/// one of them is too large, the outer one if `stop` fired first.
async fn publish_batch<'a, F>(
    publish: &impl Fn(&'a [EventEnvelope]) -> F,
    envelopes: &'a [EventEnvelope],
    clock: &dyn Clock,
    stats: &GatewayStats,
    stop: &Cancellation,
) -> Option<Option<Vec<EntryId>>>
where
    F: Future<Output = Result<Vec<EntryId>, StoreError>>,
{
    let mut backoff = BACKOFF;
    loop {
        match publish(envelopes).await {
            Ok(ids) => {
                let count = u64::try_from(envelopes.len()).unwrap_or(u64::MAX);
                stats.published(count);
                return Some(Some(ids));
            }
            Err(error) if error.kind() == StoreErrorKind::TooLarge => return Some(None),
            Err(error) => {
                stats.publish_failure();
                tracing::warn!(%error, events = envelopes.len(), "publishing to the broker failed; retrying");
            }
        }
        tokio::select! {
            biased;
            () = stop.cancelled() => return None,
            () = clock.sleep(backoff) => {}
        }
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

#[cfg(test)]
mod tests {
    use rda_base::metrics::{self, Registry};
    use rda_base::time::Wall;
    use rda_base::trace::TraceContext;

    use super::*;

    const GUILD: &str = include_str!("../../../rda-model/tests/fixtures/guild_create.json");

    fn caches() -> Caches {
        Caches {
            cache: Arc::new(Cache::new()),
            projection: None,
            lost: Arc::new(LostGuildCreates::new()),
            metrics: Arc::new(Registry::new()),
        }
    }

    fn stored(caches: &Caches, shard: u32, t: &str, data: &str) {
        let frame = format!(r#"{{"op":0,"s":1,"t":"{t}","d":{data}}}"#);
        let envelope = EventEnvelope::new(
            shard,
            "session",
            0,
            1,
            0,
            t,
            bytes::Bytes::from(frame),
            Wall::from_unix_millis(0),
        );
        let _ = apply_to(caches, &envelope, EntryId::new(1, 0));
    }

    #[tokio::test]
    async fn every_envelope_starts_a_trace() {
        use rda_gateway::source::log::{LogBroker, MemoryLog};
        use rda_rt::test::TestClock;
        use rda_store::Memory;

        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let store = Arc::new(Memory::new(Arc::new(clock.clone())));
        let bus = Bus::Log(LogBroker::new(
            Arc::new(MemoryLog::new()),
            store.clone(),
            store,
        ));
        let frame = bytes::Bytes::from_static(br#"{"op":0,"s":5,"t":"TYPING_START","d":{}}"#);
        let make = || {
            envelope(0, &bus, &frame, None, &mut None, &Routes::default(), &clock)
                .unwrap()
                .traceparent
                .and_then(|value| TraceContext::from_traceparent(&value))
                .unwrap()
        };
        let (first, second) = (make(), make());
        assert!(first.is_sampled());
        assert_ne!(first.trace_id(), second.trace_id());
    }

    #[cfg(feature = "otel-033")]
    #[tokio::test]
    async fn the_receive_span_is_exported_with_the_ids_workers_continue() {
        use std::time::Duration;

        use rda_gateway::source::log::{LogBroker, MemoryLog};
        use rda_http::otlp::{OtlpConfig, OtlpPipeline};
        use rda_rt::test::TestClock;
        use rda_store::Memory;

        use crate::telemetry::tests::{collector, contains, subscriber, wait_for};

        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let store = Arc::new(Memory::new(Arc::new(clock.clone())));
        let bus = Bus::Log(LogBroker::new(
            Arc::new(MemoryLog::new()),
            store.clone(),
            store,
        ));
        let frame = bytes::Bytes::from_static(br#"{"op":0,"s":5,"t":"TYPING_START","d":{}}"#);
        let (endpoint, received) = collector();
        let pipeline = OtlpPipeline::start(
            &OtlpConfig::new(endpoint)
                .service_name("rda-proxy-gateway")
                .without_metrics(),
        )
        .unwrap();
        let trace = tracing::subscriber::with_default(subscriber(&pipeline), || {
            envelope(0, &bus, &frame, None, &mut None, &Routes::default(), &clock)
                .unwrap()
                .traceparent
                .and_then(|value| TraceContext::from_traceparent(&value))
                .unwrap()
        });
        pipeline.flush();
        let (line, body) = tokio::task::spawn_blocking(move || {
            wait_for(&received, "POST /v1/traces ", Duration::from_secs(60))
        })
        .await
        .unwrap();
        assert_eq!(line, "POST /v1/traces HTTP/1.1");
        assert!(contains(&body, b"gateway.receive"));
        assert!(contains(&body, b"rda-proxy-gateway"));
        // The exported span is the parent the worker's spans name: its
        // trace ID and span ID are the envelope's, as raw protobuf bytes.
        assert!(contains(&body, &trace.trace_id().to_be_bytes()));
        assert!(contains(&body, &trace.span_id().to_be_bytes()));
        assert!(trace.is_sampled());
        pipeline.shutdown();
    }

    #[tokio::test]
    async fn an_event_the_broker_never_takes_does_not_stop_the_others() {
        let clock = rda_rt::test::TestClock::new(Wall::from_unix_millis(0));
        let envelopes: Vec<_> = (1..=3)
            .map(|seq| {
                let raw = if seq == 2 {
                    vec![b'x'; 100]
                } else {
                    vec![b'x']
                };
                EventEnvelope::new(0, "s", 1, seq, 0, "TEST", raw.into(), clock.wall())
            })
            .collect();
        let stats = GatewayStats::default();
        // A broker that takes at most 10 bytes per event.
        let publish = |envelopes: &[EventEnvelope]| {
            let answer = if envelopes.iter().any(|envelope| envelope.raw.len() > 10) {
                Err(StoreError::new(StoreErrorKind::TooLarge, "too large"))
            } else {
                Ok(envelopes.iter().map(|e| EntryId::new(e.seq, 0)).collect())
            };
            std::future::ready(answer)
        };
        let ids = publish_with(publish, &envelopes, &clock, &stats, &Cancellation::new())
            .await
            .unwrap();
        assert_eq!(
            ids,
            [Some(EntryId::new(1, 0)), None, Some(EntryId::new(3, 0))]
        );
    }

    #[test]
    fn unparsed_guild_creates_count_across_shards_until_one_parses() {
        let caches = caches();
        let broken = r#"{"id":"197038439483310086","roles":1}"#;
        let counted = |shard: &str| {
            caches
                .metrics
                .value(metrics::GATEWAY_GUILD_OVERSIZED_REPEATED_TOTAL, &[shard])
        };
        stored(&caches, 0, "GUILD_CREATE", broken);
        stored(&caches, 0, "GUILD_CREATE", broken);
        assert_eq!(caches.lost.len(), 1);
        assert_eq!(counted("4"), None);
        // The third loss is reported, whichever shard saw it.
        stored(&caches, 4, "GUILD_CREATE", broken);
        assert_eq!(counted("4"), Some(1.0));

        // One that parses starts the count over.
        stored(&caches, 4, "GUILD_CREATE", GUILD);
        assert!(caches.lost.is_empty());

        // An outage keeps the count; the bot leaving the guild drops it.
        stored(&caches, 4, "GUILD_CREATE", broken);
        stored(
            &caches,
            4,
            "GUILD_DELETE",
            r#"{"id":"197038439483310086","unavailable":true}"#,
        );
        assert_eq!(caches.lost.len(), 1);
        stored(&caches, 4, "GUILD_DELETE", r#"{"id":"197038439483310086"}"#);
        assert!(caches.lost.is_empty());
    }
}
