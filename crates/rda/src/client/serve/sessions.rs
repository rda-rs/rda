//! The persisted sessions of the running shards: their leases, and those of
//! the generation that follows.

use std::sync::Arc;

use rda_base::metrics::{GATEWAY_SESSION_LEASE_LOST_TOTAL, MetricsSink as _};
use rda_base::rt::BoxFuture;
use rda_gateway::shard::task::ShardOptions;
use rda_rt::tokio::Cancellation;
use tokio::sync::mpsc;

use super::super::reshard::{Generation, Launcher, Leasing, lease_lost, leasing};
use super::shards::{Flow, Shards, cannot_reshard};
use crate::config::ShardRange;
use crate::persist::{LostLease, Persister, Started};

/// What happened to the leases; see [`Sessions::next`].
pub(super) enum SessionEvent {
    /// The leases of the next generation's part are taken, unless the
    /// client stopped first.
    Taken(Option<Started>),
    /// A lease was given up.
    Lost(LostLease),
    /// The lease of a shard that stopped without it is back.
    Back {
        generation: u64,
        shard: u32,
        epoch: u64,
    },
}

/// The sessions of a client that keeps them across restarts.
pub(super) struct Sessions {
    persister: Arc<Persister>,
    /// Those of the serving shards.
    serving: Started,
    /// The leases being taken for this process's part of a new generation.
    taking: Option<BoxFuture<'static, Option<Started>>>,
    /// Those of the held part of a new generation.
    held: Option<Started>,
    /// Leases the persister gave up, of any shard generation.
    lost: mpsc::UnboundedReceiver<LostLease>,
    losses: mpsc::UnboundedSender<LostLease>,
    /// Shards whose lease was taken again, to start anew.
    back: mpsc::UnboundedReceiver<(u64, u32, u64)>,
    returns: mpsc::UnboundedSender<(u64, u32, u64)>,
}

impl Sessions {
    /// Takes the leases of `range` and reads the saved sessions. `None`
    /// when `signal` came first: nothing has started yet.
    pub(super) async fn start(
        persister: Arc<Persister>,
        range: ShardRange,
        generation: u64,
        signal: impl Future<Output = ()>,
        cancel: &Cancellation,
    ) -> Option<Self> {
        let (losses, lost) = mpsc::unbounded_channel();
        let (returns, back) = mpsc::unbounded_channel();
        let starting =
            Arc::clone(&persister).start(range, generation, true, losses.clone(), cancel.clone());
        let mut starting = std::pin::pin!(starting);
        let started = tokio::select! {
            started = &mut starting => started,
            () = signal => {
                // It gives up the leases it has taken, so the next process
                // does not wait for them to expire.
                cancel.cancel();
                if let Some(started) = starting.await {
                    persister.finish(started, false).await;
                }
                None
            }
        };
        Some(Self {
            persister,
            serving: started?,
            taking: None,
            held: None,
            lost,
            losses,
            back,
            returns,
        })
    }

    /// For a client that reshards on its own; see
    /// [`Started::continue_generation`].
    pub(super) fn continue_generation(&self) -> u64 {
        self.serving.continue_generation()
    }

    /// How many shards resume a session.
    pub(super) fn resuming(&self) -> usize {
        self.serving.resume.iter().flatten().count()
    }

    /// Gives shard `shard` its session to resume, and a place to leave it.
    pub(super) fn configure(&mut self, shard: u32, options: &mut ShardOptions) {
        let index = self.serving.index(shard);
        options.resume = self.serving.resume[index].take();
        options.park = Some(self.serving.parks[index].clone());
    }

    /// Cancel-safe.
    pub(super) async fn next(&mut self) -> SessionEvent {
        let Self {
            taking, lost, back, ..
        } = self;
        // This holds a sender of both channels, so neither ends.
        tokio::select! {
            taken = async { taking.as_mut().expect("guarded").await },
                if taking.is_some() => SessionEvent::Taken(taken),
            Some(gone) = lost.recv() => SessionEvent::Lost(gone),
            Some((generation, shard, epoch)) = back.recv() => {
                SessionEvent::Back { generation, shard, epoch }
            }
        }
    }

    /// Takes the leases of `part` of `generation`, unless some are being
    /// taken.
    pub(super) fn take(&mut self, part: ShardRange, generation: u64, cancel: &Cancellation) {
        if self.taking.is_none() {
            let persister = Arc::clone(&self.persister);
            let losses = self.losses.clone();
            self.taking = Some(Box::pin(persister.start(
                part,
                generation,
                false,
                losses,
                cancel.clone(),
            )));
        }
    }

    /// Takes the lease of a stopped serving shard again.
    pub(super) fn take_again(&self, shard: u32, epoch: u64, launcher: &Launcher) {
        self.persister.reacquire_later(
            &self.serving,
            shard,
            epoch,
            &launcher.stop,
            &launcher.tracker,
            self.returns.clone(),
        );
    }

    /// The leases for a new generation in this process.
    pub(super) fn leasing(&self, cancel: &Cancellation) -> Leasing {
        leasing(&self.persister, &self.serving, cancel)
    }

    /// `generation`, started with [`leasing`](Self::leasing), serves now.
    pub(super) fn replace(&mut self, generation: &mut Generation) {
        let parks = std::mem::take(&mut generation.parks);
        self.serving
            .cut_over(generation.number, generation.range, parks);
    }

