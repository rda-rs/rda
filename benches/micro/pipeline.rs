//! `micro-pipeline`: instruction counts of the gateway's processing task
//! and of startup under Valgrind's Callgrind (with gungraun).
//!
//! - `dispatch`: frames as the shard hands them on, through the processing
//!   task (`rda_gateway::pipeline::process::run`): parsed, applied to the
//!   cache, wrapped in an envelope and handed to a dispatcher that runs a
//!   small synchronous handler and drops the envelope (which completes its
//!   sequence number and budget charge). The bot client's keyed executor,
//!   which runs async handlers per ordering key, lives in the `rda` crate
//!   and is not measured here: these counts are the layer below it.
//! - `startup`: restoring a cache snapshot of a mid-size bot, and the
//!   alternative without one: the `READY` and `GUILD_CREATE` burst of the
//!   same guilds through the processing task.
//!
//! Linux only (Valgrind); elsewhere this builds to a stub. Run it through
//! the gate, `cargo xtask bench-gate` (see `benches/README.md`).

#[cfg(target_os = "linux")]
#[allow(dead_code)]
mod fixtures;

#[cfg(target_os = "linux")]
mod linux {
    use std::hint::black_box;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use bytes::{Bytes, BytesMut};
    use gungraun::{library_benchmark, library_benchmark_group};
    use rda_base::time::{Mono, Wall};
    use rda_cache::snapshot::RestoreReport;
    use rda_cache::{Cache, CachePolicy, MemberPolicy};
    use rda_gateway::dispatch::{Dispatch, Envelope, Overflow, Payload};
    use rda_gateway::pipeline::budget::{ByteBudget, ShardBudget};
    use rda_gateway::pipeline::process::{Stages, run};
    use rda_gateway::pipeline::watermark::Watermark;
    use rda_gateway::shard::task::ShardEvent;
    use rda_model::gateway::{DispatchEvent, EventKind};
    use rda_rt::test::TestClock;
    use rda_rt::tokio::Cancellation;
    use tokio::runtime::Runtime;
    use tokio::sync::mpsc;

    use crate::fixtures::{self, FIRST_MEMBER_ID, GUILD_ID, GuildSize};

    /// Guilds of the mid-size bot in the startup benchmarks.
    const STARTUP_GUILDS: usize = 10;

    /// The dispatcher: a handler that looks at each event and lets it go.
    #[derive(Default)]
    struct Handler {
        handled: AtomicU64,
    }

    impl Dispatch for Handler {
        fn try_dispatch(&self, envelope: Envelope) -> Result<(), Overflow> {
            if let Payload::Event(DispatchEvent::MessageCreate(message)) = &envelope.payload {
                black_box(message.content.len());
            }
            self.handled.fetch_add(1, Ordering::Relaxed);
            // Dropping the envelope completes its sequence number and
            // returns its budget charge.
            drop(envelope);
            Ok(())
        }
    }

    /// The processing task's inputs: a runtime to drive it on, the frames
    /// already queued by the shard (the channel is closed behind them, so
    /// the task ends once it handled them), the stages and the dispatcher.
    struct Pipeline {
        runtime: Runtime,
        events: mpsc::Receiver<ShardEvent>,
        stages: Stages,
        handler: Arc<Handler>,
        // Kept so the charges and tokens of the queued frames stay valid.
        budget: ShardBudget,
        watermark: Watermark,
        expected: u64,
    }

    /// Queues `frames` as the shard would (charged to the budget, with a
    /// sequence token each) for a processing task with `cache`, if any.
    fn pipeline(frames: Vec<Vec<u8>>, cache: Option<Arc<Cache>>) -> Pipeline {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("a runtime");
        let budget = ByteBudget::new(64 * 1024 * 1024)
            .expect("a valid budget")
            .shard(64 * 1024 * 1024, 0)
            .expect("a valid shard cap");
        let mut watermark = Watermark::new(frames.len().max(64));
        let (sender, events) = mpsc::channel(frames.len().max(1));
        let expected = frames.len() as u64;
        for (seq, frame) in (1..).zip(frames) {
            // A frozen slice of the decompression buffer, as the shard
            // hands frames on.
            let frame = BytesMut::from(&frame[..]).freeze();
            sender
                .try_send(ShardEvent::Dispatch {
                    charge: budget.try_charge(frame.len()).expect("room in the budget"),
                    seq: watermark.issue(seq, Mono::ZERO),
                    frame: Bytes::clone(&frame),
                    received_at: Mono::ZERO,
                    trace: None,
                })
                .unwrap_or_else(|_| panic!("room in the channel"));
        }
        let stages = match cache {
            Some(cache) => Stages::new().cache(cache),
            None => Stages::new(),
        };
        Pipeline {
            runtime,
            events,
            stages,
            handler: Arc::default(),
            budget,
            watermark,
            expected,
        }
    }

    /// A cache with the medium guild (100 members, 50 roles, 50 channels)
    /// and the default policy.
    fn medium_guild_cache() -> Arc<Cache> {
        let cache = Cache::new();
        let mut guild = fixtures::guild_create(GUILD_ID, GuildSize::MEDIUM);
        cache.apply(
            &DispatchEvent::from_json(EventKind::GuildCreate, &mut guild).expect("a valid fixture"),
        );
        Arc::new(cache)
    }

