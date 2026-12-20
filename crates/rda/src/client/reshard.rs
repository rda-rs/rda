//! Generations of shards and live resharding.
//!
//! The client runs its shards as a *generation*: one shard count, one set
//! of connections. When Discord closes a shard with close code 4011
//! (sharding required: the bot has too many guilds for its shard count),
//! a client with automatic sharding starts the next generation with the
//! shard count Discord now recommends, next to the old one:
//!
//! 1. The shared [`Overlap`] opens: from now on each dispatch is admitted
//!    once, from whichever generation delivers it first, and the cache
//!    applies events in the order they are admitted.
//! 2. The new generation identifies (paced by the identify queue like any
//!    start) while the old one keeps delivering the events of its guilds.
//!    Each new shard uses a daily session start: the client reads the
//!    limit again first, and stops with `SessionStartsExhausted` instead
//!    if the new shards would leave less than the reserve.
//! 3. Once every new shard received `READY`, the client cuts over: commands
//!    and voice go to the new shards, health and jobs follow the new shard
//!    count, and the old shards close. Their processing tasks finish what
//!    they had already taken, so nothing admitted is lost.
//! 4. The overlap stays open for its window after the cut-over, dropping
//!    the new generation's late copies of what the old one delivered, then
//!    closes; the new generation's cache positions are above every
//!    position of the old one.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use rda_base::metrics::MetricsSink as _;
use rda_gateway::dispatch::{Dispatch, Envelope, Overflow};
use rda_gateway::persist::generation::next_total;
use rda_gateway::pipeline::process;
use rda_gateway::shard::close::FatalReason;
use rda_gateway::shard::control::{self, ShardHandle};
use rda_gateway::shard::identify::SessionStartGate;
use rda_gateway::shard::interaction::InteractionSender;
use rda_gateway::shard::overlap::{FrameFilter, Overlap};
use rda_gateway::shard::peek::peek;
use rda_gateway::shard::session::{SessionConfig, ShardId};
use rda_gateway::shard::task::{self, ShardExit, ShardOptions};
use rda_http::client::Http;
use rda_rt::tokio::{Cancellation, TaskTracker};
use rda_store::identify::IdentifyQueue;
use tokio::sync::{Notify, mpsc};

use super::Inner;
use crate::config::ShardRange;

/// Session epochs reserved for each generation: generation `g` counts its
/// shards' epochs up from `g * GENERATION_EPOCHS`, so its cache positions
/// are above the old generation's unless an old shard started more than
/// this many sessions.
pub(super) const GENERATION_EPOCHS: u64 = 1 << 16;

/// A shard's exit, with the generation it belonged to and its number.
pub(super) type Exit = (u64, u32, ShardExit);

/// A generation being prepared: done once it is ready to take over, or
/// with the reason it cannot.
pub(super) type Preparing =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<Generation, PrepareError>> + Send>>;

/// Why a new generation could not be started: the client stops with
/// `reason`, logging `message`.
#[derive(Debug)]
pub(super) struct PrepareError {
    pub(super) reason: FatalReason,
    pub(super) message: String,
}

/// A running generation of shards.
#[derive(Debug)]
pub(super) struct Generation {
    /// Its number: 0 for the shards the client started with.
    pub(super) number: u64,
    /// Its shards.
    pub(super) range: ShardRange,
    /// A handle per shard number, for commands.
    pub(super) handles: Vec<ShardHandle>,
    /// Stops its shard tasks; their processing tasks then drain.
    pub(super) cancel: Cancellation,
}

/// Starts generations of shards; everything they share.
pub(super) struct Launcher {
    pub(super) inner: Arc<Inner>,
    /// The event dispatcher, without the health monitor (each generation
    /// gets its own view of it).
    pub(super) executor: Option<Arc<dyn Dispatch>>,
    pub(super) queue: Arc<dyn IdentifyQueue>,
    pub(super) gateway_url: String,
    pub(super) interactions: InteractionSender,
    pub(super) tracker: TaskTracker,
    /// The client's cancellation: processing tasks stop with it.
    pub(super) stop: Cancellation,
    pub(super) overlap: Overlap,
    /// The session start count every generation's shards share.
    pub(super) starts: Option<Arc<SessionStartGate>>,
    /// The generation the health monitor follows.
    pub(super) current: Arc<AtomicU64>,
    pub(super) exits: mpsc::UnboundedSender<Exit>,
}

