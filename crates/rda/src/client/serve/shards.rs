//! The running shards of a client, and what becomes of them: shards that
//! stop, and generations of shards that follow one another.
//!
//! With automatic sharding a 4011 close (sharding required) starts the next
//! generation within the process; see [`reshard`](super::super::reshard).
//!
//! With a shard range and a store the processes share, the processes agree
//! on a new shard generation through the generation record in the store
//! (`rda_store::generation`); [`Coordinator`] decides, this module carries
//! it out:
//!
//! 1. The process whose shard got 4011 asks for the next generation, with
//!    the shard count Discord now recommends. The shard stays stopped
//!    (Discord refuses it); its guilds receive nothing until the cut-over.
//! 2. Every process, watching the record, starts its part of the new
//!    generation *held*: the shards connect and fill the cache, but their
//!    events reach no handler, while the old generation keeps serving.
//!    Once all of its new shards received `READY`, the process reports
//!    them ready.
//! 3. The last report cuts over. Every process that sees it releases its
//!    new shards, moves commands, health and jobs to them, and keeps the
//!    old shards running for a short grace period before closing them, so
//!    no event falls between the processes' switches. Within a process the
//!    overlap drops the second copy of an event; across processes an event
//!    of that grace period can reach the handlers twice.
//!
//! A preparation that misses its deadline is given up, and the process
//! with the stopped shard asks again.
//!
//! With persisted sessions (`persist`), each generation keeps its own
//! session records and leases: a process takes the leases of its part of
//! the new generation before starting those shards, saves the sessions of
//! both its serving and its prepared shards at shutdown, and resumes the
//! sessions of the generation the bot runs when it starts. After the
//! cut-over the old shards close with code 1000 and their leases are
//! released.

use std::ops::ControlFlow;
use std::sync::{Arc, MutexGuard, PoisonError};

use rda_base::metrics::{GATEWAY_RESHARDS_TOTAL, MetricsSink as _};
use rda_base::rt::BoxFuture;
use rda_gateway::persist::coordination::{Action, Coordinator, Refused, ShardSlice, retire};
use rda_gateway::persist::generation::report_ready;
use rda_gateway::shard::close::FatalReason;
use rda_gateway::shard::control::{self, ShardHandle};
use rda_gateway::shard::overlap::DEFAULT_OVERLAP_WINDOW;
use rda_gateway::shard::task::{ShardExit, ShardOptions};
use rda_http::client::Http;
use tokio::sync::mpsc;

use super::super::gateway_rest::ClientRest;
use super::super::reshard::{Exit, Generation, Launcher, Preparing};
use super::sessions::{SessionEvent, Sessions};
use crate::config::ShardRange;

/// Whether the client goes on; it stops with the error that ends it, if
/// any.
pub(super) type Flow = ControlFlow<Option<Ending>>;

/// The error the client stops with.
pub(super) enum Ending {
    /// A shard stopped for good, for this reason.
    Fatal(FatalReason),
    /// Something of the client itself broke down, as this text says.
    Broken(String),
}

/// The shard range as the gateway crate counts it.
pub(super) fn slice(range: ShardRange) -> ShardSlice {
    ShardSlice {
        start: range.start(),
        end: range.end(),
        total: range.total(),
    }
}

/// The reverse of [`slice`].
pub(super) fn range(slice: ShardSlice) -> Option<ShardRange> {
    ShardRange::new(slice.start, slice.end, slice.total).ok()
}

/// What happened to the shards; see [`Shards::next`].
pub(super) enum Event {
    /// A shard ended.
    Exit(Option<Exit>),
    /// Something about the persisted sessions.
    Session(SessionEvent),
    /// The generation record changed.
    Record(Action),
    /// The request for a new generation ended.
    Asked(Result<bool, Refused>),
    /// The new generation of a client that reshards on its own is
    /// connected.
    Connected(Result<Generation, Refused>),
}

/// The shards of a run and everything that replaces them.
pub(super) struct Shards {
    pub(super) launcher: Arc<Launcher>,
    pub(super) http: Http,
    /// Whether this client replaces its shard set on its own, which needs
    /// automatic sharding.
    pub(super) reshards: bool,
    pub(super) exits: mpsc::UnboundedReceiver<Exit>,
    /// The serving generation; `None` for a worker, which runs no shards.
    pub(super) active: Option<Generation>,
    /// The next generation of a client that reshards on its own.
    pub(super) preparing: Option<Preparing>,
    /// For a client that reshards together with other processes.
    pub(super) coordinator: Option<Coordinator>,
    /// The request for a new generation under way.
    pub(super) asking: Option<BoxFuture<'static, Result<bool, Refused>>>,
    /// This process's part of a generation that has not taken over.
    pub(super) held: Option<Generation>,
    pub(super) sessions: Option<Sessions>,
}

