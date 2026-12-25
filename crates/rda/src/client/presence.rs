//! The bot's presence from anywhere in the process: the handle behind
//! `Client::set_presence` and the contexts' `set_presence`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rda_gateway::shard::command::BotPresence;
use rda_gateway::shard::control::ShardHandle;
use rda_gateway::shard::outbound::GatewayCommandError;

use crate::error::{Error, Result};
use crate::interaction::ctx::States;

/// Sends a presence to the shards this process runs, and remembers it for
/// the shards that take their place. The client keeps one in its shared
/// values, so every handler context reaches the shards of the running
/// client. Clones share everything.
#[derive(Clone)]
pub(crate) struct Presences {
    /// The running shards' handles, by shard number; empty while the
    /// client is not running. A handle of a shard another process runs is
    /// closed.
    shards: Arc<Mutex<Vec<ShardHandle>>>,
    latest: Arc<Mutex<Latest>>,
}

/// The presences set since the client started.
#[derive(Default)]
struct Latest {
    /// Counts the changes, so a new generation of shards can tell whether
    /// it missed one while it connected.
    version: u64,
    /// Set for every shard.
    all: Option<BotPresence>,
    /// Set for one shard after that, by shard number.
    by_shard: BTreeMap<usize, BotPresence>,
    /// The shard count the numbers in `by_shard` belong to.
    total: usize,
}

impl Latest {
    fn of(&self, shard: usize, total: usize) -> Option<&BotPresence> {
        let own = (total == self.total).then(|| self.by_shard.get(&shard));
        own.flatten().or(self.all.as_ref())
    }
}

impl Presences {
    pub(crate) fn new(shards: Arc<Mutex<Vec<ShardHandle>>>) -> Self {
        Self {
            shards,
            latest: Arc::default(),
        }
    }

    /// Sends `presence` to every shard of this process; see
    /// `Client::set_presence`.
    pub(crate) async fn set(&self, presence: BotPresence) -> Result {
        // Before anything is remembered: a shard must never identify with a
        // presence that Discord refuses.
        presence.payload()?;
        if self.handles().iter().all(ShardHandle::is_closed) {
            return Err(GatewayCommandError::ShardStopped.into());
        }
        {
            let mut latest = self.latest();
            latest.version += 1;
            latest.all = Some(presence.clone());
            latest.by_shard.clear();
        }
        // Read after the presence is remembered: shards that take over from
        // here on find it there.
        let mut taken = false;
        let mut failed = None;
        for shard in self.handles() {
            match shard.set_presence(presence.clone()).await {
                Ok(()) => taken = true,
                // A shard of another process, or one that is started again
                // and then identifies with the new presence.
                Err(GatewayCommandError::ShardStopped) => {}
                Err(error) => failed = failed.or(Some(error)),
            }
        }
        match failed {
            Some(error) => Err(error.into()),
            None if taken => Ok(()),
            None => Err(GatewayCommandError::ShardStopped.into()),
        }
    }

    /// Sends `presence` to shard number `shard` only; see
    /// `Client::set_shard_presence`.
    pub(crate) async fn set_shard(&self, shard: u32, presence: BotPresence) -> Result {
        presence.payload()?;
        let shards = self.handles();
        let (number, handle) = usize::try_from(shard)
            .ok()
            .and_then(|number| Some((number, shards.get(number)?)))
            .filter(|(_, handle)| !handle.is_closed())
            .ok_or(GatewayCommandError::ShardStopped)?;
        {
            let mut latest = self.latest();
            latest.version += 1;
            if latest.total != shards.len() {
                latest.total = shards.len();
                latest.by_shard.clear();
            }
            latest.by_shard.insert(number, presence.clone());
        }
        handle.set_presence(presence).await?;
        Ok(())
    }

    /// The presence set for shard number `shard` of `total` since the
    /// client started, for a shard that identifies now.
    pub(crate) fn for_shard(&self, shard: u32, total: u32) -> Option<BotPresence> {
        let (shard, total) = (usize::try_from(shard).ok()?, usize::try_from(total).ok()?);
        self.latest().of(shard, total).cloned()
    }

    /// Changes with every presence set. Read it before
    /// [`for_shard`](Self::for_shard) and give it to
    /// [`catch_up`](Self::catch_up) once the shard's handle is in place.
    pub(crate) fn version(&self) -> u64 {
        self.latest().version
    }