impl Launcher {
    /// Starts generation `number` with the shards of `range` that this
    /// process runs (`owned`, the whole range unless shards are split
    /// across processes). `filter` sees every dispatch frame; `configure`
    /// adjusts each shard's options.
    pub(super) fn launch(
        &self,
        number: u64,
        range: ShardRange,
        filter: Arc<dyn FrameFilter>,
        configure: &mut dyn FnMut(u32, &mut ShardOptions),
    ) -> Generation {
        self.launch_with(number, range, filter, None, configure)
    }

    /// Starts generation `number` with the shards of `range` *held*: they
    /// connect and their events reach the cache, but no handler, until the
    /// returned watch is [released](ReadyWatch::release). The watch also
    /// tells when every shard of `range` received `READY`. Used when the
    /// shards of a bot run in several processes, so the old generation of
    /// another process serves a guild until every process cuts over.
    /// `configure` adjusts each shard's options.
    pub(super) fn launch_held(
        &self,
        number: u64,
        range: ShardRange,
        configure: &mut dyn FnMut(u32, &mut ShardOptions),
    ) -> (Generation, Arc<ReadyWatch>) {
        let hold = Arc::new(AtomicBool::new(false));
        let watch = Arc::new(ReadyWatch::new(
            self.overlap.clone(),
            range.end() - range.start(),
            Some(Arc::clone(&hold)),
        ));
        let generation = self.launch_with(
            number,
            range,
            Arc::clone(&watch) as Arc<dyn FrameFilter>,
            Some(hold),
            configure,
        );
        (generation, watch)
    }

    fn launch_with(
        &self,
        number: u64,
        range: ShardRange,
        filter: Arc<dyn FrameFilter>,
        hold: Option<Arc<AtomicBool>>,
        configure: &mut dyn FnMut(u32, &mut ShardOptions),
    ) -> Generation {
        let total = range.total();
        let cancel = self.stop.child();
        let executor = self.observed(number, hold);
        let mut handles = Vec::with_capacity(usize::try_from(total).unwrap_or(0));
        for shard in 0..total {
            if !range.contains(shard) {
                // Shards of other processes get a handle whose shard never
                // runs, so commands for them fail as stopped.
                handles.push(control::channel().0);
                continue;
            }
            handles.push(self.spawn(number, total, shard, &executor, &filter, &cancel, configure));
        }
        Generation {
            number,
            range,
            handles,
            cancel,
        }
    }

    /// Starts shard `shard` of the running generation again, in place of
    /// one that stopped (its session lease was lost and has been taken
    /// again), and returns its handle. `configure` adjusts its options; it
    /// identifies unless given a session to resume.
    #[cfg(feature = "persist")]
    pub(super) fn relaunch(
        &self,
        generation: &Generation,
        shard: u32,
        filter: Arc<dyn FrameFilter>,
        configure: &mut dyn FnMut(u32, &mut ShardOptions),
    ) -> ShardHandle {
        let executor = self.observed(generation.number, None);
        self.spawn(
            generation.number,
            generation.range.total(),
            shard,
            &executor,
            &filter,
            &generation.cancel,
            configure,
        )
    }

    /// The event dispatcher as generation `number` sees it: behind the
    /// health monitor, and withholding every event while `hold` is not
    /// set.
    fn observed(&self, number: u64, hold: Option<Arc<AtomicBool>>) -> Option<Arc<dyn Dispatch>> {
        self.executor.clone().map(|dispatch| -> Arc<dyn Dispatch> {
            let inner: Arc<dyn Dispatch> = match hold {
                Some(released) => Arc::new(Held {
                    inner: dispatch,
                    released,
                }),
                None => dispatch,
            };
            Arc::new(crate::health::Observed {
                monitor: Arc::clone(&self.inner.health),
                inner,
                generation: Some((number, Arc::clone(&self.current))),
            })
        })
    }