    /// The held part serves now. Returns what releases the old leases.
    pub(super) fn cut_over(&mut self) -> Option<BoxFuture<'static, ()>> {
        let new = self.held.take()?;
        let old = std::mem::replace(&mut self.serving, new);
        Some(self.release(old))
    }

    /// The held part was stopped. Returns what releases its leases.
    pub(super) fn discard_held(&mut self) -> Option<BoxFuture<'static, ()>> {
        let held = self.held.take()?;
        Some(self.release(held))
    }

    fn release(&self, started: Started) -> BoxFuture<'static, ()> {
        let persister = Arc::clone(&self.persister);
        Box::pin(async move { persister.finish(started, false).await })
    }

    /// Ends what still runs, before the client waits for its tasks.
    pub(super) fn stop(&mut self) {
        self.taking = None;
    }

    /// Saves the sessions when `save` is set, and gives up the leases. The
    /// part of a generation being prepared is saved too: if it takes over
    /// while this process is down, the next start resumes it.
    pub(super) async fn finish(self, save: bool) {
        self.persister.finish(self.serving, save).await;
        if let Some(held) = self.held {
            self.persister.finish(held, save).await;
        }
    }
}

impl Shards {
    /// Acts on what happened to the leases.
    pub(super) fn session(&mut self, event: SessionEvent) -> Flow {
        match event {
            SessionEvent::Taken(taken) => {
                if let Some(sessions) = &mut self.sessions {
                    sessions.taking = None;
                }
                if let Some(taken) = taken {
                    self.launch_leased(taken);
                }
            }
            SessionEvent::Lost(gone) => return self.lease_gone(&gone),
            SessionEvent::Back {
                generation,
                shard,
                epoch,
            } => self.bring_back(generation, shard, epoch),
        }
        Flow::Continue(())
    }

    /// Starts the part of the next generation whose leases are `taken`.
    fn launch_leased(&mut self, taken: Started) {
        let (number, part) = (taken.generation(), taken.range());
        // One may have been lost while the others were taken: then all are
        // taken again.
        let complete = part.shards().all(|shard| taken.holds(shard));
        let wanted = self
            .coordinator
            .as_ref()
            .and_then(|coordinator| coordinator.state().wanted());
        if self.held.is_some() || !complete || wanted != Some((number, part.total())) {
            // Given up or replaced while the leases were taken.
            if let Some(sessions) = &self.sessions {
                self.spawn(sessions.release(taken));
            }
            return;
        }
        let parks = taken.parks.clone();
        self.launch_part(number, part, &mut |shard, options| {
            options.park = Some(parks[(shard - part.start()) as usize].clone());
        });
        if let Some(sessions) = &mut self.sessions {
            sessions.held = Some(taken);
        }
    }

    /// The shard of a lost lease stops, before another process runs it.
    fn lease_gone(&mut self, gone: &LostLease) -> Flow {
        self.launcher.inner.metrics.registry.increment(
            GATEWAY_SESSION_LEASE_LOST_TOTAL,
            &[&gone.shard.to_string(), gone.reason],
        );
        // The shards of both generations rely on it.
        if self.preparing.is_some() {
            return cannot_reshard(lease_lost(gone.shard));
        }
        // A shard of the generation being prepared: without it this
        // process's part cannot take over, even if it was reported ready
        // already. The part is given up as a whole; if the generation goes
        // on, the part starts again with new leases. A loss of leases given
        // back since says nothing about the ones held now.
        let held = self.sessions.as_ref().and_then(|it| it.held.as_ref());
        if held.is_some_and(|held| held.generation() == gone.generation && !held.holds(gone.shard))
        {
            tracing::warn!(
                generation = gone.generation,
                shard = gone.shard,
                "lost the session lease of a new shard; giving the new shard generation up"
            );
            self.discard_held();
            self.give_up(gone.generation);
            return Flow::Continue(());
        }
        // A replaced generation's shards are closing anyway. A shard that
        // already stopped is started again only while the lease is held
        // (checked then).
        if gone.generation == self.current()
            && let Some(handle) = self.handles().get(gone.shard as usize)
        {
            handle.stop();
        }
        Flow::Continue(())
    }

    /// Starts serving shard `shard` again, now that its lease is back.
    fn bring_back(&mut self, number: u64, shard: u32, epoch: u64) {
        let (Some(sessions), Some(active)) = (&self.sessions, &self.active) else {
            return;
        };
        if active.number != number || sessions.serving.generation() != number {
            return;
        }
        if !sessions.serving.holds(shard) {
            // Lost again before the shard started.
            sessions.take_again(shard, epoch, &self.launcher);
            return;
        }
        let park = sessions.serving.parks[sessions.serving.index(shard)].clone();
        let presence = self.launcher.inner.presences.version();
        let filter = Arc::new(self.launcher.overlap.generation());
        let handle = self
            .launcher
            .relaunch(active, shard, filter, &mut |_, options| {
                options.park = Some(park.clone());
                // Above the stopped shard's epochs, so the cache does not
                // take the new session's events for repeats.
                options.epoch_base = epoch;
            });
        if let Some(slot) = self.handles().get_mut(shard as usize) {
            *slot = handle;
        }
        self.launcher.catch_up_presence(presence);
    }
}