impl Shards {
    /// Ends what still runs, and returns the serving shards and the sessions
    /// to save.
    pub(super) fn stop(mut self) -> (Option<Generation>, Option<Sessions>) {
        if let Some(sessions) = &mut self.sessions {
            sessions.stop();
        }
        (self.active, self.sessions)
    }

    /// The number of the serving generation.
    pub(super) fn current(&self) -> u64 {
        self.active.as_ref().map_or(0, |active| active.number)
    }

    /// The handles commands go through.
    pub(super) fn handles(&self) -> MutexGuard<'_, Vec<ShardHandle>> {
        let shards = &self.launcher.inner.shards;
        shards.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn count(&self, outcome: &'static str) {
        let metrics = &self.launcher.inner.metrics;
        metrics
            .registry
            .increment(GATEWAY_RESHARDS_TOTAL, &[outcome]);
    }

    /// Runs `work` to its end; shutdown waits for it.
    pub(super) fn spawn(&self, work: impl Future<Output = ()> + Send + 'static) {
        let _ = self.launcher.tracker.spawn(work);
    }

    /// Starts this process's part of the generation it should run next, and
    /// follows the cut-over once that part runs. To be called before every
    /// [`next`](Self::next).
    pub(super) fn advance(&mut self) {
        loop {
            self.prepare_part();
            let held = self.held.as_ref().map(|held| held.number);
            let Some(coordinator) = &mut self.coordinator else {
                return;
            };
            if !coordinator.state_mut().cut_over(held) {
                return;
            }
            self.cut_over();
        }
    }

    fn prepare_part(&mut self) {
        if self.held.is_some() {
            return;
        }
        let Some(coordinator) = &self.coordinator else {
            return;
        };
        let state = coordinator.state();
        let Some((number, total)) = state.wanted() else {
            return;
        };
        match (state.slice_of(total).and_then(range), &mut self.sessions) {
            (Some(part), None) => self.launch_part(number, part, &mut |_, _| {}),
            // The shards start once their leases are taken.
            (Some(part), Some(sessions)) => sessions.take(part, number, &self.launcher.stop),
            (None, _) if state.is_due() => self.held = Some(self.no_part(number, total)),
            (None, _) => {}
        }
    }

    /// Starts `part` of generation `number`, held, and reports it once it
    /// is connected.
    pub(super) fn launch_part(
        &mut self,
        number: u64,
        part: ShardRange,
        configure: &mut dyn FnMut(u32, &mut ShardOptions),
    ) {
        tracing::info!(
            generation = number,
            shards = %part,
            "starting this process's part of the new shard generation"
        );
        let (generation, watch) = self.launcher.launch_held(number, part, configure);
        if let Some(coordinator) = &self.coordinator {
            let store = coordinator.store().clone();
            let clock = Arc::clone(&self.launcher.inner.clock);
            let stop = generation.cancel.clone();
            // Tracked: it ends with the report or when the generation stops.
            self.spawn(async move {
                let generation = (number, part.total());
                let reporting = report_ready(
                    &store,
                    generation,
                    part.start(),
                    part.end(),
                    &watch,
                    &*clock,
                );
                tokio::select! {
                    () = reporting => {}
                    () = stop.cancelled() => {}
                }
            });
        }
        self.held = Some(generation);
    }

    /// A generation that took over and of which this process runs nothing.
    fn no_part(&self, number: u64, total: u32) -> Generation {
        tracing::warn!(
            generation = number,
            "this process runs none of the new generation's shards"
        );
        let range = ShardRange::full(total.max(1)).expect("a shard count of at least one");
        Generation {
            number,
            range,
            shards: 0..0,
            // Commands for them fail as stopped.
            handles: (0..range.total()).map(|_| control::channel().0).collect(),
            cancel: self.launcher.stop.child(),
            presence: self.launcher.inner.presences.version(),
            parks: Vec::new(),
            watch: None,
            waiting: None,
        }
    }

