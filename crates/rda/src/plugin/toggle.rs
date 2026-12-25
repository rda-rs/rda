//! Turning a plugin on or off per guild.
//!
//! A plugin that calls [`App::toggleable`](super::App::toggleable) can be
//! switched off in a guild without a restart: its commands and component
//! clicks then answer that the feature is turned off there, and nothing
//! else of the plugin runs for them. The switch is kept in the bot's
//! [`Store`]; change it with [`PluginToggles`], for example from a
//! settings command.
//!
//! Only interactions are gated: the plugin's event handlers run in every
//! guild (check [`PluginToggles::is_enabled`] in them where it matters),
//! and its commands stay registered with Discord. To hide a command too,
//! combine this with per-guild command updates.
//!
//! Autocomplete requests are not gated: they pass through no middleware,
//! so the plugin's autocomplete handlers still suggest choices where it
//! is off, and the command itself then answers that the feature is
//! turned off. Check [`PluginToggles::is_enabled`] in an autocomplete
//! handler that must not run (one that reads private data, say).
//!
//! The gate is a command and component middleware of the plugin's scope
//! and runs in registration order with the plugin's own middleware:
//! call [`App::toggleable`](super::App::toggleable) before
//! [`App::middleware`](super::App::middleware), so that no middleware of
//! the plugin runs where it is off.

use std::any::Any;
use std::sync::Arc;

use rda_model::id::GuildId;
use rda_store::Expect;

use crate::error::{Error, Result};
use crate::interaction::autocomplete::AutocompleteCtx;
use crate::interaction::component::ComponentCtx;
use crate::interaction::ctx::Ctx;
use crate::interaction::modal::ModalCtx;
use crate::middleware::{Middleware, Next, point};
use crate::store::Store;

/// Whether a toggleable plugin is on in guilds that never set it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Toggle {
    /// On until a guild turns it off.
    On,
    /// Off until a guild turns it on.
    Off,
}

impl Toggle {
    const fn is_on(self) -> bool {
        matches!(self, Self::On)
    }
}

/// Reads and changes which toggleable plugins are on in which guild.
/// Cheap to clone.
///
/// A plugin is named by its [`Plugin::name`](super::Plugin::name), the
/// same name [`App::name`](super::App::name) gives while it sets up.
///
/// ```
/// use rda::plugin::PluginToggles;
/// use rda::prelude::*;
/// use rda::store::Store;
///
/// /// Turns the music features on or off in this server
/// #[command(guild_only, default_permissions = MANAGE_GUILD)]
/// async fn music(ctx: Ctx, State(store): State<Store>, on: bool) -> Result {
///     let guild = ctx.guild_id()?;
///     PluginToggles::new(&store).set("music", guild, on).await?;
///     ctx.reply(if on { "Music is on." } else { "Music is off." }).await?;
///     Ok(())
/// }
/// ```
#[derive(Clone, Debug)]
pub struct PluginToggles {
    store: Store,
}

impl PluginToggles {
    /// Toggles kept in `store`.
    pub fn new(store: &Store) -> Self {
        Self {
            store: store.clone(),
        }
    }

    /// Whether `plugin` is on in `guild`: the guild's own setting, or
    /// `default` when it has none.
    ///
    /// # Errors
    ///
    /// The store's error when it cannot be read.
    pub async fn is_enabled(&self, plugin: &str, guild: GuildId, default: Toggle) -> Result<bool> {
        let key = key(plugin, guild);
        if let Some(cached) = self.store.cached(&key)
            && let Ok(value) = Arc::downcast::<Option<bool>>(cached.value)
        {
            return Ok(value.unwrap_or(default.is_on()));
        }
        let ticket = self.store.ticket();
        let entry = self.store.kv().get(&key).await?;
        let version = entry.as_ref().map(|entry| entry.version);
        let stored = entry.map(|entry| entry.value.first() == Some(&b'1'));
        self.store.remember(
            &key,
            Arc::new(stored) as Arc<dyn Any + Send + Sync>,
            version,
            ticket,
        );
        Ok(stored.unwrap_or(default.is_on()))
    }

    /// Turns `plugin` on or off in `guild`. Takes effect at once in this
    /// process; other processes sharing the store see it within the
    /// store's cache time.
    ///
    /// A `plugin` that no toggleable plugin of the client is called is saved
    /// all the same, with a warning in the log: it is most likely misspelled
    /// or missing its [`toggleable`](super::App::toggleable) call, and the
    /// switch then does nothing.
    ///
    /// # Errors
    ///
    /// The store's error when it cannot be written.
    pub async fn set(&self, plugin: &str, guild: GuildId, on: bool) -> Result<()> {
        if self.store.is_unknown_toggle(plugin) {
            tracing::warn!(
                plugin,
                "a plugin was turned on or off, but no toggleable plugin has this name; the name \
                 is what `Plugin::name` returns"
            );
        }
        let key = key(plugin, guild);
        let value = if on { b"1".to_vec() } else { b"0".to_vec() };
        let ticket = self.store.ticket();
        let version = self.store.kv().put(&key, value, None, Expect::Any).await?;
        self.store.remember(
            &key,
            Arc::new(Some(on)) as Arc<dyn Any + Send + Sync>,
            Some(version),
            ticket,
        );
        Ok(())
    }

