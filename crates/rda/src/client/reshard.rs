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
//!
//! With persisted sessions the client takes the session leases of the
//! shards the larger count adds before the new generation connects
//! ([`Leasing`]); the leases of the other shard numbers it holds already,
//! and they pass to the new shards at the cut-over.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError};

use rda_base::metrics::MetricsSink as _;
use rda_base::rt::BoxFuture;
use rda_gateway::dispatch::{Dispatch, Envelope, Lifecycle, Overflow, Payload};
use rda_gateway::persist::SessionPark;
pub(super) use rda_gateway::persist::generation::ReadyWatch;
use rda_gateway::persist::generation::{GENERATION_EPOCHS, next_total};
use rda_gateway::pipeline::process;
use rda_gateway::shard::close::FatalReason;
use rda_gateway::shard::control::{self, ShardHandle};
use rda_gateway::shard::identify::SessionStartGate;
use rda_gateway::shard::interaction::InteractionSender;
use rda_gateway::shard::overlap::{FrameFilter, Overlap};
use rda_gateway::shard::session::{SessionConfig, ShardId};
use rda_gateway::shard::task::{self, ShardExit, ShardOptions};
use rda_http::client::Http;
use rda_rt::tokio::{Cancellation, TaskTracker};
use rda_store::identify::IdentifyQueue;
use tokio::sync::mpsc;

use super::Inner;
use crate::config::ShardRange;

/// A shard's exit, with the generation it belonged to and its number.
pub(super) type Exit = (u64, u32, ShardExit);

/// A generation being prepared: done once it is ready to take over, or
/// with the reason it cannot.
pub(super) type Preparing =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<Generation, PrepareError>> + Send>>;

/// Takes the session leases a generation of that many shards needs on top
/// of the ones held already, and returns where its shards leave their
/// sessions, by shard number. Only used with persisted sessions.
pub(super) type Leasing =
    Box<dyn FnOnce(u32) -> BoxFuture<'static, Result<Vec<SessionPark>, PrepareError>> + Send>;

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
    /// The shards of this process; of a generation it runs no shard of,
    /// the whole range.
    pub(super) range: ShardRange,
    /// The numbers of the shards this process runs: those of `range`, or
    /// none.
    pub(super) shards: std::ops::Range<u32>,
    /// A handle per shard number, for commands.
    pub(super) handles: Vec<ShardHandle>,
    /// Stops its shard tasks; their processing tasks then drain.
    pub(super) cancel: Cancellation,
    /// The version of the bot's presence its shards identify with.
    pub(super) presence: u64,
    /// Where its shards leave their sessions, by shard number; empty when
    /// the client keeps them elsewhere or does not persist sessions.
    #[cfg_attr(not(feature = "persist"), allow(dead_code))]
    pub(super) parks: Vec<SessionPark>,
    /// Follows which of its shards are connected; `None` for the shards the
    /// client started with, and when it runs none.
    pub(super) watch: Option<Arc<ReadyWatch>>,
}

/// Starts generations of shards; everything they share.
pub(super) struct Launcher {
    pub(super) inner: Arc<Inner>,
    /// The event dispatcher, without the health monitor (each generation
    /// gets its own view of it).
    pub(super) executor: Option<Arc<dyn Dispatch>>,
    /// The voice backend, which hears the serving generation only.
    pub(super) voice: Option<Arc<crate::voice::Backend>>,
    pub(super) queue: Arc<dyn IdentifyQueue>,
    pub(super) gateway_url: String,
    pub(super) interactions: InteractionSender,
    pub(super) tracker: TaskTracker,
    /// The client's cancellation: processing tasks stop with it.
    pub(super) stop: Cancellation,
    pub(super) overlap: Overlap,
    /// The session start count every generation's shards share.
    pub(super) starts: Option<Arc<SessionStartGate>>,
    /// The guilds the bot is in, to tell a new one from a loaded one.
    pub(super) guilds: Arc<crate::joins::KnownGuilds>,
    /// The generation the health monitor follows.
    pub(super) current: Arc<AtomicU64>,
    pub(super) exits: mpsc::UnboundedSender<Exit>,
    /// The workers of the bot's jobs, which follow its shards.
    pub(super) job_workers: Option<Arc<super::job_workers::JobWorkers>>,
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
    /// tells when every shard of `range` is connected. Used when the
    /// shards of a bot run in several processes, so the old generation of
    /// another process serves a guild until every process cuts over.
    /// `configure` adjusts each shard's options.
    pub(super) fn launch_held(
        &self,
        number: u64,
        range: ShardRange,
        configure: &mut dyn FnMut(u32, &mut ShardOptions),
    ) -> (Generation, Arc<ReadyWatch>) {
        let watch = Arc::new(ReadyWatch::held(
            self.overlap.clone(),
            range.end() - range.start(),
        ));
        let mut generation = self.launch_with(
            number,
            range,
            Arc::clone(&watch) as Arc<dyn FrameFilter>,
            Some(Arc::clone(&watch)),
            configure,
        );
        generation.watch = Some(Arc::clone(&watch));
        (generation, watch)
    }