    /// Sends the running shards what was set after `version`, while they
    /// were connecting and their predecessors took it.
    pub(crate) async fn catch_up(&self, mut version: u64) {
        loop {
            let shards = self.handles();
            let mut missed = Vec::new();
            {
                let latest = self.latest();
                if latest.version == version {
                    return;
                }
                version = latest.version;
                for (number, shard) in shards.iter().enumerate() {
                    if let Some(presence) = latest.of(number, shards.len()) {
                        missed.push((shard, presence.clone()));
                    }
                }
            }
            for (shard, presence) in missed {
                if let Err(error) = shard.set_presence(presence).await
                    && error != GatewayCommandError::ShardStopped
                {
                    tracing::warn!(%error, "a new shard did not take the bot's presence");
                }
            }
            // Again if one was set meanwhile: it may have gone out first.
        }
    }

    /// Forgets the shards and what was set, when the client stops: its next
    /// run starts with the presence it was built with.
    pub(crate) fn clear(&self) {
        self.shards
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        let mut latest = self.latest();
        latest.version += 1;
        latest.all = None;
        latest.by_shard.clear();
    }

    fn handles(&self) -> Vec<ShardHandle> {
        self.shards
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn latest(&self) -> MutexGuard<'_, Latest> {
        self.latest.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sends `presence` through the client whose shared values `states`
    /// are: what the contexts' `set_presence` does.
    pub(crate) async fn set_in(states: &States, presence: BotPresence) -> Result {
        let presences = states.get::<Self>().map_err(|_| {
            Error::internal(
                "this context belongs to no gateway client, so it has no shards to set the \
                 presence on; let a `Client` run the handler, task or job",
            )
        })?;
        presences.set(presence).await
    }
}

/// Adds the inherent `set_presence` to a context type whose shared values
/// `$ctx.states()` gives.
macro_rules! presence {
    ($type:ty, $path:literal) => {
        impl $type {
            /// Changes the bot's presence (its status and activity) on
            /// every shard this process runs, as
            /// [`Client::set_presence`](crate::client::Client::set_presence)
            /// does: from a command, an event handler, a task or a job.
            ///
            /// Shards identify with the new presence from then on, so it
            /// survives reconnects and resharding. Each shard sends at most one presence
            /// per 15 seconds on average and keeps only the newest pending
            /// one, so calling it often is harmless: the last presence
            /// wins. Completes when the shards have taken the presence,
            /// before it is sent.
            ///
            /// In a worker of a split deployment the presence goes to the
            /// gateway processes through the event source, as for
            /// `Client::set_presence`.
            ///
            /// # Errors
            ///
            /// [`GatewayCommandError::PayloadTooLarge`](crate::client::GatewayCommandError::PayloadTooLarge)
            /// for a presence over Discord's 4096-byte limit;
            /// [`GatewayCommandError::ShardStopped`](crate::client::GatewayCommandError::ShardStopped)
            /// when the client is not running (during shutdown, or in a
            /// worker that has not yet learned the shard count); an
            /// internal error when no gateway client runs this context
            /// (an HTTP-mode endpoint, or a task runner or job worker
            /// started by hand).
            ///
            /// # Examples
            ///
            /// ```no_run
            /// use rda::client::BotPresence;
            ///
            #[doc = concat!("# async fn run(ctx: ", $path, ", open: usize) -> rda::Result {")]
            /// ctx.set_presence(BotPresence::online().watching(format!("{open} open tickets")))
            ///     .await?;
            /// # Ok(()) }
            /// ```
            pub async fn set_presence(&self, presence: BotPresence) -> Result {
                Presences::set_in(self.states(), presence).await
            }
        }
    };
}

presence!(crate::interaction::ctx::Ctx, "rda::interaction::ctx::Ctx");
presence!(crate::event::EventCtx, "rda::event::EventCtx");
presence!(crate::tasks::TaskCtx, "rda::tasks::TaskCtx");
presence!(crate::jobs::JobCtx, "rda::jobs::JobCtx");

// The fake shards come from the worker's side of a split deployment.
#[cfg(all(test, rda_worker))]
mod tests {
    use rda_base::rt::BoxFuture;
    use rda_gateway::shard::control;
    use rda_gateway::source::command::{CommandSink, ShardCommand, remote_shards};
    use rda_rt::tokio::{Cancellation, RealClock};

