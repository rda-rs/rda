//! The interaction channel: `INTERACTION_CREATE` frames, routed apart from
//! all other events.
//!
//! An interaction must be answered within three seconds, so it must never
//! queue behind other events or be held back by the byte budget. The shard
//! task recognizes `INTERACTION_CREATE` from the envelope alone (before any
//! parsing) and sends the raw frame to this channel, which is bounded by a
//! count of frames instead of bytes. The interaction worker on the other end
//! parses it and runs it in its own pool.
//!
//! Interactions therefore have no order relative to other events: one may
//! overtake an event Discord sent before it.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bytes::Bytes;
use rda_base::time::Mono;
use rda_base::trace::TraceContext;
use tokio::sync::mpsc;

use crate::pipeline::watermark::SeqToken;

/// The default capacity of the interaction channel, in frames.
pub const DEFAULT_INTERACTION_SLOTS: usize = 2048;

/// One received `INTERACTION_CREATE` frame.
#[derive(Debug)]
#[non_exhaustive]
pub struct InteractionFrame {
    /// The shard that received it.
    pub shard: u32,
    /// The whole frame.
    pub frame: Bytes,
    /// When the shard task received it; the three-second deadline counts
    /// from here.
    pub received_at: Mono,
    /// Completes the frame's sequence number when dropped: drop it once the
    /// interaction has been parsed (its handling does not hold the
    /// watermark back).
    pub seq: Option<SeqToken>,
    /// The trace the interaction belongs to, when its source carried one
    /// (an interaction from a broker); `None` for a shard's own frames.
    pub trace: Option<TraceContext>,
}

impl InteractionFrame {
    /// A frame received by `shard` at `received_at`, with its sequence
    /// token and no trace context. The shard task builds these; other
    /// sources (and tests) can too.
    pub fn new(shard: u32, frame: Bytes, received_at: Mono, seq: Option<SeqToken>) -> Self {
        Self {
            shard,
            frame,
            received_at,
            seq,
            trace: None,
        }
    }

    /// The frame, as part of the trace `trace` (`None` for none).
    #[must_use]
    pub fn with_trace(mut self, trace: Option<TraceContext>) -> Self {
        self.trace = trace;
        self
    }
}

/// The sending side of the interaction channel, shared by the shards of a
/// client.
#[derive(Clone, Debug)]
pub struct InteractionSender {
    sender: mpsc::Sender<InteractionFrame>,
    shed: Arc<AtomicU64>,
}

impl InteractionSender {
    /// How many interactions were dropped because the channel was full.
    /// Anything above zero means the interaction worker is stuck: alert on
    /// it.
    pub fn shed(&self) -> u64 {
        self.shed.load(Ordering::Relaxed)
    }

    pub(crate) fn sender(&self) -> &mpsc::Sender<InteractionFrame> {
        &self.sender
    }

    pub(crate) fn count_shed(&self) {
        self.shed.fetch_add(1, Ordering::Relaxed);
    }
}

/// Creates an interaction channel with room for `slots` frames (at least 1).
pub fn channel(slots: usize) -> (InteractionSender, mpsc::Receiver<InteractionFrame>) {
    let (sender, receiver) = mpsc::channel(slots.max(1));
    (
        InteractionSender {
            sender,
            shed: Arc::default(),
        },
        receiver,
    )
}
