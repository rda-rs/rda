//! The Kafka log against a real Kafka (or Redpanda) cluster, through the
//! shared broker conformance suite. The tests run only when
//! `RDA_TEST_KAFKA_BROKERS` is set (comma-separated `host:port`, for
//! example `127.0.0.1:9092`) and pass trivially otherwise. Every test uses
//! topics of its own and deletes them at the end; coordination uses the
//! in-memory store.

// Unique topic names across runs come from the system time.
#![allow(clippy::disallowed_methods)]

use std::sync::Arc;

use rda_base::rt::BoxFuture;
use rda_base::time::Clock;
use rda_gateway::source::conformance::{
    self, BrokerFactory, LogTestBroker, PARTITIONS, TestBroker,
};
use rda_gateway::source::log::LogBroker;
use rda_kafka::KafkaLog;
use rda_rt::tokio::RealClock;
use rda_store::Memory;

fn brokers() -> Option<Vec<String>> {
    let brokers = std::env::var("RDA_TEST_KAFKA_BROKERS").ok()?;
    Some(
        brokers
            .split(',')
            .map(|broker| broker.trim().to_owned())
            .collect(),
    )
}

fn clock() -> Arc<dyn Clock> {
    Arc::new(RealClock::new())
}

/// `RDA_TEST_KAFKA_TLS_BROKERS` names the TLS listener of the same cluster,
/// whose certificate the authority in the file `RDA_TEST_KAFKA_TLS_CA` issued.
#[cfg(feature = "tls")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn records_travel_over_tls() {
    use rda_gateway::source::log::{Append, PartitionLog, Topic};
    use rda_kafka::TrustRoots;

    let (Ok(brokers), Ok(ca)) = (
        std::env::var("RDA_TEST_KAFKA_TLS_BROKERS"),
        std::env::var("RDA_TEST_KAFKA_TLS_CA"),
    ) else {
        return;
    };
    let ca = TrustRoots::from_pem(&std::fs::read(ca).unwrap()).unwrap();
    let nanos = clock().wall().as_unix_millis();
    let log = KafkaLog::builder([brokers])
        .tls_roots(ca)
        .prefix(&format!("rdatest.tls.{nanos}"))
        .partitions(1)
        .command_partitions(1)
        .connect()
        .await
        .unwrap();
    let record = Append::new(0, None, b"sealed");
    let first = log.append(Topic::Events, &[record]).await.unwrap();
    assert_eq!(first, [0]);
    log.delete_all().await.unwrap();
}

/// A topic that was made again is noticed, and one that is gone is created.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_topic_that_is_gone_is_created_again() {
    use rda_gateway::source::log::{Append, PartitionLog, Topic};

    let Some(brokers) = brokers() else { return };
    let clock = clock();
    let nanos = clock.wall().as_unix_millis();
    let log = KafkaLog::builder(brokers)
        .prefix(&format!("rdatest.gone.{nanos}"))
        .partitions(1)
        .command_partitions(1)
        .connect()
        .await
        .unwrap();
    let record = [Append::new(0, None, b"one")];
    log.append(Topic::Events, &record).await.unwrap();
    log.append(Topic::Events, &record).await.unwrap();
    assert_eq!(log.next_offset(Topic::Events, 0).await.unwrap(), Some(2));

    log.delete_all().await.unwrap();
    // The first try finds out that the topic is gone.
    let deadline = clock.mono() + std::time::Duration::from_secs(120);
    let offsets = loop {
        match log.append(Topic::Events, &record).await {
            Ok(offsets) => break offsets,
            Err(error) => assert!(clock.mono() < deadline, "{error}"),
        }
    };
    assert_eq!(offsets, [0]);
    assert_eq!(log.next_offset(Topic::Events, 0).await.unwrap(), Some(1));
    log.append(Topic::Commands, &record).await.ok();
    log.append(Topic::Quarantine, &record).await.ok();
    log.delete_all().await.unwrap();
}

struct Kafka {
    brokers: Vec<String>,
}

impl BrokerFactory for Kafka {
    fn broker(&self, test: &'static str) -> BoxFuture<'_, Box<dyn TestBroker>> {
        Box::pin(async move {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            // Fewer Kafka partitions than broker partitions for commands,
            // so readers also skip records of other keys.
            let log = KafkaLog::builder(self.brokers.clone())
                .prefix(&format!("rdatest.{test}.{nanos}"))
                .partitions(PARTITIONS)
                .command_partitions(1)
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

macro_rules! suite {
    ($($name:ident),* $(,)?) => {$(
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn $name() {
            let Some(brokers) = brokers() else { return };
            let broker = Kafka { brokers }.broker(stringify!($name)).await;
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