    fn launch_with(
        &self,
        number: u64,
        range: ShardRange,
        filter: Arc<dyn FrameFilter>,
        hold: Option<Arc<ReadyWatch>>,
        configure: &mut dyn FnMut(u32, &mut ShardOptions),
    ) -> Generation {
        let total = range.total();
        let cancel = self.stop.child();
        let executor = self.observed(number, hold);
        // Before the shards read it, so no change is missed.
        let presence = self.inner.presences.version();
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
            shards: range.shards(),
            handles,
            cancel,
            presence,
            parks: Vec::new(),
            watch: None,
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
    /// voice backend and the health monitor, which hear the serving
    /// generation only, and withholding every event while `hold` is not
    /// set.
    fn observed(&self, number: u64, hold: Option<Arc<ReadyWatch>>) -> Option<Arc<dyn Dispatch>> {
        self.executor.clone().map(|dispatch| -> Arc<dyn Dispatch> {
            let watch = hold.clone();
            let held = Box::new(move || watch.as_ref().is_some_and(|watch| watch.is_held()));
            let inner: Arc<dyn Dispatch> = match hold {
                Some(watch) => Arc::new(Held {
                    inner: dispatch,
                    watch,
                }),
                None => dispatch,
            };
            let inner = Arc::new(crate::joins::Observed {
                guilds: Arc::clone(&self.guilds),
                generation: number,
                held,
                inner,
            });
            let generation = Some((number, Arc::clone(&self.current)));
            let inner = Arc::new(crate::health::Observed {
                monitor: Arc::clone(&self.inner.health),
                inner,
                generation: generation.clone(),
            });
            match &self.voice {
                Some(voice) => Arc::new(crate::voice::Observed::new(
                    Arc::clone(voice),
                    inner,
                    generation,
                )),
                None => inner,
            }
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
            // Shards are started from their range, so below its total.
            ShardId::new(shard, total).unwrap_or(ShardId::SINGLE),
            inner.intents,
        );
        // One set while the client runs outlives the shard that took it.
        session.presence = inner
            .presences
            .for_shard(shard, total)
            .or_else(|| inner.presence.clone());
        let mut options = ShardOptions::new(session, self.gateway_url.clone());
        options.interactions = Some(self.interactions.clone());
        options.metrics = Some(inner.metrics.registry.clone());
        options.filter = Some(Arc::clone(filter));
        options.epoch_base = number * GENERATION_EPOCHS;
        options.session_starts = self.starts.clone();
        if let Some(proxy) = &inner.network_proxy {
            options.network_proxy = proxy.clone();
        }
        #[cfg(feature = "record")]
        {
            options.tap = inner.recorder.as_ref().map(crate::record::Recorder::tap);
        }
        configure(shard, &mut options);
        let (handle, control) = control::channel();
        options.control = Some(control);
        let (events, mut received) = mpsc::channel(super::EVENT_SLOTS);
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
    /// jobs follow its shard count. The caller then stops the old
    /// generation.
    pub(super) fn install(&self, generation: &mut Generation) {
        let inner = &self.inner;
        let range = generation.range;
        self.current.store(generation.number, Ordering::Release);
        let watch = generation.watch.take();
        let connected = |shard| watch.as_ref().is_none_or(|watch| watch.is_connected(shard));
        inner.health.reshard(generation.shards.clone(), connected);
        *inner.shards.lock().unwrap_or_else(PoisonError::into_inner) =
            std::mem::take(&mut generation.handles);
        // After the handles: the calls join again through the new shards.
        if let Some(voice) = &self.voice {
            let now = inner.clock.mono();
            voice.resharded(&generation.shards, range.total(), connected, now);
        }
        self.catch_up_presence(generation.presence);
        if let Some(workers) = &self.job_workers {
            workers.follow(generation.shards.clone(), range.total());
        }
        inner.metrics.registry.set(
            rda_base::metrics::GATEWAY_SHARD_GENERATION,
            &[],
            generation.number as f64,
        );
    }

    /// Sends the shards whose handles were just put in place the presences
    /// set since `version`, which only their predecessors got.
    pub(super) fn catch_up_presence(&self, version: u64) {
        let presences = self.inner.presences.clone();
        if presences.version() != version {
            let stop = self.stop.clone();
            // Tracked: it ends at shutdown.
            let _ = self.tracker.spawn(async move {
                tokio::select! {
                    () = presences.catch_up(version) => {}
                    () = stop.cancelled() => {}
                }
            });
        }
    }

    /// Tells the handlers that shard `shard` of the serving generation
    /// lost its connection and its session, for a shard that was stopped:
    /// a shard says so itself only while it goes on. Nothing is told when
    /// the shard was offline already.
    pub(super) fn announce_stopped(&self, shard: u32) {
        if !self.inner.health.told_down(shard) {
            return;
        }
        if let Some(executor) = &self.executor {
            let now = self.inner.clock.mono();
            for notice in [
                Lifecycle::disconnected(None, true),
                Lifecycle::SessionInvalidated,
            ] {
                // A full dispatcher loses the notice; the shard comes back
                // either way.
                let _ =
                    executor.try_dispatch(Envelope::new(shard, now, Payload::Lifecycle(notice)));
            }
        }
    }

    /// Reads the shard count Discord recommends now, starts generation
    /// `number` with it next to the running one (of `old` shards) and
    /// returns it once each of its shards received `READY`; see the
    /// [module docs](self). `leasing` takes the session leases of the new
    /// shards first, with persisted sessions.
    pub(super) async fn prepare(
        &self,
        http: Http,
        number: u64,
        old: u32,
        leasing: Option<Leasing>,
    ) -> Result<Generation, PrepareError> {
        let gateway = http
            .api()
            .get_bot_gateway()
            .await
            .map_err(|error| PrepareError {
                reason: FatalReason::ShardingRequired,
                message: format!("cannot read the recommended shard count: {error}"),
            })?;
        // discord: developers/events/gateway.mdx, "Sharding": the recommended count.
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
        let parks = match leasing {
            Some(leasing) => leasing(total).await?,
            None => Vec::new(),
        };
        self.overlap.open();
        let range = ShardRange::full(total).expect("a shard count of at least one");
        let watch = Arc::new(ReadyWatch::new(self.overlap.clone(), total));
        let mut generation = self.launch(
            number,
            range,
            Arc::clone(&watch) as Arc<dyn FrameFilter>,
            &mut |shard, options| options.park = parks.get(shard as usize).cloned(),
        );
        generation.parks = parks;
        watch.all_ready().await;
        generation.watch = Some(watch);
        Ok(generation)
    }
}

/// The [`Leasing`] of a client that keeps the session leases of `started`.
#[cfg(feature = "persist")]
pub(super) fn leasing(
    persister: &Arc<crate::persist::Persister>,
    started: &crate::persist::Started,
    cancel: &Cancellation,
) -> Leasing {
    let grow = persister.grow(started, cancel);
    Box::new(move |total| {
        Box::pin(async move {
            grow(total).await.map_err(lease_lost)?;
            Ok((0..total).map(|_| SessionPark::new()).collect())
        })
    })
}

/// The reason the client stops when the session lease of `shard` is lost
/// while a new generation connects: another process may run that shard now,
/// and a start later waits for the lease before it connects anything.
#[cfg(feature = "persist")]
pub(super) fn lease_lost(shard: u32) -> PrepareError {
    PrepareError {
        reason: FatalReason::ShardingRequired,
        message: format!(
            "the session lease of shard {shard} was lost while the client was starting more \
             shards; start the client again"
        ),
    }
}

/// The dispatcher of a held generation: drops every event (completing its
/// sequence number) while `watch` holds the generation, then passes them
/// on.
struct Held {
    inner: Arc<dyn Dispatch>,
    watch: Arc<ReadyWatch>,
}

impl Dispatch for Held {
    fn try_dispatch(&self, envelope: Envelope) -> Result<(), Overflow> {
        if !self.watch.is_held() {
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
