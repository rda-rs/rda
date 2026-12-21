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
            let stream = format!("RDATEST_{}_{nanos}", test.to_uppercase());
            let log = NatsLog::builder(&self.url)
                .stream(&stream)
                .subject(&format!("rdatest.{test}.{nanos}"))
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
                Box::pin(async move { log.delete_streams().await.unwrap() })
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
    handover,
);
