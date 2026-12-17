//! The bot's presence from anywhere in the process: the handle behind
//! `Client::set_presence` and the contexts' `set_presence`.

use std::sync::{Arc, Mutex, PoisonError};

use rda_gateway::shard::command::BotPresence;
use rda_gateway::shard::control::ShardHandle;
use rda_gateway::shard::outbound::GatewayCommandError;

use crate::config::ShardRange;
use crate::error::{Error, Result};
use crate::interaction::ctx::States;

/// Sends a presence to the shards this process runs. The client keeps one
/// in its shared values, so every handler context reaches the shards of
/// the running client. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Presences {
    /// The running shards' handles, by shard number; empty while the
    /// client is not running.
    shards: Arc<Mutex<Vec<ShardHandle>>>,
    /// The shards this process runs, when it runs only some of them.
    range: Option<ShardRange>,
}

impl Presences {
    pub(crate) fn new(shards: Arc<Mutex<Vec<ShardHandle>>>, range: Option<ShardRange>) -> Self {
        Self { shards, range }
    }

    /// Sends `presence` to every shard of this process; see
    /// `Client::set_presence`.
    pub(crate) async fn set(&self, presence: BotPresence) -> Result {
        let shards = self
            .shards
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if shards.is_empty() {
            return Err(GatewayCommandError::ShardStopped.into());
        }
        // Only the shards this process runs; the others belong to other
        // processes.
        let owned = |number: usize| {
            self.range.is_none_or(|range| {
                u32::try_from(number).is_ok_and(|number| range.contains(number))
            })
        };
        for (number, shard) in shards.into_iter().enumerate() {
            if owned(number) {
                shard.set_presence(presence.clone()).await?;
            }
        }
        Ok(())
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
            /// survives reconnects. Each shard sends at most one presence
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
