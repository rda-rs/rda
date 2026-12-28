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
use rda_gateway::source::command::{CommandSink, ShardCommand};
use rda_gateway::source::conformance::{
    self, BrokerFactory, ConsumerProbe, ConsumerSetup, PARTITIONS, TestBroker, TestCommandReader,
    TestConsumer,
};
use rda_gateway::source::{EventEnvelope, QuarantinedEvent};
use rda_redis::RedisStore;
use rda_redis::broker::{CommandReader, ConsumerStats, EnvelopeKeys, RedisBroker};
use rda_rt::tokio::RealClock;
use rda_store::StoreError;

mod common;

use common::{raw, url};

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

    fn announce_partitions(&self, partitions: u32) -> BoxFuture<'_, Result<(), StoreError>> {
        let broker = self.broker.clone().partitions(partitions);
        Box::pin(async move { broker.announce_partitions().await })
    }

    fn announce_shards(&self, total: u32) -> BoxFuture<'_, ()> {
        Box::pin(async move { self.broker.announce_shards(total).await.unwrap() })
    }

    fn send_unsigned<'a>(&'a self, command: &'a ShardCommand) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.broker.send_command(command).await.unwrap() })
    }

    fn list_quarantined(&self, limit: usize) -> BoxFuture<'_, Vec<QuarantinedEvent>> {
        Box::pin(async move { self.broker.quarantined(limit).await.unwrap() })
    }

    fn replay<'a>(&'a self, partition: u32, id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move { self.broker.replay(partition, id).await.unwrap() })
    }

    fn discard<'a>(&'a self, partition: u32, id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move { self.broker.discard(partition, id).await.unwrap() })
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
        Box::pin(common::delete_prefix(&self.url, &self.prefix))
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

/// Two admins who replay the same event at once publish it once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_event_is_replayed_once() {
    let Some(url) = url() else { return };
    let prefix = prefix("replay-once");
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    let broker = RedisBroker::new(store).partitions(1);
    let mut connection = raw(&url).await;
    broker
        .publish(&[conformance::envelope(1, 5)])
        .await
        .unwrap();
    // Sets the event aside, as a consumer does.
    let events = format!("{prefix}{{broker:0}}:events");
    let set_aside = "local entry = redis.call('XRANGE', KEYS[1], '-', '+')[1] \
                     redis.call('XADD', KEYS[2], '*', unpack(entry[2])) \
                     redis.call('XDEL', KEYS[1], entry[1])";
    redis::cmd("EVAL")
        .arg(set_aside)
        .arg(2)
        .arg(&events)
        .arg(format!("{prefix}{{broker:0}}:quarantine"))
        .query_async::<()>(&mut connection)
        .await
        .unwrap();

    let listed = broker.quarantined(usize::MAX).await.unwrap();
    assert_eq!(listed.len(), 1);
    let id = &listed[0].id;
    let replays = tokio::join!(
        broker.replay(0, id),
        broker.replay(0, id),
        broker.replay(0, id),
        broker.replay(0, id),
    );
    let replays = [replays.0, replays.1, replays.2, replays.3];
    let done = replays
        .into_iter()
        .filter(|replay| *replay.as_ref().unwrap());
    assert_eq!(done.count(), 1);
    let published: u64 = redis::cmd("XLEN")
        .arg(&events)
        .query_async(&mut connection)
        .await
        .unwrap();
    assert_eq!(published, 1);
    assert!(broker.quarantined(10).await.unwrap().is_empty());
    common::delete_prefix(&url, &prefix).await;
}

/// An event that cannot be set aside now is not lost: it stays pending.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_event_leaves_its_stream_only_once_it_is_in_quarantine() {
    let Some(url) = url() else { return };
    let prefix = prefix("quarantine-fails");
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    let broker = RedisBroker::new(store).partitions(1);
    let mut connection = raw(&url).await;
    let events = format!("{prefix}{{broker:0}}:events");
    let quarantine = format!("{prefix}{{broker:0}}:quarantine");
    broker
        .publish(&[conformance::envelope(1, 5)])
        .await
        .unwrap();
    // Another consumer took it too often, and Redis refuses the quarantine.
    let taken_often = "redis.call('XGROUP', 'CREATE', KEYS[1], 'bot', '0') \
                       local id = redis.call('XREADGROUP', 'GROUP', 'bot', 'gone', \
                         'STREAMS', KEYS[1], '>')[1][2][1][1] \
                       redis.call('XCLAIM', KEYS[1], 'bot', 'gone', 0, id, \
                         'IDLE', 60000, 'RETRYCOUNT', 9) \
                       redis.call('SET', KEYS[2], 'no stream')";
    redis::cmd("EVAL")
        .arg(taken_often)
        .arg(2)
        .arg(&events)
        .arg(&quarantine)
        .query_async::<()>(&mut connection)
        .await
        .unwrap();
    let consumer = broker
        .consumer("bot")
        .lease_ttl(Duration::from_secs(1))
        .poll(Duration::from_millis(50));
    let stats = consumer.stats();
    let (sender, _deliveries) = rda_gateway::source::Deliveries::channel(8);
    let cancel = rda_rt::tokio::Cancellation::new();
    let run = tokio::spawn({
        let cancel = cancel.clone();
        async move { rda_gateway::source::EventSource::run(Box::new(consumer), sender, cancel).await }
    });
    let clock = clock();
    // Long enough for a few attempts.
    clock.sleep(Duration::from_secs(3)).await;
    assert_eq!(stats.quarantined(), 0);
    let pending: (u64, redis::Value, redis::Value, redis::Value) = redis::cmd("XPENDING")
        .arg(&events)
        .arg("bot")
        .query_async(&mut connection)
        .await
        .unwrap();
    assert_eq!(pending.0, 1, "still pending");

    redis::cmd("DEL")
        .arg(&quarantine)
        .query_async::<()>(&mut connection)
        .await
        .unwrap();
    let deadline = clock.mono() + Duration::from_secs(30);
    while stats.quarantined() == 0 {
        assert!(clock.mono() < deadline, "the event is not set aside");
        clock.sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(broker.quarantined(10).await.unwrap().len(), 1);
    cancel.cancel();
    run.await.unwrap().unwrap();
    common::delete_prefix(&url, &prefix).await;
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
    partition_count,
    racing_counts,
);
