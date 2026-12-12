//! The processing task of one shard: parses the frames the shard task
//! received and hands them to the [`Dispatch`] implementation, in order.
//!
//! The task never waits on the dispatcher. When it overflows, the task first
//! asks it to abandon its most backed-up key; if there is still no room it
//! keeps the event and retries shortly, without taking more frames from the
//! shard. The frames then pile up against the byte budget, and the shard
//! task applies backpressure (closing its connection with a resume) until
//! the dispatcher catches up.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use rda_base::time::Clock;
use rda_model::gateway::{DispatchEvent, EventKind};
use rda_rt::tokio::Cancellation;
use tokio::sync::mpsc;

use crate::dispatch::{
    Dispatch, Envelope, EventParseError, Lifecycle, Overflow, Payload, RawDispatch,
};
use crate::shard::peek::peek;
use crate::shard::task::ShardEvent;

/// How long to wait before offering an overflowed event again.
const RETRY_AFTER_OVERFLOW: Duration = Duration::from_millis(10);

/// Runs the processing task of shard `shard` until `events` closes or
/// `cancel` fires.
pub async fn run(
    shard: u32,
    mut events: mpsc::Receiver<ShardEvent>,
    dispatch: Arc<dyn Dispatch>,
    clock: Arc<dyn Clock>,
    cancel: Cancellation,
) {
    let mut pending: Option<Envelope> = None;
    loop {
        if let Some(envelope) = pending.take() {
            if let Err(Overflow(envelope)) = offer(&*dispatch, envelope) {
                pending = Some(envelope);
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return,
                    () = clock.sleep(RETRY_AFTER_OVERFLOW) => {}
                }
            }
            continue;
        }
        let event = tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            event = events.recv() => event,
        };
        let Some(event) = event else {
            return;
        };
        pending = Some(envelope(shard, &*clock, event));
    }
}

/// Offers `envelope`, abandoning the heaviest key once on overflow.
fn offer(dispatch: &dyn Dispatch, envelope: Envelope) -> Result<(), Overflow> {
    match dispatch.try_dispatch(envelope) {
        Err(Overflow(envelope)) if dispatch.abandon_heaviest_key() > 0 => {
            dispatch.try_dispatch(envelope)
        }
        result => result,
    }
}

/// Turns a shard event into an envelope, parsing dispatches.
fn envelope(shard: u32, clock: &dyn Clock, event: ShardEvent) -> Envelope {
    match event {
        ShardEvent::Dispatch {
            frame,
            charge,
            seq,
            received_at,
        } => Envelope {
            shard,
            seq: seq.as_ref().map(|token| token.seq()),
            received_at,
            payload: parse(frame),
            seq_token: seq,
            charge: Some(charge),
        },
        ShardEvent::Disconnected {
            code,
            will_reconnect,
        } => Envelope {
            shard,
            seq: None,
            received_at: clock.mono(),
            payload: Payload::Lifecycle(Lifecycle::Disconnected {
                code,
                will_reconnect,
            }),
            seq_token: None,
            charge: None,
        },
    }
}

