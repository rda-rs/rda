//! Feeds the deliveries of an [`EventSource`] into the processing pipeline.
//!
//! Not part of the public API: the other crates of RDA use it, and it may
//! change in any release.
//!
//! [`run`] reads deliveries and hands each to the processing task of the
//! shard that received the event, as a
//! [`ShardEvent::Dispatch`]
//! carrying the delivery's token, exactly as a shard of this process
//! would. Processing tasks are started on demand, one per shard, through
//! [`Router::new`]'s `start` callback. `INTERACTION_CREATE` goes to the
//! interaction channel instead, if one is given, like a shard's.
//!
//! Each frame is charged to a byte budget while it waits; when the budget
//! is full, the router stops reading until it drains, which makes the
//! source stop reading from the broker in turn.

use std::collections::HashMap;
use std::sync::Arc;

use rda_base::time::Clock;
use rda_base::trace::TraceContext;
use rda_model::gateway::SessionHash;
use rda_rt::tokio::Cancellation;
use tokio::sync::mpsc;

use super::{Deliveries, Delivery, EventEnvelope, EventSource, SourceError};
use crate::pipeline::budget::{self, ShardBudget};
use crate::pipeline::watermark::session_hash;
use crate::shard::interaction::{InteractionFrame, InteractionSender};
use crate::shard::task::{DEFAULT_MAX_MESSAGE, ShardEvent};

/// Deliveries read ahead of the processing tasks.
const DELIVERY_SLOTS: usize = 256;

/// Starts the processing task of a shard and returns its event channel.
pub type StartShard = Box<dyn FnMut(u32) -> mpsc::Sender<ShardEvent> + Send>;

/// Where the router sends deliveries.
pub struct Router {
    start: StartShard,
    shards: HashMap<u32, mpsc::Sender<ShardEvent>>,
    /// The session each shard's last delivery belongs to, with its hash.
    sessions: HashMap<u32, (String, SessionHash)>,
    interactions: Option<InteractionSender>,
    budget: ShardBudget,
}

impl std::fmt::Debug for Router {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Router")
            .field("shards", &self.shards.len())
            .field("interactions", &self.interactions.is_some())
            .finish_non_exhaustive()
    }
}

impl Router {
    /// A router that starts the processing task of a shard with `start`
    /// the first time an event of that shard arrives, and sends the shard's
    /// events to the channel `start` returns. When a task has ended (its
    /// receiver is gone) while the source still runs, the shard's next
    /// event starts another one. Its byte budget is the
    /// default shard cap (64 MiB).
    pub fn new(start: StartShard) -> Self {
        Self {
            start,
            shards: HashMap::new(),
            sessions: HashMap::new(),
            interactions: None,
            budget: budget::standalone(DEFAULT_MAX_MESSAGE),
        }
    }

    /// Sends `INTERACTION_CREATE` to `interactions` instead of a processing
    /// task.
    #[must_use]
    pub fn interactions(mut self, interactions: InteractionSender) -> Self {
        self.interactions = Some(interactions);
        self
    }

    /// Charges waiting frames to `budget` instead of a budget of the
    /// router's own.
    #[must_use]
    pub fn budget(mut self, budget: ShardBudget) -> Self {
        self.budget = budget;
        self
    }

    /// The hash of the session `envelope` belongs to. A shard's session
    /// rarely changes, so the last one of each shard is kept.
    fn session(&mut self, envelope: &EventEnvelope) -> SessionHash {
        match self.sessions.get(&envelope.shard) {
            Some((id, hash)) if **id == *envelope.session_id => *hash,
            _ => {
                let hash = session_hash(&envelope.session_id);
                self.sessions
                    .insert(envelope.shard, (String::from(&*envelope.session_id), hash));
                hash
            }
        }
    }