    /// The held part takes the place of the serving shards.
    fn cut_over(&mut self) {
        let mut generation = self.held.take().expect("its part runs");
        tracing::info!(
            generation = generation.number,
            shards = %generation.range,
            "every process of the bot has its new shards connected: cutting over"
        );
        let launcher = Arc::clone(&self.launcher);
        launcher.overlap.open();
        let serving = self.active.as_ref().map_or(0..0, |old| old.shards.clone());
        launcher.release(&generation, serving);
        // The old shards' handles, to stop them after the grace period; the
        // new ones take their place now.
        let retiring = self.handles().clone();
        launcher.install(&mut generation);
        self.count("cut_over");
        // The new generation's leases serve from now on; the old ones are
        // released once its shards have closed.
        let release = self.sessions.as_mut().and_then(Sessions::cut_over);
        let Some(old) = self.active.replace(generation) else {
            return;
        };
        // Stopped through their handles, so they close with code 1000:
        // their sessions end, and nobody resumes a replaced generation.
        let stop = async move {
            for handle in &retiring {
                handle.stop();
            }
            old.cancel.cancel();
            if let Some(release) = release {
                release.await;
            }
        };
        let clock = Arc::clone(&launcher.inner.clock);
        self.spawn(retire(
            stop,
            launcher.overlap.clone(),
            clock,
            launcher.stop.clone(),
        ));
    }

    /// Waits for the next thing to [`handle`](Self::handle). Cancel-safe.
    pub(super) async fn next(&mut self) -> Event {
        let Self {
            exits,
            preparing,
            coordinator,
            asking,
            sessions,
            ..
        } = self;
        tokio::select! {
            exit = exits.recv() => Event::Exit(exit),
            event = async { sessions.as_mut().expect("guarded").next().await },
                if sessions.is_some() => Event::Session(event),
            action = async { coordinator.as_mut().expect("guarded").next().await },
                if coordinator.is_some() => Event::Record(action),
            asked = async { asking.as_mut().expect("guarded").await },
                if asking.is_some() => Event::Asked(asked),
            connected = async { preparing.as_mut().expect("guarded").await },
                if preparing.is_some() => Event::Connected(connected),
        }
    }

    /// Acts on what [`next`](Self::next) returned.
    pub(super) fn handle(&mut self, event: Event) -> Flow {
        match event {
            Event::Exit(Some((generation, shard, exit))) => self.ended(generation, shard, exit),
            Event::Exit(None) => Flow::Break(None),
            // There is no such event without `persist`.
            #[cfg_attr(not(feature = "persist"), allow(unreachable_code))]
            Event::Session(event) => self.session(event),
            Event::Record(action) => self.act(action),
            Event::Asked(asked) => {
                self.asking = None;
                if let Some(coordinator) = &mut self.coordinator {
                    coordinator.state_mut().asked();
                }
                match asked {
                    Ok(written) => {
                        if written {
                            self.count("requested");
                        }
                        Flow::Continue(())
                    }
                    Err(refused) => cannot_reshard(refused),
                }
            }
            Event::Connected(connected) => {
                self.preparing = None;
                match connected {
                    Ok(generation) => {
                        self.replace(generation);
                        Flow::Continue(())
                    }
                    Err(refused) => cannot_reshard(refused),
                }
            }
        }
    }

    /// Shard `shard` of `generation` ended.
    fn ended(&mut self, generation: u64, shard: u32, exit: ShardExit) -> Flow {
        let current = self.current();
        match exit {
            ShardExit::Fatal(FatalReason::ShardingRequired)
                if generation >= current && self.coordinator.is_some() =>
            {
                if generation == current {
                    self.launcher.inner.health.disconnected(shard, false);
                }
                let coordinator = self.coordinator.as_mut().expect("guarded");
                let action = coordinator.state_mut().sharding_required(generation);
                self.act(action)
            }
            ShardExit::Fatal(FatalReason::ShardingRequired)
                if generation == current && self.reshards =>
            {
                self.start_next();
                Flow::Continue(())
            }
            // A shard of the running or the preparing generation.
            ShardExit::Fatal(reason) if generation >= current => {
                Flow::Break(Some(Ending::Fatal(reason)))
            }
            // Only a crash does this, except while the client stops: the
            // processing tasks may be gone before the shard sees the
            // cancellation.
            ShardExit::EventsClosed | ShardExit::Panicked
                if generation >= current && !self.launcher.stop.is_cancelled() =>
            {
                let crashed = match exit {
                    ShardExit::Panicked => "the task of its connection",
                    _ => "the task that processes its events",
                };
                Flow::Break(Some(Ending::Broken(format!(
                    "shard {shard} ended unexpectedly: {crashed} crashed (the log has the panic)"
                ))))
            }
            // Stopped because its session lease was lost: started again once
            // the lease is back.
            ShardExit::Stopped { epoch, .. } if generation == current => {
                self.launcher.announce_stopped(shard);
                self.launcher.inner.health.disconnected(shard, true);
                if let Some(sessions) = &self.sessions {
                    sessions.take_again(shard, epoch, &self.launcher);
                }
                Flow::Continue(())
            }
            // A replaced generation's shards closing.
            _ if generation != current => Flow::Continue(()),
            _ => Flow::Break(None),
        }
    }

