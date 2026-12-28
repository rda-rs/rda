//! What a bot offers, for its help.

#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
use std::any::TypeId;
use std::fmt;
use std::sync::{Arc, PoisonError};

use rda_model::command::CommandSpec;
use rda_model::id::GuildId;

use super::super::command::Command;
use super::Home;

/// The definitions of a router's commands, kept in its states so that
/// handlers (the built-in `/help`) can list them. Updated as commands are
/// registered and translated.
#[derive(Default)]
pub(crate) struct Catalog {
    listed: std::sync::RwLock<Vec<Listed>>,
    /// The plugin of each plugin scope, by the scope's index.
    pub(super) plugins: std::sync::RwLock<Vec<ListedPlugin>>,
    /// The definitions once the bot runs, when no more are added.
    own: std::sync::OnceLock<Vec<CommandSpec>>,
    /// The subcommands added to groups from elsewhere.
    pub(super) extensions: std::sync::RwLock<crate::interaction::extend::Extensions>,
}

/// What the catalog knows of a plugin scope.
#[derive(Clone, Copy, Debug)]
pub(super) struct ListedPlugin {
    /// The plugin's name; `None` for a scope that is no plugin's.
    pub(super) name: Option<&'static str>,
    /// The type of the plugin.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(super) type_id: Option<TypeId>,
    /// The scope it was opened in.
    pub(super) parent: Option<usize>,
    /// Whether it is on in servers that never set it; `None` when it cannot
    /// be switched off.
    pub(super) toggle: Option<bool>,
}

impl fmt::Debug for Catalog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Catalog").field(&self.specs(None)).finish()
    }
}

/// One registered command in the [`Catalog`]: its definition and the
/// command itself, asked which of its paths are hidden from help or
/// limited to the owners.
#[derive(Clone)]
pub(crate) struct Listed {
    /// The definition, translations included.
    pub(crate) spec: CommandSpec,
    pub(crate) command: Arc<dyn Command>,
    /// The plugin scope it was registered in.
    pub(crate) scope: Option<usize>,
    /// The subcommands added from elsewhere, with the plugin scope that
    /// added each.
    pub(crate) extensions: Vec<(String, Option<usize>)>,
    /// The servers it belongs to; `None` for one that is everywhere.
    pub(crate) home: Option<Arc<Home>>,
}

impl Listed {
    /// The entry of `command`, with its current definition.
    pub(crate) fn new(command: Arc<dyn Command>, scope: Option<usize>) -> Self {
        Self {
            spec: command.spec(),
            command,
            scope,
            extensions: Vec::new(),
            home: None,
        }
    }

    /// The plugin scope of the subcommand at `path` below the command.
    pub(crate) fn scope_at(&self, path: &[&str]) -> Option<usize> {
        path.first()
            .and_then(|name| self.extensions.iter().find(|(added, _)| added == name))
            .map_or(self.scope, |(_, scope)| *scope)
    }
}

impl Catalog {
    /// A copy of the definitions to register with Discord globally, or in
    /// `guild` (those that belong to it included); prefix-only commands are
    /// left out.
    pub(crate) fn specs(&self, guild: Option<GuildId>) -> Vec<CommandSpec> {
        let here = |listed: &Listed| match &listed.home {
            Some(home) => home.contains(guild),
            None => true,
        };
        self.read()
            .iter()
            .filter(|listed| !listed.command.is_prefix_only() && here(listed))
            .map(|listed| listed.spec.clone())
            .collect()
    }

    /// The definitions registered with Discord, those of
    /// certain servers included, for a handler: by then all are there.
    pub(crate) fn own(&self) -> &[CommandSpec] {
        self.own.get_or_init(|| {
            let listed = self.read();
            let shown = listed
                .iter()
                .filter(|listed| !listed.command.is_prefix_only());
            shown.map(|listed| listed.spec.clone()).collect()
        })
    }

    /// A copy of the entries.
    pub(crate) fn listed(&self) -> Vec<Listed> {
        self.read().clone()
    }

    /// The plugins of `scope` and the scopes around it, the innermost first.
    fn plugins_of(&self, scope: usize) -> Vec<ListedPlugin> {
        let plugins = self.plugins.read().unwrap_or_else(PoisonError::into_inner);
        std::iter::successors(plugins.get(scope), |plugin| plugins.get(plugin.parent?))
            .copied()
            .collect()
    }

    /// The name of the plugin of `scope`.
    pub(crate) fn plugin(&self, scope: usize) -> Option<&'static str> {
        self.plugins_of(scope).iter().find_map(|plugin| plugin.name)
    }

    /// The plugins around `scope` that servers can switch off, each with
    /// whether it is on by default.
    pub(crate) fn toggles(&self, scope: usize) -> Vec<(&'static str, bool)> {
        let plugins = self.plugins_of(scope).into_iter();
        plugins
            .filter_map(|plugin| Some((plugin.name?, plugin.toggle?)))
            .collect()
    }

    /// Every plugin that can be switched off, each with whether it is on by
    /// default.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn all_toggles(&self) -> Vec<(&'static str, bool)> {
        let plugins = self.plugins.read().unwrap_or_else(PoisonError::into_inner);
        plugins
            .iter()
            .filter_map(|plugin| Some((plugin.name?, plugin.toggle?)))
            .collect()
    }

    /// The subcommand `name` added to the slash group `group` from elsewhere.
    pub(crate) fn extension(&self, group: &str, name: &str) -> Option<Arc<dyn Command>> {
        let extensions = self
            .extensions
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        extensions.get(group, name)
    }

    /// The [`toggles`](Self::toggles) of the plugin of type `plugin`; `None`
    /// when it was not added.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn toggles_of(&self, plugin: TypeId) -> Option<Vec<(&'static str, bool)>> {
        let scope = self
            .plugins
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .position(|listed| listed.type_id == Some(plugin))?;
        Some(self.toggles(scope))
    }

    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(super) fn change_plugin(&self, scope: usize, change: impl FnOnce(&mut ListedPlugin)) {
        let mut plugins = self.plugins.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(plugin) = plugins.get_mut(scope) {
            change(plugin);
        }
    }

    pub(super) fn read(&self) -> std::sync::RwLockReadGuard<'_, Vec<Listed>> {
        self.listed.read().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn write(&self) -> std::sync::RwLockWriteGuard<'_, Vec<Listed>> {
        self.listed.write().unwrap_or_else(PoisonError::into_inner)
    }
}
