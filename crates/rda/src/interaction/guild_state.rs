//! [`GuildState`]: a value per guild, kept in memory.

use std::any::TypeId;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::ops::Deref;
use std::sync::{Arc, Mutex, PoisonError};

use rda_base::rt::{MaybeSend, MaybeSync};
use rda_model::id::GuildId;

use super::ctx::{Ctx, Extract, HybridExtract};
use crate::error::Result;
use crate::sync::SharedAny;

/// A value of type `T` for the guild a command is used in, kept in memory
/// for as long as the bot runs: a per-server counter, a queue, a cache of
/// your own. Take it as a handler parameter:
/// `GuildState(scores): GuildState<Scores>`.
///
/// The first use in a guild creates the value with `T::default()`; every
/// later use in the same guild, from any handler, gets the same value
/// (an `Arc<T>`), and other guilds get their own. Like [`State`], the
/// value is shared, not cloned, so change it through interior mutability:
/// atomics, a `Mutex` (do not hold a lock across an `.await`), or a
/// concurrent map.
///
/// Outside a guild (in DMs) the command fails with the user error "This
/// only works in a server."; take `Option<GuildState<T>>` to run there
/// too, with `None`. It works for prefix commands, and in HTTP mode, where
/// each process (or Worker isolate) has values of its own.
///
/// The values are not saved: they start again from `T::default()` after
/// a restart, and processes of a bot split into several do not share
/// them. Use [`GuildConfig`] for per-guild
/// settings kept in the bot's store.
///
/// # When values are dropped
///
/// A gateway bot drops every value of a guild (of every `T`) when it
/// leaves the guild: when the guild is deleted, or the bot is kicked,
/// banned or removed. The next use, after the bot was added again, starts
/// from `T::default()`. A guild that only becomes unavailable during a
/// Discord outage keeps its values, since it comes back with the same
/// state. Handlers that still hold the `Arc<T>` of a dropped value keep
/// it until they finish. Until the bot is in the guild again, handlers
/// that still run for it (its events queued before the leave, and the
/// handlers of the leave itself) get a fresh `T::default()` that is not
/// kept.
///
/// A command that a user installed to their account also runs in servers
/// the bot was never added to. The values of such a server stay for the
/// life of the process, since no leave is ever reported for it. If your
/// commands can be installed that way, keep `T` small, or keep the data in
/// the bot's store.
///
/// An HTTP-mode bot has no gateway and learns nothing about leaving a
/// guild, so there the values stay for the life of the process (or Worker
/// isolate); keep `T` small.
///
/// [`State`]: super::ctx::State
#[cfg_attr(
    all(feature = "gateway", not(target_arch = "wasm32")),
    doc = "[`GuildConfig`]: crate::config::GuildConfig"
)]
#[cfg_attr(
    not(all(feature = "gateway", not(target_arch = "wasm32"))),
    doc = "[`GuildConfig`]: crate#feature-flags"
)]
///
/// # Examples
///
/// ```no_run
/// use std::sync::atomic::{AtomicU64, Ordering};
///
/// use rda::prelude::*;
///
/// #[derive(Default)]
/// struct Rolls(AtomicU64);
///
/// /// Rolls a die and counts the rolls in this server
/// #[command]
/// async fn roll(ctx: Ctx, GuildState(rolls): GuildState<Rolls>) -> Result {
///     let total = rolls.0.fetch_add(1, Ordering::Relaxed) + 1;
///     ctx.reply(format!("Roll number {total} in this server.")).await?;
///     Ok(())
/// }
/// # let _ = roll;
/// ```
pub struct GuildState<T>(pub Arc<T>);

impl<T> GuildState<T> {
    /// The shared value.
    pub fn into_inner(self) -> Arc<T> {
        self.0
    }
}

impl<T> Clone for GuildState<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> Deref for GuildState<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: fmt::Debug> fmt::Debug for GuildState<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("GuildState").field(&self.0).finish()
    }
}