    /// Carries out what the coordinator decided.
    fn act(&mut self, action: Action) -> Flow {
        match action {
            Action::None => {}
            Action::Ask => self.ask(),
            Action::GiveUp { generation } => {
                tracing::warn!(
                    generation,
                    "Discord requires more shards than the new generation has; giving it up"
                );
                self.give_up(generation);
            }
            Action::Discard { generation, ask } => {
                if self
                    .held
                    .as_ref()
                    .is_some_and(|held| held.number == generation)
                {
                    self.discard_held();
                }
                if ask {
                    self.ask();
                }
            }
            Action::LeftBehind { serving, now } => {
                return cannot_reshard(Refused {
                    reason: FatalReason::ShardingRequired,
                    message: format!(
                        "the bot's processes moved from shard generation {serving} to {now} \
                         without this one; restart it to join the current generation"
                    ),
                });
            }
        }
        Flow::Continue(())
    }

    fn ask(&mut self) {
        let inner = &self.launcher.inner;
        self.asking = self.coordinator.as_ref().map(|coordinator| {
            coordinator.ask(
                Arc::new(ClientRest(self.http.clone())),
                Arc::clone(&inner.clock),
                inner.settings.sharding.multiple,
                self.launcher.starts.clone(),
            )
        });
    }

    /// Gives up `generation` for every process, in the background.
    pub(super) fn give_up(&self, generation: u64) {
        if let Some(coordinator) = &self.coordinator {
            self.spawn(coordinator.give_up(generation));
        }
    }

    /// Stops this process's held part of a generation that was given up.
    pub(super) fn discard_held(&mut self) {
        if let Some(held) = self.held.take() {
            self.launcher.discard(&held, self.active.as_ref());
            self.count("aborted");
        }
        if let Some(release) = self.sessions.as_mut().and_then(Sessions::discard_held) {
            self.spawn(release);
        }
    }

    /// Starts the next generation next to the serving one, within this
    /// process, unless another old shard did.
    fn start_next(&mut self) {
        if self.preparing.is_some() {
            return;
        }
        let number = self.current() + 1;
        let old = self
            .active
            .as_ref()
            .map_or(1, |active| active.range.total());
        let (launcher, http) = (Arc::clone(&self.launcher), self.http.clone());
        let leasing = self
            .sessions
            .as_ref()
            .map(|sessions| sessions.leasing(&launcher.stop));
        self.preparing = Some(Box::pin(async move {
            launcher.prepare(http, number, old, leasing).await
        }));
    }

    /// `generation`, all of it connected, replaces the serving one.
    fn replace(&mut self, mut generation: Generation) {
        tracing::info!(
            shards = generation.range.total(),
            "every shard of the new generation is connected: cutting over"
        );
        // The new shards' sessions are the ones to save from now on. The
        // old shards stop on request, which ends their sessions: cancelled
        // ones would leave them to resume.
        if let Some(sessions) = &mut self.sessions {
            sessions.replace(&mut generation);
            for handle in &*self.handles() {
                handle.stop();
            }
        }
        self.launcher.install(&mut generation);
        if let Some(old) = self.active.replace(generation) {
            old.cancel.cancel();
        }
        let launcher = &self.launcher;
        let (overlap, stop) = (launcher.overlap.clone(), launcher.stop.clone());
        let clock = Arc::clone(&launcher.inner.clock);
        // Tracked: it ends with the window or at shutdown.
        self.spawn(async move {
            tokio::select! {
                () = clock.sleep(DEFAULT_OVERLAP_WINDOW) => {}
                () = stop.cancelled() => {}
            }
            overlap.close();
        });
    }
}

pub(super) fn cannot_reshard(refused: Refused) -> Flow {
    tracing::error!(error = %refused.message, "cannot reshard");
    Flow::Break(Some(Ending::Fatal(refused.reason)))
}
