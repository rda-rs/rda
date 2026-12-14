//! Publishing one shard's dispatches to the broker.
//!
//! The shard task hands every dispatch over with its sequence token. The
//! publisher batches what is waiting, publishes the batch in one round
//! trip, and drops the tokens only once Redis has stored it: the shard's
//! watermark is therefore the highest sequence number up to which every
//! event is in the broker, and a restart resumes from there without losing
//! what was received but not yet published.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rda_base::time::Clock;
use rda_gateway::pipeline::watermark::SeqToken;
use rda_gateway::shard::peek::peek;
use rda_gateway::shard::task::ShardEvent;
use rda_gateway::source::EventEnvelope;
use rda_redis::broker::RedisBroker;
use rda_rt::tokio::Cancellation;
use serde::Deserialize;
use tokio::sync::mpsc;

/// Events published in one round trip at most.
const BATCH: usize = 256;
/// The first wait after a failed publish; it doubles up to [`MAX_BACKOFF`].
const BACKOFF: Duration = Duration::from_millis(200);
const MAX_BACKOFF: Duration = Duration::from_secs(5);

/// Counters of the publishers of a proxy.
#[derive(Debug, Default)]
pub(crate) struct PublishStats {
    pub(crate) published: AtomicU64,
    pub(crate) failures: AtomicU64,
}

/// What READY's payload says about the session.
#[derive(Deserialize)]
struct Ready<'a> {
    #[serde(borrow)]
    session_id: &'a str,
}

/// Publishes the dispatches of shard `shard` from `events` until the shard
/// task ends and everything it sent is published. `session_id` is the
/// session the shard resumes, if any; READY replaces it.
///
/// When `stop` fires, the publisher gives up: what is still unpublished is
/// dropped unfinished, so the watermark stays before it and the next start
/// resumes from there.
pub(crate) async fn run(
    shard: u32,
    mut events: mpsc::Receiver<ShardEvent>,
    broker: RedisBroker,
    mut session_id: Option<String>,
    clock: Arc<dyn Clock>,
    stats: Arc<PublishStats>,
    stop: Cancellation,
) {
    let mut envelopes = Vec::with_capacity(BATCH);
    let mut held = Vec::with_capacity(BATCH);
    loop {
        let first = tokio::select! {
            biased;
            () = stop.cancelled() => None,
            event = events.recv() => event,
        };
        let Some(first) = first else { break };
        let mut next = Some(first);
        while let Some(event) = next.take() {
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
                    &*clock,
                ) {
                    envelopes.push(envelope);
                }
                held.push((seq, charge));
            }
            if envelopes.len() < BATCH {
                next = events.try_recv().ok();
            }
        }
        if !publish(&broker, &envelopes, &*clock, &stats, &stop).await {
            break;
        }
        envelopes.clear();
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
}

/// The envelope of a dispatch frame; `None` for a frame that is not a
/// dispatch (it cannot be, as the shard task peeked it).
fn envelope(
    shard: u32,
    broker: &RedisBroker,
    frame: &bytes::Bytes,
    seq: Option<&SeqToken>,
    session_id: &mut Option<String>,
    clock: &dyn Clock,
) -> Option<EventEnvelope> {
    let peeked = peek(frame).ok()?;
    let name = peeked
        .event_name(frame)
        .and_then(|name| std::str::from_utf8(name).ok())?
        .to_owned();
    // discord: topics/gateway-events.mdx, "Ready": `d.session_id`.
    if name == "READY"
        && let Some(data) = peeked.data(frame)
        && let Ok(ready) = serde_json::from_slice::<Ready<'_>>(data)
    {
        *session_id = Some(ready.session_id.to_owned());
    }
    let (epoch, number) = match seq {
        Some(token) => (token.epoch(), token.seq()),
        None => (0, peeked.seq.unwrap_or(0)),
    };
    Some(EventEnvelope::new(
        shard,
        session_id.as_deref().unwrap_or_default(),
        epoch,
        number,
        broker.partition_of(shard, frame),
        name,
        frame.clone(),
        clock.wall(),
    ))
}

/// Publishes `envelopes`, retrying with backoff until Redis stores them;
/// `false` if `stop` fired first.
async fn publish(
    broker: &RedisBroker,
    envelopes: &[EventEnvelope],
    clock: &dyn Clock,
    stats: &PublishStats,
    stop: &Cancellation,
) -> bool {
    let mut backoff = BACKOFF;
    loop {
        match broker.publish(envelopes).await {
            Ok(()) => {
                let count = u64::try_from(envelopes.len()).unwrap_or(u64::MAX);
                stats.published.fetch_add(count, Ordering::Relaxed);
                return true;
            }
            Err(error) => {
                stats.failures.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(%error, events = envelopes.len(), "publishing to the broker failed; retrying");
            }
        }
        tokio::select! {
            biased;
            () = stop.cancelled() => return false,
            () = clock.sleep(backoff) => {}
        }
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}