impl<T: Default + MaybeSend + MaybeSync + 'static> Extract for GuildState<T> {
    async fn extract(ctx: &Ctx) -> Result<Self> {
        let guild = ctx.guild_id()?;
        let values = ctx.state::<GuildValues>()?;
        Ok(Self(values.get_or_default::<T>(guild)))
    }
}

impl<T: Default + MaybeSend + MaybeSync + 'static> HybridExtract for GuildState<T> {}

/// The values behind every [`GuildState`] of a router, by type and guild.
#[derive(Default)]
pub(crate) struct GuildValues(Mutex<Values>);

#[derive(Default)]
struct Values {
    by_guild: HashMap<(TypeId, GuildId), Arc<SharedAny>>,
    /// Guilds the bot left. Their events that were already queued, and the
    /// handlers of the leave itself, still run after the eviction; they get
    /// a value that is not kept, so nothing is left behind for a guild that
    /// sends no more events. Cleared by the guild's next `GUILD_CREATE`.
    left: HashSet<GuildId>,
}

impl GuildValues {
    /// The `T` of `guild`, made with `T::default()` on first use.
    pub(crate) fn get_or_default<T: Default + MaybeSend + MaybeSync + 'static>(
        &self,
        guild: GuildId,
    ) -> Arc<T> {
        let mut values = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if values.left.contains(&guild) {
            return Arc::new(T::default());
        }
        let value = values
            .by_guild
            .entry((TypeId::of::<T>(), guild))
            .or_insert_with(|| Arc::new(Arc::new(T::default())));
        match value.downcast_ref::<Arc<T>>() {
            Some(value) => Arc::clone(value),
            // The key holds the type, so the entry is always an `Arc<T>`.
            None => unreachable!("a guild value is stored under its own type"),
        }
    }

    /// Drops every value of `guild`, of every type.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn evict(&self, guild: GuildId) {
        let mut values = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        values.by_guild.retain(|(_, of), _| *of != guild);
        values.left.insert(guild);
    }

    /// Keeps `guild`'s values again: the bot is (back) in the guild.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn joined(&self, guild: GuildId) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .left
            .remove(&guild);
    }
}

/// A [`Dispatch`] that drops a guild's [`GuildState`] values when the bot
/// leaves the guild, before handing each event on.
///
/// [`Dispatch`]: rda_gateway::dispatch::Dispatch
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub(crate) struct GuildStateEviction {
    pub(crate) values: crate::interaction::ctx::State<GuildValues>,
    pub(crate) inner: Arc<dyn rda_gateway::dispatch::Dispatch>,
}

#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
impl rda_gateway::dispatch::Dispatch for GuildStateEviction {
    fn try_dispatch(
        &self,
        envelope: rda_gateway::dispatch::Envelope,
    ) -> std::result::Result<(), rda_gateway::dispatch::Overflow> {
        use rda_gateway::dispatch::Payload;
        use rda_model::gateway::DispatchEvent;

        // discord: developers/events/gateway-events.mdx, "Guild Delete":
        // sent when a guild becomes unavailable in an outage (`unavailable`
        // is true; a Guild Create follows when it is back) or when the user
        // leaves or is removed from the guild (`unavailable` is not set).
        if let Payload::Event(DispatchEvent::GuildDelete(guild)) = &envelope.payload
            && guild.unavailable != Some(true)
        {
            // An event offered again after an overflow evicts again, which
            // changes nothing.
            self.values.evict(guild.id);
        }
        if let Payload::Event(DispatchEvent::GuildCreate(guild)) = &envelope.payload {
            self.values.joined(guild.id());
        }
        self.inner.try_dispatch(envelope)
    }

