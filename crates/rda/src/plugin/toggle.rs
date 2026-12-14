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
        let stored = self
            .store
            .kv()
            .get(&key)
            .await?
            .map(|entry| entry.value.first() == Some(&b'1'));
        self.store
            .remember(&key, Arc::new(stored) as Arc<dyn Any + Send + Sync>, None);
        Ok(stored.unwrap_or(default.is_on()))
    }

    /// Turns `plugin` on or off in `guild`. Takes effect at once in this
    /// process; other processes sharing the store see it within the
    /// store's cache time.
    ///
    /// # Errors
    ///
    /// The store's error when it cannot be written.
    pub async fn set(&self, plugin: &str, guild: GuildId, on: bool) -> Result<()> {
        let key = key(plugin, guild);
        let value = if on { b"1".to_vec() } else { b"0".to_vec() };
        self.store.kv().put(&key, value, None, Expect::Any).await?;
        self.store
            .remember(&key, Arc::new(Some(on)) as Arc<dyn Any + Send + Sync>, None);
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
