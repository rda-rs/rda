//! [`GuildState`]: a value per guild, kept in memory.

use std::any::TypeId;
use std::collections::HashMap;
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
/// settings kept in the bot's store. A value stays until the bot stops,
/// also after the bot left its guild, so keep `T` small.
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
pub(crate) struct GuildValues(Mutex<HashMap<(TypeId, GuildId), Arc<SharedAny>>>);

impl GuildValues {
    /// The `T` of `guild`, made with `T::default()` on first use.
    fn get_or_default<T: Default + MaybeSend + MaybeSync + 'static>(
        &self,
        guild: GuildId,
    ) -> Arc<T> {
        let mut values = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let value = values
            .entry((TypeId::of::<T>(), guild))
            .or_insert_with(|| Arc::new(Arc::new(T::default())));
        match value.downcast_ref::<Arc<T>>() {
            Some(value) => Arc::clone(value),
            // The key holds the type, so the entry is always an `Arc<T>`.
            None => unreachable!("a guild value is stored under its own type"),
        }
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
}