    /// Removes `guild`'s own setting for `plugin`, so the plugin's
    /// default applies again.
    ///
    /// # Errors
    ///
    /// The store's error when it cannot be written.
    pub async fn clear(&self, plugin: &str, guild: GuildId) -> Result<()> {
        let key = key(plugin, guild);
        self.store.kv().delete(&key, Expect::Any).await?;
        self.store.forget(&key);
        Ok(())
    }
}

/// The store key of `plugin`'s switch in `guild`.
fn key(plugin: &str, guild: GuildId) -> String {
    format!("rda:plugin:{plugin}:{}", guild.get())
}

/// The middleware [`App::toggleable`](super::App::toggleable) adds to the
/// plugin's scope.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Gate {
    pub(crate) plugin: &'static str,
    pub(crate) default: Toggle,
}

impl Gate {
    /// Fails with the "turned off" user error when the plugin is off in
    /// the interaction's guild. Outside guilds the plugin always runs.
    async fn check(&self, ctx: &Ctx) -> Result<()> {
        let Ok(guild) = ctx.guild_id() else {
            return Ok(());
        };
        let store = ctx.state::<Store>().map_err(|_| {
            Error::internal(format!(
                "the toggleable plugin `{}` needs a store: give the client one with \
                 `ClientBuilder::store`",
                self.plugin
            ))
        })?;
        let toggles = PluginToggles::new(&store.0);
        if toggles.is_enabled(self.plugin, guild, self.default).await? {
            Ok(())
        } else {
            Err(Error::plugin_disabled())
        }
    }
}

impl Middleware<point::Command> for Gate {
    async fn call(&self, ctx: Ctx, next: Next<point::Command>) -> Result {
        self.check(&ctx).await?;
        next.run(ctx).await
    }
}

impl Middleware<point::Component> for Gate {
    async fn call(&self, ctx: ComponentCtx, next: Next<point::Component>) -> Result {
        self.check(&ctx).await?;
        next.run(ctx).await
    }
}

impl Middleware<point::Modal> for Gate {
    async fn call(&self, ctx: ModalCtx, next: Next<point::Modal>) -> Result {
        self.check(&ctx).await?;
        next.run(ctx).await
    }
}

impl Middleware<point::Autocomplete> for Gate {
    async fn call(&self, ctx: AutocompleteCtx, next: Next<point::Autocomplete>) -> Result {
        self.check(ctx.ctx()).await?;
        next.run(ctx).await
    }
}

#[cfg(test)]
mod tests {
    use std::any::Any;
    use std::sync::Arc;

    use rda_base::time::Wall;
    use rda_model::id::GuildId;
    use rda_rt::test::TestClock;

    use super::{PluginToggles, Toggle, key};
    use crate::store::Store;

    #[test]
    fn a_name_no_toggleable_plugin_has_is_noticed() {
        let store = || Store::memory(Arc::new(TestClock::new(Wall::from_unix_millis(0))));
        let alone = store();
        assert!(!alone.is_unknown_toggle("music"), "no client is known");
        let shared = store();
        let builder =
            crate::client::Client::builder(rda_model::secret::Token::new("test.token").unwrap())
                .store(shared.clone())
                .plugin_fn(|app| {
                    app.toggleable(Toggle::On);
                    Ok(())
                });
        builder.build().unwrap();
        assert!(shared.is_unknown_toggle("music"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_late_read_does_not_undo_a_newer_set() {
        let store = Store::memory(Arc::new(TestClock::new(Wall::from_unix_millis(
            1_800_000_000_000,
        ))));
        let toggles = PluginToggles::new(&store);
        let guild = GuildId::new(1).unwrap();
        toggles.set("music", guild, true).await.unwrap();
        store.forget(&key("music", guild));
        // A reader starts and reads `true`, then stalls before caching it.
        let ticket = store.ticket();
        let entry = store.kv().get(&key("music", guild)).await.unwrap().unwrap();
        // Meanwhile the plugin is turned off.
        toggles.set("music", guild, false).await.unwrap();
        // The stalled reader caches what it read.
        store.remember(
            &key("music", guild),
            Arc::new(Some(true)) as Arc<dyn Any + Send + Sync>,
            Some(entry.version),
            ticket,
        );
        assert!(
            !toggles
                .is_enabled("music", guild, Toggle::On)
                .await
                .unwrap()
        );
        // The backend agrees.
        let stored = store.kv().get(&key("music", guild)).await.unwrap().unwrap();
        assert_eq!(stored.value, b"0");
    }
}