    /// Routes one delivery, waiting while its destination is full. A
    /// delivery whose destination has stopped is dropped unfinished.
    async fn route(&mut self, delivery: Delivery, clock: &dyn Clock, cancel: &Cancellation) {
        let Delivery { envelope, token } = delivery;
        let token = token.delivered(self.session(&envelope), envelope.attempt > 0);
        let received_at = clock.mono();
        // A malformed context from the publisher starts a new trace later.
        let trace = envelope
            .traceparent
            .as_deref()
            .and_then(TraceContext::from_traceparent);
        if &*envelope.t == "INTERACTION_CREATE"
            && let Some(interactions) = &self.interactions
            && !interactions.sender().is_closed()
        {
            let frame =
                InteractionFrame::new(envelope.shard, envelope.raw, received_at, Some(token))
                    .with_trace(trace);
            if let Err(error) = interactions.sender().send(frame).await
                && let Some(token) = error.0.seq
            {
                token.leave_unfinished();
            }
            return;
        }
        let charge = loop {
            match self.budget.try_charge(envelope.raw.len()) {
                Ok(charge) => break charge,
                // Read no further until the handlers caught up.
                Err(_) => self.budget.drained().await,
            }
        };
        let shard = envelope.shard;
        // Its task ended while the source goes on, so it crashed: without a
        // new one, no event of the shard would be handled any more.
        if !cancel.is_cancelled() && self.shards.get(&shard).is_some_and(mpsc::Sender::is_closed) {
            tracing::error!(
                shard,
                "the processing task of the shard ended unexpectedly; starting it again"
            );
            self.shards.remove(&shard);
        }
        let sender = self
            .shards
            .entry(shard)
            .or_insert_with(|| (self.start)(shard));
        let event = ShardEvent::Dispatch {
            frame: envelope.raw,
            charge,
            seq: Some(token),
            received_at,
            trace,
        };
        if let Err(error) = sender.send(event).await {
            error.0.leave_unfinished();
        }
    }
}

