//! The NATS log against a real NATS server with JetStream, through the
//! shared broker conformance suite. The tests run only when
//! `RDA_TEST_NATS_URL` is set (for example `nats://127.0.0.1:4222`) and
//! pass trivially otherwise. Every test uses streams of its own and
//! deletes them at the end; coordination uses the in-memory store.

// Unique stream names across runs come from the system time.
#![allow(clippy::disallowed_methods)]

use std::sync::Arc;

use rda_base::rt::BoxFuture;
use rda_base::time::Clock;
use rda_gateway::source::conformance::{
    self, BrokerFactory, LogTestBroker, PARTITIONS, TestBroker,
};
use rda_gateway::source::log::LogBroker;
use rda_nats::NatsLog;
use rda_rt::tokio::RealClock;
use rda_store::Memory;

fn url() -> Option<String> {
    std::env::var("RDA_TEST_NATS_URL").ok()
}

fn clock() -> Arc<dyn Clock> {
    Arc::new(RealClock::new())
}

struct Nats {
    url: String,
}

impl BrokerFactory for Nats {
    fn broker(&self, test: &'static str) -> BoxFuture<'_, Box<dyn TestBroker>> {
        Box::pin(async move {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let log = NatsLog::builder(&self.url)
                .prefix(&format!("rdatest.{test}.{nanos}"))
                .connect()
                .await
                .unwrap();
            let store = Memory::new(clock());
            let broker = LogBroker::new(
                Arc::new(log.clone()),
                Arc::new(store.clone()),
                Arc::new(store),
            )
            .partitions(PARTITIONS)
            .clock(clock());
            let cleanup = move || {
                let log = log.clone();
                Box::pin(async move { log.delete_all().await.unwrap() }) as BoxFuture<'static, ()>
            };
            Box::new(LogTestBroker::new(broker).cleanup(cleanup)) as Box<dyn TestBroker>
        })
    }
}

/// Deleting a log again finds nothing to delete, and one stream that is gone
/// does not keep the others.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_log_can_be_deleted_twice() {
    use rda_gateway::source::log::{Append, PartitionLog, Topic};

    let Some(url) = url() else { return };
    let nanos = clock().wall().as_unix_millis();
    let prefix = format!("rdatest.twice.{nanos}");
    let log = NatsLog::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    log.delete_all().await.unwrap();
    log.delete_all().await.unwrap();

    // Appending makes the events stream again, but no other.
    let record = [Append::new(0, None, b"one")];
    assert_eq!(log.append(Topic::Events, &record).await.unwrap(), [1]);
    log.delete_all().await.unwrap();
    assert_eq!(log.append(Topic::Events, &record).await.unwrap(), [1]);
    log.delete_all().await.unwrap();
}

/// Streams that vanish while the processes run are created again by
/// whichever process misses them first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_that_is_gone_is_created_again() {
    use rda_gateway::source::log::{Append, PartitionLog, Topic};

    let Some(url) = url() else { return };
    let nanos = clock().wall().as_unix_millis();
    let log = NatsLog::builder(&url)
        .prefix(&format!("rdatest.gone.{nanos}"))
        .connect()
        .await
        .unwrap();
    let record = [Append::new(0, None, b"one")];
    log.append(Topic::Events, &record).await.unwrap();
    log.append(Topic::Events, &record).await.unwrap();

    log.delete_all().await.unwrap();
    assert_eq!(log.append(Topic::Events, &record).await.unwrap(), [1]);

    log.delete_all().await.unwrap();
    assert_eq!(log.next_offset(Topic::Events, 0).await.unwrap(), Some(1));

    log.delete_all().await.unwrap();
    let mut reader = log.open(Topic::Commands, 0, Some(0)).await.unwrap();
    log.append(Topic::Commands, &record).await.unwrap();
    assert_eq!(reader.next(8).await.unwrap().len(), 1);
    log.delete_all().await.unwrap();
}

macro_rules! suite {
    ($($name:ident),* $(,)?) => {$(
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn $name() {
            let Some(url) = url() else { return };
            let broker = Nats { url }.broker(stringify!($name)).await;
            conformance::$name(&*broker, &clock()).await;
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
    slow_hook,
    handover,
);
