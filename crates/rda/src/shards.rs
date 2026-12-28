//! The gateway connections of a running client: how many there are, which of
//! them work, and how fast Discord answers.
//!
//! A bot in many servers splits them over several connections, its shards;
//! most bots have one. [`Client::shards`](crate::client::Client::shards)
//! and the `shards` method of the handlers' contexts list them, for a
//! `/shards` command or a status page, and `latency` is the number a
//! `/ping` command shows. The [health](crate::health) of the whole client
//! is there for monitoring.
//!
//! # Examples
//!
//! ```no_run
//! use rda::prelude::*;
//!
//! /// Shows the bot's connections
//! #[command]
//! async fn shards(ctx: Ctx) -> Result {
//!     let lines: Vec<String> = ctx
//!         .shards()
//!         .iter()
//!         .map(|shard| {
//!             let latency = match shard.latency {
//!                 Some(latency) => format!("{} ms", latency.as_millis()),
//!                 None => "not measured yet".to_owned(),
//!             };
//!             format!("{}: {}, {latency}", shard.id.number(), shard.readiness)
//!         })
//!         .collect();
//!     ctx.reply(lines.join("\n")).await?;
//!     Ok(())
//! }
//! # let _ = shards;
//! ```

use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;

use rda_gateway::shard::control::ShardHandle;
pub use rda_gateway::shard::session::ShardId;
use rda_model::id::GuildId;

use crate::health::{HealthMonitor, ShardReadiness};
use crate::interaction::ctx::States;

/// One shard of a running client: a snapshot, from
/// [`Client::shards`](crate::client::Client::shards) or a handler's context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ShardInfo {
    /// The shard's number and the total number of shards.
    pub id: ShardId,
    /// How far the shard is from serving events.
    pub readiness: ShardReadiness,
    /// The time between the shard's last heartbeat and Discord's answer.
    ///
    /// `None` until the first answer, which comes within about 41 seconds
    /// of connecting. After a disconnect the last value stays until the next
    /// answer.
    pub latency: Option<Duration>,
}

/// The running shards, among the client's shared values.
pub(crate) struct Shards {
    /// By shard number; a shard of another process has a handle that never
    /// runs. Empty while the client does not run.
    handles: Arc<Mutex<Vec<ShardHandle>>>,
    /// Set when the client is built. Weak, as the shared values must not
    /// keep parts of a stopped client alive.
    health: OnceLock<Weak<HealthMonitor>>,
}

impl Shards {
    pub(crate) fn new(handles: Arc<Mutex<Vec<ShardHandle>>>) -> Self {
        Self {
            handles,
            health: OnceLock::new(),
        }
    }

    /// Sets where the shards' readiness is read.
    pub(crate) fn watch(&self, health: &Arc<HealthMonitor>) {
        let _ = self.health.set(Arc::downgrade(health));
    }

    fn handles(&self) -> Vec<ShardHandle> {
        self.handles
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The shards this process runs, by number.
    pub(crate) fn list(&self) -> Vec<ShardInfo> {
        let Some(health) = self.health.get().and_then(Weak::upgrade) else {
            return Vec::new();
        };
        let health = health.snapshot();
        let handles = self.handles();
        let total = u32::try_from(handles.len()).unwrap_or(u32::MAX);
        let numbers = health.first_shard()..;
        numbers
            .zip(health.shards())
            .filter_map(|(number, readiness)| {
                let handle = handles.get(usize::try_from(number).ok()?)?;
                Some(ShardInfo {
                    id: ShardId::new(number, total)?,
                    readiness: *readiness,
                    latency: handle.latency(),
                })
            })
            .collect()
    }

    /// The average latency of the shards that have one.
    pub(crate) fn latency(&self) -> Option<Duration> {
        let handles = self.handles();
        let measured: Vec<Duration> = handles.iter().filter_map(ShardHandle::latency).collect();
        let count = u32::try_from(measured.len())
            .ok()
            .filter(|count| *count > 0)?;
        Some(measured.iter().sum::<Duration>() / count)
    }

    /// The latency of the shard that receives `guild`'s events; `None`
    /// when it is not measured or not known here.
    fn latency_of(&self, guild: GuildId) -> Option<Duration> {
        let handles = self.handles();
        // discord: developers/events/gateway.mdx, "Sharding Formula":
        // shard_id = (guild_id >> 22) % num_shards.
        let total = u64::try_from(handles.len())
            .ok()
            .filter(|total| *total > 0)?;
        let number = usize::try_from((guild.get() >> 22) % total).ok()?;
        handles.get(number)?.latency()
    }

    /// The latency of shard `number`, else the average.
    fn latency_at(&self, number: u32) -> Option<Duration> {
        let handles = self.handles();
        let shard = usize::try_from(number)
            .ok()
            .and_then(|index| handles.get(index));
        shard
            .and_then(ShardHandle::latency)
            .or_else(|| self.latency())
    }

    /// The latency that matters in `guild`: its shard's, else the average.
    pub(crate) fn latency_in(&self, guild: Option<GuildId>) -> Option<Duration> {
        guild
            .and_then(|guild| self.latency_of(guild))
            .or_else(|| self.latency())
    }
}

/// Completes once every shard in `states` was ready; at once without a
/// gateway.
pub(crate) async fn ready_from(states: &States) {
    let health = states
        .get::<Shards>()
        .ok()
        .and_then(|shards| shards.health.get().and_then(Weak::upgrade));
    if let Some(health) = health {
        health.serving().await;
    }
}

/// The shards in `states`; none without a gateway.
pub(crate) fn list_from(states: &States) -> Vec<ShardInfo> {
    let shards = states.get::<Shards>();
    shards.map(|shards| shards.list()).unwrap_or_default()
}

/// Whether events of direct messages reach this process: `false` when it runs
/// shards, but not the one that gets them.
// discord: developers/events/gateway.mdx, "Sharding": events without a
// guild, such as direct messages, are only sent to shard 0.
pub(crate) fn hears_direct_messages(states: &States) -> bool {
    let shards = list_from(states);
    shards.is_empty() || shards.iter().any(|shard| shard.id.number() == 0)
}

/// The latency that matters in `guild`, from `states`.
pub(crate) fn latency_from(states: &States, guild: Option<GuildId>) -> Option<Duration> {
    states.get::<Shards>().ok()?.latency_in(guild)
}

/// The latency of shard `number`, from `states`.
pub(crate) fn latency_at(states: &States, number: u32) -> Option<Duration> {
    states.get::<Shards>().ok()?.latency_at(number)
}
