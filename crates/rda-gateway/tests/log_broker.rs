//! The log broker on the in-process `MemoryLog` and `Memory` store,
//! through the shared broker conformance suite.

#![cfg(feature = "conformance")]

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
use rda_gateway::source::log::{LogBroker, LogCommandReader, LogConsumerStats, MemoryLog, Topic};
use rda_gateway::source::{EnvelopeKeys, EventEnvelope};
use rda_rt::tokio::RealClock;
use rda_store::Memory;

/// A JetStream-like log (deduplicating by message ID) or a Kafka-like one.
struct Factory {
    dedup: bool,
}

impl BrokerFactory for Factory {
    fn broker(&self, _test: &'static str) -> BoxFuture<'_, Box<dyn TestBroker>> {
        let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
        let store = Memory::new(Arc::clone(&clock));
        let log = if self.dedup {
            MemoryLog::new().dedup(1024)
        } else {
            MemoryLog::new()
        };
        let broker = LogBroker::new(
            Arc::new(log.clone()),
            Arc::new(store.clone()),
            Arc::new(store),
        )
        .partitions(PARTITIONS)
        .clock(clock);
        Box::pin(std::future::ready(
            Box::new(Harness { log, broker }) as Box<dyn TestBroker>
        ))
    }
}

struct Harness {
    log: MemoryLog,
    broker: LogBroker,
}

impl Harness {
    fn with(&self, keys: Option<&EnvelopeKeys>) -> LogBroker {
        match keys {
            Some(keys) => self.broker.clone().keys(keys.clone()),
            None => self.broker.clone(),
        }
    }
}

struct Stats(Arc<LogConsumerStats>);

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

struct Reader(LogCommandReader);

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
            .lease_ttl(Duration::from_secs(1));
        if let Some(hooks) = setup.hooks {
            consumer = consumer.hooks(hooks);
        }
        TestConsumer {
            probe: Arc::new(Stats(consumer.stats())),
            commands: Arc::new(consumer.commands()) as Arc<dyn CommandSink>,
            source: Box::new(consumer),
        }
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
        Box::pin(async {})
    }
}

fn clock() -> Arc<dyn Clock> {
    Arc::new(RealClock::new())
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
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let store = Memory::new(Arc::clone(&clock));
    let log = MemoryLog::new().dedup(64);
    let broker = LogBroker::new(
        Arc::new(log.clone()),
        Arc::new(store.clone()),
        Arc::new(store),
    )
    .partitions(PARTITIONS)
    .clock(clock);
    let harness = Harness { log, broker };
    conformance::quarantine(&harness, &self::clock()).await;
    let partition = conformance::envelope(1, 5).partition;
    assert_eq!(harness.log.len(Topic::Quarantine, partition), 1);
}