    /// `count` typical `MESSAGE_CREATE` frames in the medium guild's
    /// channels, from its members.
    fn typical_messages(count: usize) -> Vec<Vec<u8>> {
        (0..count)
            .map(|index| {
                let data = fixtures::typical_message(
                    1_150_000_000_200_000_000 + index as u64,
                    fixtures::CHANNEL_ID + (index % 50) as u64,
                    FIRST_MEMBER_ID + (index % 100) as u64,
                );
                fixtures::dispatch("MESSAGE_CREATE", index as u64 + 1, &data)
            })
            .collect()
    }

    fn messages_with_cache(count: usize) -> Pipeline {
        pipeline(typical_messages(count), Some(medium_guild_cache()))
    }

    fn messages_without_cache(count: usize) -> Pipeline {
        pipeline(typical_messages(count), None)
    }

    /// What a run leaves behind, dropped after the measurement: the
    /// runtime, the stages (and the cache they hold) and the dispatcher.
    type Done = (Runtime, Stages, Arc<Handler>, ShardBudget, Watermark);

    /// Runs the processing task until it handled every queued frame and
    /// saw the channel closed.
    fn drive(input: Pipeline) -> Done {
        let Pipeline {
            runtime,
            events,
            stages,
            handler,
            budget,
            watermark,
            expected,
        } = input;
        runtime.block_on(run(
            0,
            events,
            Arc::clone(&handler) as Arc<dyn Dispatch>,
            stages.clone(),
            Arc::new(TestClock::new(Wall::from_unix_millis(1_773_500_966_535))),
            Cancellation::new(),
        ));
        assert_eq!(handler.handled.load(Ordering::Relaxed), expected);
        (runtime, stages, handler, budget, watermark)
    }

    // Typical messages (0.9 KB) through the processing task with the
    // cache stage, to the handler. `messages_0` is the task's start and end
    // alone; the difference per message is the cost of one event.
    #[library_benchmark]
    #[bench::messages_0(args = (0), setup = messages_with_cache)]
    #[bench::messages_1(args = (1), setup = messages_with_cache)]
    #[bench::messages_100(args = (100), setup = messages_with_cache)]
    fn with_cache(input: Pipeline) -> Done {
        drive(input)
    }

    // The same without a cache: parse, envelope and handler only.
    #[library_benchmark]
    #[bench::messages_100(args = (100), setup = messages_without_cache)]
    fn without_cache(input: Pipeline) -> Done {
        drive(input)
    }

    library_benchmark_group!(
        name = dispatch;
        benchmarks = with_cache, without_cache
    );

    /// The guild size of the mid-size bot: the medium guild (100 members
    /// sent with the guild, half of them with a presence; 50 roles, 50
    /// channels). The same 100 users are members of every guild.
    const STARTUP_SIZE: GuildSize = GuildSize::MEDIUM;

    fn startup_policy() -> CachePolicy {
        CachePolicy::default().members(MemberPolicy::all())
    }

    /// The `READY` and the `GUILD_CREATE` of each of the bot's guilds.
    fn startup_frames() -> Vec<Vec<u8>> {
        let mut frames = vec![fixtures::dispatch(
            "READY",
            1,
            &fixtures::ready(STARTUP_GUILDS),
        )];
        frames.extend((0..STARTUP_GUILDS).map(|index| {
            fixtures::dispatch(
                "GUILD_CREATE",
                index as u64 + 2,
                &fixtures::numbered_guild_create(index, STARTUP_SIZE),
            )
        }));
        frames
    }

    fn guild_create_burst() -> Pipeline {
        pipeline(
            startup_frames(),
            Some(Arc::new(Cache::with_policy(startup_policy()))),
        )
    }

    // Startup without a snapshot: the `READY` of 10 guilds and their
    // `GUILD_CREATE`s (140 KB each) parsed, applied to an empty cache and
    // dispatched.
    #[library_benchmark]
    #[bench::guilds_10(args = (), setup = guild_create_burst)]
    fn ready_and_guild_creates(input: Pipeline) -> Done {
        drive(input)
    }

    /// An empty cache and the snapshot of a cache that went through the
    /// startup burst.
    fn snapshot() -> (Cache, Vec<u8>) {
        let full = Cache::with_policy(startup_policy());
        for index in 0..STARTUP_GUILDS {
            let mut data = fixtures::numbered_guild_create(index, STARTUP_SIZE);
            full.apply(
                &DispatchEvent::from_json(EventKind::GuildCreate, &mut data)
                    .expect("a valid fixture"),
            );
        }
        let bytes = full.snapshot(0, 1).encode();
        (Cache::with_policy(startup_policy()), bytes)
    }

    // Startup with a snapshot: the same 10 guilds restored into an empty
    // cache (decompressed, decoded and rebuilt, users shared).
    #[library_benchmark]
    #[bench::guilds_10(args = (), setup = snapshot)]
    fn snapshot_restore(input: (Cache, Vec<u8>)) -> (Cache, Vec<u8>, RestoreReport) {
        let (cache, bytes) = input;
        let report = cache
            .restore(black_box(&bytes), 0, 1)
            .expect("a valid snapshot");
        (cache, bytes, report)
    }

    library_benchmark_group!(
        name = startup;
        benchmarks = ready_and_guild_creates, snapshot_restore
    );
}

#[cfg(target_os = "linux")]
use linux::{dispatch, startup};

#[cfg(target_os = "linux")]
gungraun::main!(library_benchmark_groups = dispatch, startup);

#[cfg(not(target_os = "linux"))]
fn main() {
    // Valgrind runs on Linux only; `cargo xtask bench-gate` runs these
    // benchmarks there (WSL works).
}
