//! The log broker hands each envelope's trace context to the log, which
//! stores it as a message header where it supports headers.

#![cfg(feature = "unstable-event-source")]

use std::sync::{Arc, Mutex};

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Wall};
use rda_gateway::source::EventEnvelope;
use rda_gateway::source::log::{Append, LogBroker, LogReader, MemoryLog, PartitionLog, Topic};
use rda_rt::tokio::RealClock;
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