    /// Spawns shard `shard` of `total` in generation `number`, with its
    /// processing task, until `cancel` fires; its exit goes to the exit
    /// channel.
    #[allow(clippy::too_many_arguments)]
    fn spawn(
        &self,
        number: u64,
        total: u32,
        shard: u32,
        executor: &Option<Arc<dyn Dispatch>>,
        filter: &Arc<dyn FrameFilter>,
        cancel: &Cancellation,
        configure: &mut dyn FnMut(u32, &mut ShardOptions),
    ) -> ShardHandle {
        let inner = &self.inner;
        let mut session = SessionConfig::new(
            inner.token.clone(),
            ShardId {
                number: shard,
                total,
            },
            inner.intents,
        );
        session.presence = inner.presence.clone();
        let mut options = ShardOptions::new(session, self.gateway_url.clone());
        options.interactions = Some(self.interactions.clone());
        options.metrics = Some(inner.metrics.registry.clone());
        options.filter = Some(Arc::clone(filter));
        options.epoch_base = number * GENERATION_EPOCHS;
        options.session_starts = self.starts.clone();
        #[cfg(feature = "record")]
        {
            options.tap = inner.recorder.as_ref().map(crate::record::Recorder::tap);
        }
        configure(shard, &mut options);
        let (handle, control) = control::channel();
        options.control = Some(control);
        let (events, mut received) = mpsc::channel(64);
        match executor {
            Some(executor) => {
                // Stopped by the client, not the generation: after a
                // cut-over it finishes what its shard handed it.
                let processing = process::run(
                    shard,
                    received,
                    Arc::clone(executor),
                    inner.stages().unordered_while(self.overlap.unordered()),
                    Arc::clone(&inner.clock),
                    self.stop.clone(),
                );
                // Tracked: shutdown waits for it.
                let _ = self.tracker.spawn(processing);
            }
            None => {
                // No event handlers: release every frame's budget and
                // sequence number at once.
                // Tracked: shutdown waits for it.
                let _ = self
                    .tracker
                    .spawn(async move { while received.recv().await.is_some() {} });
            }
        }
        let run = task::run(
            options,
            Arc::clone(&inner.clock),
            Arc::clone(&self.queue),
            events,
            cancel.clone(),
        );
        let exits = self.exits.clone();
        // Tracked: shutdown waits for it.
        let _ = self.tracker.spawn(async move {
            let _ = exits.send((number, shard, run.await));
        });
        handle
    }

    /// Makes `generation` the one the client serves: commands and voice go
    /// to its shards, the health monitor follows them, and shard-affine
    /// jobs follow its shard count (the old generation had `old_total`
    /// shards; its job workers stay for jobs queued under its count). The
    /// caller then stops the old generation.
    pub(super) fn install(&self, generation: &mut Generation, old_total: u32, http: &Http) {
        let inner = &self.inner;
        let range = generation.range;
        self.current.store(generation.number, Ordering::Release);
        inner.health.reshard(range.shards());
        *inner.shards.lock().unwrap_or_else(PoisonError::into_inner) =
            std::mem::take(&mut generation.handles);
        if let Ok(jobs) = inner.router.states().get::<crate::jobs::Jobs>() {
            jobs.set_shard_total(range.total());
            for worker in jobs.workers(old_total..range.total(), http) {
                let worker = worker.states(inner.router.states());
                let stop = self.stop.clone();
                // Tracked: shutdown waits for the running jobs.
                let _ = self
                    .tracker
                    .spawn(async move { worker.run(stop.cancelled()).await });
            }
        }
        inner.metrics.registry.set(
            rda_base::metrics::GATEWAY_SHARD_GENERATION,
            &[],
            generation.number as f64,
        );
    }

