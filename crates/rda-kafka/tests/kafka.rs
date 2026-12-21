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
                .clock(clock())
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
                Box::pin(async move { log.delete_topics().await.unwrap() })
                    as BoxFuture<'static, ()>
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
    handover,
);
