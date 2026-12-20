//! The log broker hands each envelope's trace context to the log, which
//! stores it as a message header where it supports headers, and the
//! consumer prefers a valid header over the envelope's copy.

#![cfg(feature = "unstable-event-source")]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Wall};
use rda_gateway::source::EventEnvelope;
use rda_gateway::source::log::{Append, LogBroker, LogReader, MemoryLog, PartitionLog, Topic};
use rda_gateway::source::{Deliveries, EventSource};
use rda_rt::tokio::{Cancellation, RealClock};
use rda_store::{Memory, StoreError};

/// A [`MemoryLog`] that remembers the trace context of every appended
/// record.
struct Recording {
    log: MemoryLog,
    traces: Arc<Mutex<Vec<Option<String>>>>,
}

impl PartitionLog for Recording {
    fn append<'a>(
        &'a self,
        topic: Topic,
        records: &'a [Append<'a>],
    ) -> BoxFuture<'a, Result<Vec<u64>, StoreError>> {
        self.traces.lock().unwrap().extend(
            records
                .iter()
                .map(|record| record.traceparent.map(str::to_owned)),
        );
        self.log.append(topic, records)
    }

    fn open(
        &self,
        topic: Topic,
        partition: u32,
        from: Option<u64>,
    ) -> BoxFuture<'_, Result<Box<dyn LogReader>, StoreError>> {
        self.log.open(topic, partition, from)
    }
}

#[tokio::test]
async fn published_envelopes_pass_their_trace_context_to_the_log() {
    const TRACE: &str = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let traces = Arc::default();
    let log = Recording {
        log: MemoryLog::new(),
        traces: Arc::clone(&traces),
    };
    let store = Memory::new(Arc::clone(&clock));
    let broker = LogBroker::new(Arc::new(log), Arc::new(store.clone()), Arc::new(store));
    let envelope = |seq: u64, traced: bool| {
        let raw = Bytes::from(format!(
            r#"{{"op":0,"s":{seq},"t":"TYPING_START","d":{{}}}}"#
        ));
        let mut envelope = EventEnvelope::new(
            0,
            "session",
            1,
            seq,
            0,
            "TYPING_START",
            raw,
            Wall::UNIX_EPOCH,
        );
        if traced {
            envelope.traceparent = Some(TRACE.into());
        }
        envelope
    };
    broker
        .publish(&[envelope(1, true), envelope(2, false)])
        .await
        .unwrap();
    assert_eq!(*traces.lock().unwrap(), [Some(TRACE.to_owned()), None]);
}

/// A [`MemoryLog`] that stores the next of `headers` as each appended
/// record's `traceparent` header instead of the broker's value.
struct Rewriting {
    log: MemoryLog,
    headers: Mutex<VecDeque<Option<&'static str>>>,
}

impl PartitionLog for Rewriting {
    fn append<'a>(
        &'a self,
        topic: Topic,
        records: &'a [Append<'a>],
    ) -> BoxFuture<'a, Result<Vec<u64>, StoreError>> {
        let rewritten: Vec<Append<'a>> = {
            let mut headers = self.headers.lock().unwrap();
            records
                .iter()
                .map(|record| {
                    let header = headers.pop_front().flatten();
                    Append::new(record.partition, record.id, record.data).with_traceparent(header)
                })
                .collect()
        };
        Box::pin(async move { self.log.append(topic, &rewritten).await })
    }

    fn open(
        &self,
        topic: Topic,
        partition: u32,
        from: Option<u64>,
    ) -> BoxFuture<'_, Result<Box<dyn LogReader>, StoreError>> {
        self.log.open(topic, partition, from)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_valid_header_wins_over_the_envelopes_trace_context() {
    const INSIDE: &str = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
    const HEADER: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let log = Rewriting {
        log: MemoryLog::new(),
        headers: Mutex::new([Some(HEADER), None, Some("garbage")].into()),
    };
    let store = Memory::new(Arc::clone(&clock));
    let broker = LogBroker::new(Arc::new(log), Arc::new(store.clone()), Arc::new(store));
    let envelopes: Vec<EventEnvelope> = (1..=3)
        .map(|seq| {
            let raw = Bytes::from(format!(
                r#"{{"op":0,"s":{seq},"t":"TYPING_START","d":{{}}}}"#
            ));
            let mut envelope = EventEnvelope::new(
                0,
                "session",
                1,
                seq,
                0,
                "TYPING_START",
                raw,
                Wall::UNIX_EPOCH,
            );
            envelope.traceparent = Some(INSIDE.into());
            envelope
        })
        .collect();
    broker.publish(&envelopes).await.unwrap();

    let (sender, mut receiver) = Deliveries::channel(8);
    let cancel = Cancellation::new();
    let consumer = broker.consumer("bot").lease_ttl(Duration::from_secs(1));
    let task = tokio::spawn(Box::new(consumer).run(sender, cancel.clone()));
    let mut seen = Vec::new();
    while seen.len() < 3 {
        let delivery = tokio::select! {
            delivery = receiver.recv() => delivery.expect("the consumer keeps running"),
            () = clock.sleep(Duration::from_secs(30)) => panic!("no delivery arrived in time"),
        };
        seen.push((
            delivery.envelope.seq,
            delivery.envelope.traceparent.clone().map(String::from),
        ));
    }
    // The header where it is valid; the envelope's copy without a header
    // and for a header that does not parse.
    assert_eq!(
        seen,
        [
            (1, Some(HEADER.to_owned())),
            (2, Some(INSIDE.to_owned())),
            (3, Some(INSIDE.to_owned())),
        ]
    );
    drop(receiver);
    cancel.cancel();
    task.await.expect("joins").expect("stops cleanly");
}