    fn abandon_heaviest_key(&self) -> usize {
        self.inner.abandon_heaviest_key()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    #[derive(Default)]
    struct Count(AtomicU32);

    #[test]
    fn each_guild_and_type_has_its_own_value() {
        let values = GuildValues::default();
        let (one, two) = (GuildId::new(1).unwrap(), GuildId::new(2).unwrap());
        values
            .get_or_default::<Count>(one)
            .0
            .fetch_add(3, Ordering::Relaxed);
        assert_eq!(
            values
                .get_or_default::<Count>(one)
                .0
                .load(Ordering::Relaxed),
            3
        );
        assert_eq!(
            values
                .get_or_default::<Count>(two)
                .0
                .load(Ordering::Relaxed),
            0
        );
        assert_eq!(*values.get_or_default::<String>(one), "");
        assert!(Arc::ptr_eq(
            &values.get_or_default::<Count>(two),
            &values.get_or_default::<Count>(two)
        ));
    }

    #[test]
    fn eviction_drops_only_the_guilds_values() {
        let values = GuildValues::default();
        let (one, two) = (GuildId::new(1).unwrap(), GuildId::new(2).unwrap());
        values
            .get_or_default::<Count>(one)
            .0
            .fetch_add(1, Ordering::Relaxed);
        values.get_or_default::<String>(one);
        values
            .get_or_default::<Count>(two)
            .0
            .fetch_add(2, Ordering::Relaxed);
        values.evict(one);
        let count = |guild| {
            values
                .get_or_default::<Count>(guild)
                .0
                .load(Ordering::Relaxed)
        };
        assert_eq!(count(one), 0);
        assert_eq!(count(two), 2);
    }

    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    #[test]
    fn a_left_guild_loses_its_values_and_an_outage_keeps_them() {
        use rda_base::time::Mono;
        use rda_gateway::dispatch::{Dispatch, Envelope, Overflow, Payload};
        use rda_model::gateway::DispatchEvent;

        /// Takes every event.
        struct Accept;

        impl Dispatch for Accept {
            fn try_dispatch(&self, _: Envelope) -> std::result::Result<(), Overflow> {
                Ok(())
            }
        }

        fn guild_delete(json: &str) -> Envelope {
            let guild = rda_model::json::FromJson::from_json(&mut json.as_bytes().to_vec())
                .expect("a valid unavailable guild");
            Envelope::new(
                0,
                Mono::ZERO,
                Payload::Event(DispatchEvent::GuildDelete(Box::new(guild))),
            )
        }

        let mut states = crate::interaction::ctx::States::default();
        states.insert(GuildValues::default());
        let values = states.get::<GuildValues>().unwrap();
        let eviction = GuildStateEviction {
            values: states.get::<GuildValues>().unwrap(),
            inner: Arc::new(Accept),
        };
        let guild = GuildId::new(81_384_788_765_712_384).unwrap();
        let count = || {
            values
                .get_or_default::<Count>(guild)
                .0
                .load(Ordering::Relaxed)
        };
        values
            .get_or_default::<Count>(guild)
            .0
            .fetch_add(5, Ordering::Relaxed);

        eviction
            .try_dispatch(guild_delete(
                r#"{"id": "81384788765712384", "unavailable": true}"#,
            ))
            .unwrap();
        assert_eq!(count(), 5, "an outage keeps the values");

        eviction
            .try_dispatch(guild_delete(r#"{"id": "81384788765712384"}"#))
            .unwrap();
        assert_eq!(count(), 0, "leaving the guild drops them");

        // Handlers that run after the leave get a value that is not kept.
        values
            .get_or_default::<Count>(guild)
            .0
            .fetch_add(1, Ordering::Relaxed);
        assert_eq!(count(), 0, "a left guild keeps no value");

        // Back in the guild: values are kept again.
        let create = rda_model::gateway::GuildCreate::Unavailable(
            rda_model::json::FromJson::from_json(
                &mut br#"{"id": "81384788765712384", "unavailable": true}"#.to_vec(),
            )
            .expect("a valid unavailable guild"),
        );
        eviction
            .try_dispatch(Envelope::new(
                0,
                Mono::ZERO,
                Payload::Event(DispatchEvent::GuildCreate(Box::new(create))),
            ))
            .unwrap();
        values
            .get_or_default::<Count>(guild)
            .0
            .fetch_add(1, Ordering::Relaxed);
        assert_eq!(count(), 1, "a guild joined again keeps its values");
        eviction
            .try_dispatch(guild_delete(
                r#"{"id": "81384788765712384", "unavailable": false}"#,
            ))
            .unwrap();
        assert_eq!(count(), 0, "`unavailable: false` is a removal too");
    }
}
