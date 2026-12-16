//! The broker against a real Redis server, through the shared broker
//! conformance suite. The tests run only when `RDA_TEST_REDIS_URL` is set
//! (for example `redis://127.0.0.1:6379/15`) and pass trivially otherwise.
//! Every test writes under its own prefix and deletes its keys at the end.

#![cfg(feature = "unstable-broker")]
// Unique key prefixes across runs come from the system time.
#![allow(clippy::disallowed_methods)]

use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::Clock;
use rda_gateway::source::EventEnvelope;
use rda_gateway::source::command::{CommandSink, ShardCommand};
use rda_gateway::source::conformance::{
    self, BrokerFactory, ConsumerProbe, ConsumerSetup, PARTITIONS, TestBroker, TestCommandReader,
    TestConsumer,
};
use rda_redis::RedisStore;
use rda_redis::broker::{CommandReader, ConsumerStats, EnvelopeKeys, RedisBroker};
use rda_rt::tokio::RealClock;

fn url() -> Option<String> {
    std::env::var("RDA_TEST_REDIS_URL").ok()
}

fn prefix(test: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("rda-test:broker-{test}:{nanos}:")
}

struct Redis {
    url: String,
}

impl BrokerFactory for Redis {
    fn broker(&self, test: &'static str) -> BoxFuture<'_, Box<dyn TestBroker>> {
        Box::pin(async move {
            let prefix = prefix(test);
            let store = RedisStore::builder(&self.url)
                .prefix(&prefix)
                .connect()
                .await
                .unwrap();
            let broker = RedisBroker::new(store).partitions(PARTITIONS);
            Box::new(Harness {
                url: self.url.clone(),
                prefix,
                broker,
            }) as Box<dyn TestBroker>
        })
    }
}

struct Harness {
    url: String,
    prefix: String,
    /// Unsigned; signed copies are made per call.
    broker: RedisBroker,
}

impl Harness {
    fn with(&self, keys: Option<&EnvelopeKeys>) -> RedisBroker {
        match keys {
            Some(keys) => self.broker.clone().keys(keys.clone()),
            None => self.broker.clone(),
        }
    }
}

struct Stats(Arc<ConsumerStats>);

impl ConsumerProbe for Stats {
    fn partitions(&self) -> usize {
        self.0.partitions()
    }
    fn acknowledged(&self) -> u64 {
        self.0.acknowledged()
    }
    fn rejected(&self) -> u64 {
        self.0.rejected()
    }
    fn quarantined(&self) -> u64 {
        self.0.quarantined()
    }
}

struct Reader(CommandReader);

impl TestCommandReader for Reader {
    fn read(&mut self) -> BoxFuture<'_, Vec<ShardCommand>> {
        Box::pin(async move { self.0.read().await.unwrap() })
    }
    fn rejected(&self) -> u64 {
        self.0.rejected()
    }
}

impl TestBroker for Harness {
    fn publish<'a>(
        &'a self,
        envelopes: &'a [EventEnvelope],
        keys: Option<&'a EnvelopeKeys>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.with(keys).publish(envelopes).await.unwrap();
        })
    }

    fn consumer(&self, setup: ConsumerSetup) -> TestConsumer {
        let mut consumer = self
            .with(setup.keys.as_ref())
            .consumer("bot")
            .name(&setup.name)
            .max_attempts(setup.max_attempts)
            .lease_ttl(Duration::from_secs(1))
            .poll(Duration::from_millis(50));
        if let Some(hooks) = setup.hooks {
            consumer = consumer.hooks(hooks);
        }
        let probe = Arc::new(Stats(consumer.stats()));
        let commands = Arc::new(consumer.commands()) as Arc<dyn CommandSink>;
        TestConsumer::new(Box::new(consumer), probe, commands)
    }

    fn announce_shards(&self, total: u32) -> BoxFuture<'_, ()> {
        Box::pin(async move { self.broker.announce_shards(total).await.unwrap() })
    }

    fn send_unsigned<'a>(&'a self, command: &'a ShardCommand) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.broker.send_command(command).await.unwrap() })
    }

    fn last_presence<'a>(
        &'a self,
        shard: u32,
        keys: Option<&'a EnvelopeKeys>,
    ) -> BoxFuture<'a, Option<ShardCommand>> {
        Box::pin(async move { self.with(keys).last_presence(shard).await.unwrap() })
    }

    fn command_reader<'a>(
        &'a self,
        shards: Range<u32>,
        keys: Option<&'a EnvelopeKeys>,
    ) -> BoxFuture<'a, Box<dyn TestCommandReader>> {
        Box::pin(async move {
            let reader = self.with(keys).command_reader(shards).await.unwrap();
            Box::new(Reader(reader)) as Box<dyn TestCommandReader>
        })
    }

    fn cleanup(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let client = redis::Client::open(self.url.as_str()).unwrap();
            let mut connection = client.get_multiplexed_async_connection().await.unwrap();
            let keys: Vec<String> = redis::cmd("KEYS")
                .arg(format!("{}*", self.prefix))
                .query_async(&mut connection)
                .await
                .unwrap();
            if !keys.is_empty() {
                let _: () = redis::cmd("DEL")
                    .arg(keys)
                    .query_async(&mut connection)
                    .await
                    .unwrap();
            }
        })
    }
}

fn clock() -> Arc<dyn Clock> {
    Arc::new(RealClock::new())
}

/// Runs one suite function on a fresh broker, when Redis is configured.
macro_rules! suite {
    ($($name:ident),* $(,)?) => {$(
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn $name() {
            let Some(url) = url() else { return };
            let factory = Redis { url };
            let broker = factory.broker(stringify!($name)).await;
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