/// Runs `source` and routes its deliveries with `router` until `cancel`
/// fires or the source stops.
///
/// When `cancel` fires, deliveries not yet handed to a processing task are
/// dropped [unfinished](Delivery::leave_unfinished), so the source delivers
/// them again later; the processing tasks do the same with the events they
/// still hold when they are cancelled.
///
/// # Errors
///
/// The source's [`SourceError`] when it failed for good.
pub async fn run(
    source: Box<dyn EventSource>,
    mut router: Router,
    clock: Arc<dyn Clock>,
    cancel: Cancellation,
) -> Result<(), SourceError> {
    let (deliveries, mut received) = Deliveries::channel(DELIVERY_SLOTS);
    let mut running = source.run(deliveries, cancel.clone());
    let mut result = None;
    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => break,
            ended = &mut running, if result.is_none() => result = Some(ended),
            delivery = received.recv() => match delivery {
                // Routing does not race the cancellation: dropping it
                // midway would drop the token, which acknowledges the
                // event. The destinations stop on the same cancellation
                // and refuse the event, which leaves it unfinished.
                Some(delivery) => {
                    if cancel.is_cancelled() {
                        delivery.leave_unfinished();
                        break;
                    }
                    // A destination may keep the event waiting for long;
                    // the source goes on meanwhile, for example to tell its
                    // broker that it is alive.
                    let mut routed = std::pin::pin!(router.route(delivery, &*clock, &cancel));
                    loop {
                        tokio::select! {
                            biased;
                            ended = &mut running, if result.is_none() => result = Some(ended),
                            () = &mut routed => break,
                        }
                    }
                }
                // The source returned and everything it sent was routed.
                None => break,
            },
        }
    }
    received.close();
    while let Ok(delivery) = received.try_recv() {
        delivery.leave_unfinished();
    }
    match result {
        Some(result) => result,
        None => {
            // Cancelled: let the source finish its own shutdown.
            if cancel.is_cancelled() {
                running.await
            } else {
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use bytes::Bytes;
    use rda_base::rt::BoxFuture;
    use rda_base::time::Wall;
    use rda_rt::tokio::RealClock;

    use super::*;
    use crate::pipeline::watermark::SeqToken;
    use crate::shard::interaction;

    /// Delivers `events` (shard, name) and then waits for cancellation.
    /// Event `n` carries a trace context with trace ID `n`, except the
    /// second, whose context is malformed.
    struct Scripted {
        events: Vec<(u32, &'static str)>,
        acked: Arc<AtomicUsize>,
    }

    impl EventSource for Scripted {
        fn run(
            self: Box<Self>,
            deliveries: Deliveries,
            cancel: Cancellation,
        ) -> BoxFuture<'static, Result<(), SourceError>> {
            Box::pin(async move {
                for (seq, (shard, t)) in (1..).zip(self.events) {
                    let raw = Bytes::from(format!(r#"{{"op":0,"s":{seq},"t":"{t}","d":{{}}}}"#));
                    let mut envelope =
                        EventEnvelope::new(shard, "s", 1, seq, 0, t, raw, Wall::UNIX_EPOCH);
                    envelope.traceparent = Some(if seq == 2 {
                        "00-not-a-trace".into()
                    } else {
                        format!("00-{seq:032x}-{seq:016x}-01").into()
                    });
                    let acked = Arc::clone(&self.acked);
                    let token = SeqToken::external(1, seq, move || {
                        acked.fetch_add(1, Ordering::Relaxed);
                    });
                    if let Err(delivery) = deliveries.send(Delivery::new(envelope, token)).await {
                        delivery.leave_unfinished();
                    }
                }
                cancel.cancelled().await;
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn deliveries_reach_their_shards_and_interactions_their_channel() {
        let acked = Arc::new(AtomicUsize::new(0));
        let source = Scripted {
            events: vec![
                (0, "MESSAGE_CREATE"),
                (2, "MESSAGE_CREATE"),
                (0, "INTERACTION_CREATE"),
                (0, "TYPING_START"),
            ],
            acked: Arc::clone(&acked),
        };
        let started = Arc::new(Mutex::new(Vec::new()));
        let (seen, mut events) = mpsc::unbounded_channel();
        let router = Router::new(Box::new({
            let started = Arc::clone(&started);
            move |shard| {
                started.lock().unwrap().push(shard);
                let (sender, mut received) = mpsc::channel::<ShardEvent>(8);
                let seen = seen.clone();
                tokio::spawn(async move {
                    while let Some(event) = received.recv().await {
                        if let ShardEvent::Dispatch {
                            seq: Some(seq),
                            trace,
                            ..
                        } = event
                        {
                            let trace = trace.map(|trace| trace.trace_id());
                            let _ = seen.send((shard, seq.seq(), trace));
                        }
                    }
                });
                sender
            }
        }));
        let (sender, mut interactions) = interaction::channel(4);
        let router = router.interactions(sender);
        let cancel = Cancellation::new();
        let running = tokio::spawn(run(
            Box::new(source),
            router,
            Arc::new(RealClock::new()),
            cancel.clone(),
        ));
        let mut got = Vec::new();
        for _ in 0..3 {
            got.push(events.recv().await.unwrap());
        }
        // Each shard's events in order; shards run side by side. The
        // publisher's trace context comes along; a malformed one is
        // dropped.
        got.sort_unstable();
        assert_eq!(got, [(0, 1, Some(1)), (0, 4, Some(4)), (2, 2, None)]);
        let interaction = interactions.recv().await.unwrap();
        assert_eq!(
            (interaction.shard, interaction.seq.as_ref().unwrap().seq()),
            (0, 3)
        );
        assert_eq!(interaction.trace.map(|trace| trace.trace_id()), Some(3));
        assert_eq!(*started.lock().unwrap(), [0, 2]);
        drop(interaction);
        assert_eq!(acked.load(Ordering::Relaxed), 4, "every token was dropped");
        cancel.cancel();
        running.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_delivery_names_its_session_and_whether_it_came_before() {
        let (sender, mut received) = mpsc::channel::<ShardEvent>(8);
        let mut router = Router::new(Box::new(move |_| sender.clone()));
        let clock = RealClock::new();
        for (session, attempt) in [("s", 0), ("s", 2), ("other", 0)] {
            let raw = Bytes::from_static(br#"{"op":0,"s":7,"t":"X","d":{}}"#);
            let mut envelope = EventEnvelope::new(3, session, 1, 7, 0, "X", raw, Wall::UNIX_EPOCH);
            envelope.attempt = attempt;
            let token = SeqToken::external(1, 7, || {});
            router
                .route(Delivery::new(envelope, token), &clock, &Cancellation::new())
                .await;
        }
        let mut tokens = Vec::new();
        while let Ok(ShardEvent::Dispatch { seq, .. }) = received.try_recv() {
            tokens.push(seq.unwrap());
        }
        let replays: Vec<_> = tokens.iter().map(SeqToken::is_replay).collect();
        assert_eq!(replays, [false, true, false]);
        assert_eq!(tokens[0].session(), Some(session_hash("s")));
        assert_eq!(tokens[1].session(), tokens[0].session());
        assert_eq!(tokens[2].session(), Some(session_hash("other")));
    }

    #[tokio::test]
    async fn a_shard_whose_processing_task_crashed_gets_a_new_one() {
        let (started, mut tasks) = mpsc::unbounded_channel();
        let mut router = Router::new(Box::new(move |_| {
            let (sender, receiver) = mpsc::channel::<ShardEvent>(8);
            started.send(receiver).unwrap();
            sender
        }));
        let clock = RealClock::new();
        let cancel = Cancellation::new();
        let delivery = || {
            let raw = Bytes::from_static(br#"{"op":0,"s":7,"t":"X","d":{}}"#);
            let envelope = EventEnvelope::new(3, "s", 1, 7, 0, "X", raw, Wall::UNIX_EPOCH);
            Delivery::new(envelope, SeqToken::external(1, 7, || {}))
        };
        router.route(delivery(), &clock, &cancel).await;
        let mut first = tasks.try_recv().unwrap();
        assert!(first.try_recv().is_ok());
        drop(first);
        router.route(delivery(), &clock, &cancel).await;
        let mut second = tasks.try_recv().expect("another task was started");
        assert!(second.try_recv().is_ok(), "and got the event");
        // While the process stops, its tasks end on purpose.
        drop(second);
        cancel.cancel();
        router.route(delivery(), &clock, &cancel).await;
        assert!(tasks.try_recv().is_err());
    }

    /// Delivers two events, waits a moment and then says that it runs.
    struct Alive(tokio::sync::oneshot::Sender<()>);

    impl EventSource for Alive {
        fn run(
            self: Box<Self>,
            deliveries: Deliveries,
            cancel: Cancellation,
        ) -> BoxFuture<'static, Result<(), SourceError>> {
            Box::pin(async move {
                for seq in 1..=2 {
                    let raw = Bytes::from(format!(r#"{{"op":0,"s":{seq},"t":"X","d":{{}}}}"#));
                    let envelope =
                        EventEnvelope::new(0, "s", 1, seq, 0, "X", raw, Wall::UNIX_EPOCH);
                    let token = SeqToken::external(1, seq, || {});
                    if let Err(delivery) = deliveries.send(Delivery::new(envelope, token)).await {
                        delivery.leave_unfinished();
                    }
                }
                RealClock::new()
                    .sleep(std::time::Duration::from_millis(50))
                    .await;
                let _ = self.0.send(());
                cancel.cancelled().await;
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn the_source_goes_on_while_an_event_waits_for_its_shard() {
        // The shard takes one event and never reads it, so the second waits.
        let (sender, mut received) = mpsc::channel::<ShardEvent>(1);
        let router = Router::new(Box::new(move |_| sender.clone()));
        let (alive, says) = tokio::sync::oneshot::channel();
        let cancel = Cancellation::new();
        let running = tokio::spawn(run(
            Box::new(Alive(alive)),
            router,
            Arc::new(RealClock::new()),
            cancel.clone(),
        ));
        tokio::time::timeout(std::time::Duration::from_secs(10), says)
            .await
            .expect("the source stood still")
            .unwrap();
        assert!(received.recv().await.is_some());
        assert!(received.recv().await.is_some());
        cancel.cancel();
        running.await.unwrap().unwrap();
    }
}