/// Parses a dispatch frame: a known event into its type, an unknown one
/// raw, and a known one that does not parse as a parse error.
pub fn parse(frame: Bytes) -> Payload {
    let envelope = match peek(&frame) {
        Ok(envelope) => envelope,
        // The shard task peeked this frame already; this cannot fail.
        Err(_) => {
            return Payload::Unknown(Box::new(RawDispatch {
                t: String::new(),
                d: frame,
            }));
        }
    };
    let name = envelope
        .event_name(&frame)
        .and_then(|name| std::str::from_utf8(name).ok())
        .unwrap_or_default();
    let data = envelope
        .data
        .clone()
        .map_or_else(Bytes::new, |range| frame.slice(range));
    let Some(kind) = EventKind::from_name(name) else {
        return Payload::Unknown(Box::new(RawDispatch {
            t: name.to_owned(),
            d: data,
        }));
    };
    // The JSON backend may parse in place, so it gets its own copy.
    let mut buffer = data.to_vec();
    match DispatchEvent::from_json(kind, &mut buffer) {
        Ok(event) => Payload::Event(event),
        Err(error) => Payload::ParseError(Box::new(EventParseError {
            kind,
            raw: frame,
            error,
        })),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rda_base::time::Mono;
    use rda_rt::tokio::RealClock;

    use super::*;
    use crate::pipeline::budget::ByteBudget;
    use crate::pipeline::watermark::Watermark;

    #[test]
    fn frames_parse_into_events_raw_dispatches_or_parse_errors() {
        let known = parse(Bytes::from_static(
            br#"{"op":0,"s":3,"t":"GUILD_DELETE","d":{"id":"81384788765712384"}}"#,
        ));
        assert!(
            matches!(known, Payload::Event(DispatchEvent::GuildDelete(_))),
            "{known:?}"
        );
        let unknown = parse(Bytes::from_static(
            br#"{"op":0,"s":4,"t":"BRAND_NEW","d":{"x":1}}"#,
        ));
        assert!(
            matches!(&unknown, Payload::Unknown(raw) if raw.t == "BRAND_NEW" && raw.d == br#"{"x":1}"#.as_slice())
        );
        let broken = parse(Bytes::from_static(
            br#"{"op":0,"s":5,"t":"GUILD_DELETE","d":{"id":true}}"#,
        ));
        assert!(matches!(
            broken,
            Payload::ParseError(error) if error.kind == EventKind::GuildDelete
        ));
    }

    /// Takes at most `room` events at a time, recording sequence numbers.
    struct Limited {
        room: AtomicUsize,
        taken: Mutex<Vec<Option<u64>>>,
        abandon_calls: AtomicUsize,
    }

    impl Dispatch for Limited {
        fn try_dispatch(&self, envelope: Envelope) -> Result<(), Overflow> {
            if self.room.load(Ordering::SeqCst) == 0 {
                return Err(Overflow(envelope));
            }
            self.room.fetch_sub(1, Ordering::SeqCst);
            self.taken.lock().unwrap().push(envelope.seq);
            Ok(())
        }

        fn abandon_heaviest_key(&self) -> usize {
            self.abandon_calls.fetch_add(1, Ordering::SeqCst);
            0
        }
    }

    #[tokio::test]
    async fn events_are_dispatched_in_order_and_retried_after_an_overflow() {
        let budget = ByteBudget::new(1024 * 1024)
            .unwrap()
            .shard(1024 * 1024, 0)
            .unwrap();
        let mut watermark = Watermark::new(64);
        let (sender, receiver) = mpsc::channel(8);
        for seq in 1..=3 {
            let frame = format!(r#"{{"op":0,"s":{seq},"t":"GUILD_DELETE","d":{{"id":"1"}}}}"#);
            sender
                .send(ShardEvent::Dispatch {
                    charge: budget.try_charge(frame.len()).unwrap(),
                    seq: watermark.issue(seq, Mono::ZERO),
                    frame: Bytes::from(frame),
                    received_at: Mono::ZERO,
                })
                .await
                .unwrap();
        }
        let dispatch = Arc::new(Limited {
            room: AtomicUsize::new(2),
            taken: Mutex::default(),
            abandon_calls: AtomicUsize::new(0),
        });
        let cancel = Cancellation::new();
        let task = tokio::spawn(run(
            0,
            receiver,
            dispatch.clone(),
            Arc::new(RealClock::new()),
            cancel.clone(),
        ));
        while dispatch.taken.lock().unwrap().len() < 2
            || dispatch.abandon_calls.load(Ordering::SeqCst) == 0
        {
            tokio::task::yield_now().await;
        }
        assert_eq!(*dispatch.taken.lock().unwrap(), [Some(1), Some(2)]);
        // The dispatcher frees room: the held event goes through.
        dispatch.room.store(1, Ordering::SeqCst);
        while dispatch.taken.lock().unwrap().len() < 3 {
            tokio::task::yield_now().await;
        }
        assert_eq!(*dispatch.taken.lock().unwrap(), [Some(1), Some(2), Some(3)]);
        // Dropped envelopes completed their sequence numbers and charges.
        assert_eq!(watermark.advance(Mono::ZERO), 3);
        assert_eq!(budget.usage_kib().0, 0);
        drop(sender);
        task.await.unwrap();
    }
}
