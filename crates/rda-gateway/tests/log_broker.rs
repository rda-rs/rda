//! The log broker on the in-process `MemoryLog` and `Memory` store,
//! through the shared broker conformance suite.

#![cfg(feature = "unstable-conformance")]

use std::sync::Arc;

use rda_base::rt::BoxFuture;
use rda_base::time::Clock;
use rda_gateway::source::conformance::{
    self, BrokerFactory, LogTestBroker, PARTITIONS, TestBroker,
};
use rda_gateway::source::log::{LogBroker, MemoryLog, Topic};
use rda_rt::tokio::RealClock;
use rda_store::Memory;

fn clock() -> Arc<dyn Clock> {
    Arc::new(RealClock::new())
}

/// A broker on `log` and a fresh in-memory store.
fn broker(log: &MemoryLog) -> LogBroker {
    let store = Memory::new(clock());
    LogBroker::new(
        Arc::new(log.clone()),
        Arc::new(store.clone()),
        Arc::new(store),
    )
    .partitions(PARTITIONS)
    .clock(clock())
}

/// A JetStream-like log (deduplicating by message ID) or a Kafka-like one.
struct Factory {
    dedup: bool,
}

impl BrokerFactory for Factory {
    fn broker(&self, _test: &'static str) -> BoxFuture<'_, Box<dyn TestBroker>> {
        let log = if self.dedup {
            MemoryLog::new().dedup(1024)
        } else {
            MemoryLog::new()
        };
        let broker = LogTestBroker::new(broker(&log));
        Box::pin(std::future::ready(Box::new(broker) as Box<dyn TestBroker>))
    }
}

macro_rules! suite {
    ($($name:ident),* $(,)?) => {$(
        mod $name {
            use super::*;

            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn with_message_id_dedup() {
                let broker = Factory { dedup: true }.broker(stringify!($name)).await;
                conformance::$name(&*broker, &clock()).await;
            }

            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn without_dedup() {
                let broker = Factory { dedup: false }.broker(stringify!($name)).await;
                conformance::$name(&*broker, &clock()).await;
            }
        }
    )*};
}

suite!(
    sharing,
    crash_redelivery,
    quarantine,
    signing,
    commands,
    reply_partition,
    hooks,
);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_quarantined_event_lands_in_the_quarantine_log() {
    let log = MemoryLog::new().dedup(64);
    conformance::quarantine(&LogTestBroker::new(broker(&log)), &clock()).await;
    let partition = conformance::envelope(1, 5).partition;
    assert_eq!(log.len(Topic::Quarantine, partition), 1);
}