    use super::*;

    /// Records what the shards were sent.
    #[derive(Default)]
    struct Sent(Mutex<Vec<(u32, String)>>);

    impl Sent {
        fn take(&self) -> Vec<(u32, String)> {
            std::mem::take(&mut self.0.lock().unwrap())
        }
    }

    impl CommandSink for Sent {
        fn shard_count(&self) -> BoxFuture<'_, Option<u32>> {
            Box::pin(async { None })
        }

        fn send(&self, command: ShardCommand) -> BoxFuture<'_, Result<(), GatewayCommandError>> {
            let payload = String::from_utf8(command.payload.to_vec()).unwrap();
            let mut known = ["online", "idle", "dnd"].into_iter();
            let status = known.find(|status| payload.contains(&format!("\"{status}\"")));
            let status = status.unwrap().to_owned();
            self.0.lock().unwrap().push((command.shard, status));
            Box::pin(async { Ok(()) })
        }
    }

    /// Handles of `total` running shards, those in `stopped` replaced by
    /// ones whose shard does not run here.
    fn shards(sent: &Arc<Sent>, total: u32, stopped: &[usize]) -> Vec<ShardHandle> {
        let sink = Arc::clone(sent) as Arc<dyn CommandSink>;
        let clock = Arc::new(RealClock::new());
        let (mut handles, run) = remote_shards(total, sink, clock, Cancellation::new());
        tokio::spawn(run);
        for &number in stopped {
            handles[number] = control::channel().0;
        }
        handles
    }

    fn sent(pairs: &[(u32, &str)]) -> Vec<(u32, String)> {
        let pairs = pairs.iter();
        pairs
            .map(|(shard, to)| (*shard, (*to).to_owned()))
            .collect()
    }

    #[tokio::test]
    async fn shards_that_do_not_run_here_are_passed_over() {
        let log = Arc::new(Sent::default());
        let presences = Presences::new(Arc::new(Mutex::new(shards(&log, 4, &[0, 1]))));
        presences.set(BotPresence::idle()).await.unwrap();
        assert_eq!(log.take(), sent(&[(2, "idle"), (3, "idle")]));

        assert!(presences.set_shard(0, BotPresence::dnd()).await.is_err());
        assert!(presences.set_shard(4, BotPresence::dnd()).await.is_err());
        presences.set_shard(3, BotPresence::dnd()).await.unwrap();
        assert_eq!(log.take(), sent(&[(3, "dnd")]));

        let nobody = Presences::new(Arc::new(Mutex::new(shards(&log, 2, &[0, 1]))));
        assert!(nobody.set(BotPresence::idle()).await.is_err());
        assert_eq!(nobody.for_shard(0, 2), None, "nothing took it");
    }

    #[tokio::test]
    async fn new_shards_get_what_was_set() {
        let log = Arc::new(Sent::default());
        let running = Arc::new(Mutex::new(shards(&log, 2, &[])));
        let presences = Presences::new(Arc::clone(&running));
        presences.set(BotPresence::idle()).await.unwrap();
        presences.set_shard(1, BotPresence::dnd()).await.unwrap();
        assert_eq!(presences.for_shard(0, 2), Some(BotPresence::idle()));
        assert_eq!(presences.for_shard(1, 2), Some(BotPresence::dnd()));
        // Shard 1 of three serves other guilds.
        assert_eq!(presences.for_shard(1, 3), Some(BotPresence::idle()));

        // Three shards connect; one more presence is set before they serve.
        let version = presences.version();
        presences.set(BotPresence::online()).await.unwrap();
        log.take();
        *running.lock().unwrap() = shards(&log, 3, &[]);
        presences.catch_up(version).await;
        let online = sent(&[(0, "online"), (1, "online"), (2, "online")]);
        assert_eq!(log.take(), online);
        presences.catch_up(presences.version()).await;
        assert!(log.take().is_empty(), "nothing was missed");

        presences.clear();
        assert_eq!(presences.for_shard(0, 3), None);
        assert!(presences.set(BotPresence::idle()).await.is_err());
    }
}