    /// Reads the shard count Discord recommends now, starts generation
    /// `number` with it next to the running one (of `old` shards) and
    /// returns it once each of its shards received `READY`; see the
    /// [module docs](self).
    pub(super) async fn prepare(
        &self,
        http: Http,
        number: u64,
        old: u32,
    ) -> Result<Generation, PrepareError> {
        let gateway = http
            .api()
            .get_bot_gateway()
            .await
            .map_err(|error| PrepareError {
                reason: FatalReason::ShardingRequired,
                message: format!("cannot read the recommended shard count: {error}"),
            })?;
        // discord: topics/gateway.mdx, "Sharding": the recommended count.
        let recommended = u32::try_from(gateway.shards.max(1)).unwrap_or(1);
        let total = next_total(old, recommended, self.inner.shard_multiple);
        if let Some(starts) = &self.starts {
            // discord: discord-api-docs developers/events/gateway.mdx,
            // "Session Start Limit Object": every new shard identifies.
            starts.update(&gateway.session_start_limit);
            starts.set_shard_total(total);
            starts.check_mass(total).map_err(|reason| PrepareError {
                reason,
                message: format!(
                    "{total} new shards would each use a session start, and only {} are left: {reason}",
                    starts.remaining()
                ),
            })?;
        }
        tracing::warn!(
            old,
            new = total,
            "Discord requires more shards (close code 4011): starting a new generation of \
             shards next to the running one"
        );
        self.overlap.open();
        let range = ShardRange::full(total).expect("a shard count of at least one");
        let watch = Arc::new(ReadyWatch::new(self.overlap.clone(), total, None));
        let generation = self.launch(
            number,
            range,
            Arc::clone(&watch) as Arc<dyn FrameFilter>,
            &mut |_, _| {},
        );
        watch.all_ready().await;
        Ok(generation)
    }
}

/// The overlap filter of a new generation that also notices when each of
/// its shards received `READY`.
///
/// A held generation's watch (with `hold`) passes every dispatch on but
/// `INTERACTION_CREATE` until it is [released](Self::release): the
/// pipeline fills the cache while the dispatcher withholds the events
/// (see [`Held`]), and an interaction is answered by the generation that
/// serves its guild. The overlap only sees the generation's frames once
/// it is released, so a withheld copy never suppresses the copy the
/// serving generation delivers.
#[derive(Debug)]
pub(super) struct ReadyWatch {
    overlap: Overlap,
    total: usize,
    ready: Mutex<HashSet<u32>>,
    notify: Notify,
    hold: Option<Arc<AtomicBool>>,
}

impl ReadyWatch {
    /// A watch for `total` shards; with `hold`, held until it is set.
    fn new(overlap: Overlap, total: u32, hold: Option<Arc<AtomicBool>>) -> Self {
        Self {
            overlap,
            total: usize::try_from(total).unwrap_or(usize::MAX),
            ready: Mutex::default(),
            notify: Notify::new(),
            hold,
        }
    }

    /// Lets a held generation's events through to the handlers.
    pub(super) fn release(&self) {
        if let Some(hold) = &self.hold {
            hold.store(true, Ordering::Release);
        }
    }

    /// Whether the generation is held.
    fn held(&self) -> bool {
        self.hold
            .as_ref()
            .is_some_and(|hold| !hold.load(Ordering::Acquire))
    }

    /// Waits until every shard received `READY`.
    pub(super) async fn all_ready(&self) {
        loop {
            let notified = self.notify.notified();
            if self
                .ready
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .len()
                >= self.total
            {
                return;
            }
            notified.await;
        }
    }
}

impl FrameFilter for ReadyWatch {
    fn admit(&self, shard: u32, frame: &[u8]) -> bool {
        let name = peek(frame)
            .ok()
            .and_then(|envelope| envelope.event_name(frame));
        // discord: discord-api-docs developers/events/gateway.mdx: READY
        // is the first dispatch of a new session.
        let is_ready = name == Some(b"READY".as_slice());
        if is_ready {
            let mut ready = self.ready.lock().unwrap_or_else(PoisonError::into_inner);
            if ready.insert(shard) && ready.len() >= self.total {
                self.notify.notify_waiters();
            }
        }
        if self.held() {
            return name != Some(b"INTERACTION_CREATE".as_slice());
        }
        self.overlap.admit(shard, frame)
    }
}

/// The dispatcher of a held generation: drops every event (completing its
/// sequence number) until `released` is set, then passes them on.
struct Held {
    inner: Arc<dyn Dispatch>,
    released: Arc<AtomicBool>,
}

impl Dispatch for Held {
    fn try_dispatch(&self, envelope: Envelope) -> Result<(), Overflow> {
        if self.released.load(Ordering::Acquire) {
            return self.inner.try_dispatch(envelope);
        }
        // Withheld: the generation serving the guild dispatches it.
        drop(envelope);
        Ok(())
    }

    fn abandon_heaviest_key(&self) -> usize {
        self.inner.abandon_heaviest_key()
    }
}
