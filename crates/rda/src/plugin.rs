//! Plugins: a feature packaged as one value that registers its commands,
//! components, event handlers, middleware and state on the client.
//!
//! A plugin is any type that implements [`Plugin`]. Its
//! [`build`](Plugin::build) gets an [`App`], which has the registration
//! methods of [`ClientBuilder`], as `&mut self` chains; what belongs to the
//! whole bot (its token, cache policy, shards) is only on the builder. Add a
//! plugin with [`ClientBuilder::plugin`], or a closure taking `&mut App`
//! with [`ClientBuilder::plugin_fn`]:
//!
//! ```
//! use rda::prelude::*;
//!
//! /// Shows your rank
//! #[command]
//! async fn rank(ctx: Ctx, State(leveling): State<Leveling>) -> Result {
//!     ctx.reply(format!("You earn {} XP per message.", leveling.xp_per_message))
//!         .await?;
//!     Ok(())
//! }
//!
//! pub struct Leveling {
//!     pub xp_per_message: u32,
//! }
//!
//! impl Plugin for Leveling {
//!     fn build(self, app: &mut App) -> Result {
//!         app.state(self).commands(rank);
//!         Ok(())
//!     }
//! }
//!
//! let client = Client::builder(Token::new("token").unwrap())
//!     .plugin(Leveling { xp_per_message: 5 })
//!     // A closure is a plugin too.
//!     .plugin_fn(|app: &mut App| {
//!         app.listen::<GuildMemberAdd>();
//!         Ok(())
//!     })
//!     .build()
//!     .expect("a valid setup");
//! assert_eq!(client.commands().len(), 1);
//! ```
//!
//! # Setup order
//!
//! A plugin's `build` runs at once, inside [`ClientBuilder::plugin`], so
//! plugins set up in the order they are added, and what they register
//! (middleware in particular) keeps that order. Problems are collected and
//! reported together by [`ClientBuilder::build`]: a plugin whose `build`
//! fails, two plugins with the same [name](Plugin::name), and one that needs
//! what the bot does not have: another plugin
//! ([`App::depends_on`]), a store ([`App::requires_store`]), a state
//! ([`App::requires_state`]) or something in the cache
#![cfg_attr(feature = "cache", doc = "([`App::requires_cache`]).")]
#![cfg_attr(not(feature = "cache"), doc = "(`App::requires_cache`).")]
//! When two parts of the bot register the same name (a command, custom ID
//! prefix, job, flow or persistent View), the message names both plugins.
//!
//! # What belongs to the plugin
//!
//! | Registered with | Applies to |
//! |---|---|
//! | [`App::on_error`]; [`App::on_event_error`]; [`App::middleware`]; [`App::toggleable`] | what this plugin and the plugins it adds register, and the Views and flows opened from there |
//! | [`App::middleware`] of the point `Interaction` | every interaction of the bot |
//! | [`App::state`], [`App::jobs`] | the whole bot: one value per type, one name per job |
//! | [`App::tasks`] | the whole bot; a taken name gets the plugin's in front, and the registry's `on_error` stays with its tasks |
//! | [`App::on`], [`App::on_stopped`] | the whole bot, also where the plugin is off; use [`App::on_enabled`] for the first |
//!
//! Component middleware does not run around the clicks of in-memory Views,
//! here as everywhere.
//!
//! # Working together
//!
//! Plugins that share something need not know each other: collect parts in
//! one value with [`App::update_state`], add a plugin that others may have
//! added already with [`App::ensure`], and put a subcommand into a group of
//! the bot with [`App::extend_group`].
//!
//! # Lifecycle
//!
//! There are no setup or teardown hooks besides `build`. A plugin that
//! needs to act when the bot is connected listens to
//! [`Ready`](crate::event::Ready) with [`App::on`], like any other handler.
//!
//! # Toggleable plugins
//!
//! [`App::toggleable`] lets each guild turn a plugin off (or on) at run
//! time, kept in the bot's [`Store`](crate::store::Store) and changed
//! with [`PluginToggles`]. While it is off in a guild, the plugin's
//! commands, component clicks and modal submissions there answer "This
//! feature is turned off in this server." and do not run, and its
//! commands get no autocomplete suggestions. Of its event handlers, those
//! added with [`App::on_enabled`] do not run there; the others do, and its
//! commands stay registered with Discord. Plugins cannot be unloaded
//! at run time; this is how a feature is switched off without a restart.
//! [`PluginToggles::set_everywhere`] switches one off for the whole bot.
//!
//! # Without a gateway connection
//!
//! A bot that gets its interactions over HTTP adds plugins with
//! `HttpBotBuilder::plugin`; a plugin crate that is meant for such bots too
//! needs only the `framework` feature of `rda`. The methods of [`App`] for
//! what needs a connection or a running process (events, intents, tasks,
//! jobs, Views, flows, saved guild settings) come with the `gateway`
//! feature. When a bot over HTTP is built with that feature, they can be
//! called, but its event handlers and tasks never run, which `build` warns
//! about.
//!
//! # Ready-made plugins
//!
//! [`ReactionRoles`] hands out roles for reactions on messages.
//!
//! [`ClientBuilder`]: crate::client::ClientBuilder
//! [`ClientBuilder::plugin`]: crate::client::ClientBuilder::plugin
//! [`ClientBuilder::plugin_fn`]: crate::client::ClientBuilder::plugin_fn
//! [`ClientBuilder::build`]: crate::client::ClientBuilder::build
//! [`ReactionRoles`]: reaction_roles::ReactionRoles

// The docs also name what only a bot with a gateway has.
#![cfg_attr(
    not(all(feature = "gateway", not(target_arch = "wasm32"))),
    allow(rustdoc::broken_intra_doc_links)
)]

#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
mod reaction_roles;
pub(crate) mod toggle;

use std::any::TypeId;

use rda_base::rt::{MaybeSend, MaybeSync};
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
use rda_model::gateway::Intents;
use rda_model::id::GuildId;

use crate::error::Result;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
use crate::event::{Event, EventCtx, EventFn};
use crate::interaction::ctx::States;
use crate::interaction::router::{Catalog, ErrorHandler, Router};
use crate::middleware::{Invocation, Middleware, point};
use crate::setup::{IntoCommands, IntoComponents, IntoModals, Registration};

#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub use reaction_roles::{ReactionRoleMode, ReactionRoles};
pub(crate) use toggle::Gate;
pub use toggle::{PluginToggles, Toggle, ToggleablePlugin};

/// A feature that registers itself on a client: commands, components,
/// modals, event handlers, middleware, shared state and intents.
///
/// Implement it for a type that holds the plugin's settings, and register
/// everything in [`build`](Self::build). Add a plugin with
/// [`ClientBuilder::plugin`]; see the [module](self) for an example and the
/// setup order. For small setups that need no type, give a closure
/// `FnOnce(&mut App) -> Result` to [`ClientBuilder::plugin_fn`] instead.
///
/// The trait has no async methods: `build` only registers things. Work
/// that needs the connection belongs in an event handler, such as one for
/// [`Ready`](crate::event::Ready).
///
/// [`ClientBuilder::plugin`]: crate::client::ClientBuilder::plugin
/// [`ClientBuilder::plugin_fn`]: crate::client::ClientBuilder::plugin_fn
pub trait Plugin: MaybeSend + 'static {
    /// The plugin's name, used in [`BuildError`](crate::client::BuildError)
    /// messages and to find a plugin added twice. Defaults to the type's
    /// path, such as `my_bot::leveling::Leveling`.
    ///
    /// Two plugins with the same name are a build error, so override it
    /// only with a name that is unique among the bot's plugins. Do override
    /// it for a [toggleable](App::toggleable) plugin: the guilds' choices
    /// are stored under the name, and a type's path changes when it is
    /// renamed or moved. (Closures
    /// added with [`ClientBuilder::plugin_fn`] are exempt from this check:
    /// their name is the enclosing function's, which several closures can
    /// share.)
    ///
    /// [`ClientBuilder::plugin_fn`]: crate::client::ClientBuilder::plugin_fn
    fn name(&self) -> &'static str {
        core::any::type_name::<Self>()
    }

    /// Registers the plugin's parts on `app`. Called once, when the plugin
    /// is added with [`ClientBuilder::plugin`].
    ///
    /// # Errors
    ///
    /// Return an error when the plugin cannot set up, for example because
    /// its settings are invalid. [`ClientBuilder::build`] then fails with a
    /// [`BuildError`](crate::client::BuildError) naming the plugin and
    /// quoting the error.
    ///
    /// [`ClientBuilder::plugin`]: crate::client::ClientBuilder::plugin
    /// [`ClientBuilder::build`]: crate::client::ClientBuilder::build
    fn build(self, app: &mut App<'_>) -> Result;
}

/// What the client keeps about one added plugin, for the checks of
/// [`ClientBuilder::build`].
pub(crate) struct PluginRecord {
    name: &'static str,
    closure: bool,
    type_id: TypeId,
    /// The plugin types this one depends on, with their names.
    needs: Vec<(TypeId, &'static str)>,
    /// Whether it needs the client to have a store.
    needs_store: bool,
    /// The types of state it needs, with their names.
    needs_states: Vec<(TypeId, &'static str)>,
    /// What it needs the cache to keep.
    #[cfg(feature = "cache")]
    needs_cache: Vec<(&'static str, KeepsFn)>,
    /// Whether servers can switch it off.
    toggleable: bool,
    /// The plugin that added it with [`App::ensure`].
    ensured_by: Option<&'static str>,
    /// The error its `build` returned.
    failure: Option<String>,
}

/// Whether a cache policy keeps what a plugin needs.
#[cfg(feature = "cache")]
type KeepsFn = Box<dyn Fn(&rda_cache::CachePolicy) -> bool + Send + Sync>;

impl PluginRecord {
    fn new<P: 'static>(name: &'static str, closure: bool) -> Self {
        Self {
            name,
            closure,
            type_id: TypeId::of::<P>(),
            needs: Vec::new(),
            needs_store: false,
            needs_states: Vec::new(),
            #[cfg(feature = "cache")]
            needs_cache: Vec::new(),
            toggleable: false,
            ensured_by: None,
            failure: None,
        }
    }
}

/// What the bot has, for the checks of its plugins.
pub(crate) struct Given {
    pub(crate) states: States,
    /// The cache policy; `None` without a cache.
    #[cfg(feature = "cache")]
    pub(crate) cache: Option<rda_cache::CachePolicy>,
}

/// Provides the bot's [`PluginToggles`] to its handlers when it has a store.
pub(crate) fn provide_toggles(router: Router) -> Router {
    let states = router.states();
    match (states.get::<crate::store::Store>(), states.get::<Catalog>()) {
        (Ok(store), Ok(catalog)) if states.get::<PluginToggles>().is_err() => {
            router.state(PluginToggles::of_bot(&store, catalog.0))
        }
        _ => router,
    }
}

/// Adds `plugin` to `builder`: records it and runs its `build`.
pub(crate) fn add<P: Plugin>(setup: &mut Registration, plugin: P) {
    let record = PluginRecord::new::<P>(plugin.name(), false);
    set_up(setup, record, |app| plugin.build(app));
}

/// Adds the closure plugin `build` to `builder`: records it, named after
/// the closure's type (the enclosing function's path), and runs it.
pub(crate) fn add_fn<F>(setup: &mut Registration, build: F)
where
    F: FnOnce(&mut App<'_>) -> Result + 'static,
{
    let record = PluginRecord::new::<F>(core::any::type_name::<F>(), true);
    set_up(setup, record, build);
}

/// Records the plugin `record` and runs its `build` in its own scope.
fn set_up(
    setup: &mut Registration,
    record: PluginRecord,
    build: impl FnOnce(&mut App<'_>) -> Result,
) {
    let index = setup.plugins.len();
    let (name, type_id) = (record.name, record.type_id);
    setup.plugins.push(record);
    // Everything the plugin registers belongs to its scope, inside the
    // scope of the plugin that added it, if any.
    let (outer, scope) = setup.router_mut().open_scope();
    setup.router_mut().name_plugin(scope, name, type_id);
    let mut app = App {
        setup: &mut *setup,
        index,
        scope,
    };
    let built = build(&mut app);
    setup.router_mut().close_scope(outer);
    if let Err(error) = built {
        setup.plugins[index].failure = Some(error.to_string());
    }
}

/// Adds a sentence to `problems` for each failed plugin, duplicate name
/// and missing need, in the order the plugins were added.
pub(crate) fn check(plugins: &[PluginRecord], given: &Given, problems: &mut Vec<String>) {
    let has_store = given.states.contains(TypeId::of::<crate::store::Store>());
    for (index, plugin) in plugins.iter().enumerate() {
        if let Some(failure) = &plugin.failure {
            problems.push(format!(
                "the plugin `{}` failed to set up: {failure}",
                plugin.name
            ));
        }
        let first = plugins
            .iter()
            .position(|other| !other.closure && other.name == plugin.name)
            .filter(|first| !plugin.closure && *first < index);
        let ensured = first
            .map(|first| &plugins[first])
            .filter(|first| first.type_id == plugin.type_id)
            .and_then(|first| first.ensured_by);
        if let Some(by) = ensured {
            problems.push(format!(
                "the plugin `{}` is added after the plugin `{by}` had added it with \
                 `App::ensure`; add it before `{by}`",
                plugin.name
            ));
        } else if first.is_some() {
            problems.push(format!(
                "the plugin `{}` is added more than once; add each plugin once, and give \
                 different plugins different names (`Plugin::name`)",
                plugin.name
            ));
        }
        let twin =
            |other: &PluginRecord| other.closure && other.toggleable && other.name == plugin.name;
        if plugin.closure && plugin.toggleable && plugins[..index].iter().any(twin) {
            problems.push(format!(
                "two toggleable closure plugins are both named `{}`, so a server would switch \
                 them together; make each a type with its own `Plugin::name`",
                plugin.name
            ));
        }
        if plugin.toggleable && plugin.name.contains("::") {
            tracing::info!(
                "the toggleable plugin `{}` has no name of its own: what servers choose is stored \
                 under the path of its type and lost when that changes; give it one with \
                 `Plugin::name`",
                plugin.name
            );
        }
        for (needed, needed_name) in &plugin.needs_states {
            if !given.states.contains(*needed) {
                problems.push(format!(
                    "the plugin `{}` needs the state `{needed_name}`, which nobody provides; add \
                     it with `ClientBuilder::state`, or the plugin that does",
                    plugin.name
                ));
            }
        }
        #[cfg(feature = "cache")]
        for (what, keeps) in &plugin.needs_cache {
            match &given.cache {
                Some(policy) if keeps(policy) => {}
                Some(_) => problems.push(format!(
                    "the plugin `{}` needs the cache to keep {what}, which its policy does not; \
                     change it with `ClientBuilder::cache`",
                    plugin.name
                )),
                None => problems.push(format!(
                    "the plugin `{}` needs the cache to keep {what}, but the bot has no cache",
                    plugin.name
                )),
            }
        }
        if plugin.needs_store && !has_store {
            problems.push(format!(
                "the plugin `{}` needs a store; give the client one with \
                 `ClientBuilder::store` (an `HttpBot` with `state`)",
                plugin.name
            ));
        }
        for (needed, needed_name) in &plugin.needs {
            if !plugins.iter().any(|other| other.type_id == *needed) {
                problems.push(format!(
                    "the plugin `{}` depends on the plugin `{needed_name}`, which is not added; \
                     add it with `.plugin(..)`",
                    plugin.name
                ));
            }
        }
    }
    if let Some(cycle) = dependency_cycle(plugins) {
        problems.push(format!(
            "the plugins depend on each other in a circle ({}); remove one of the dependencies",
            cycle.join(" → ")
        ));
    }
}

/// The names along the first dependency cycle among `plugins`, ending
/// with the plugin it started from; `None` without a cycle.
fn dependency_cycle(plugins: &[PluginRecord]) -> Option<Vec<&'static str>> {
    fn visit(
        plugins: &[PluginRecord],
        index: usize,
        path: &mut Vec<usize>,
        done: &mut Vec<bool>,
    ) -> Option<Vec<&'static str>> {
        if let Some(start) = path.iter().position(|&on_path| on_path == index) {
            let mut names: Vec<_> = path[start..].iter().map(|&i| plugins[i].name).collect();
            names.push(plugins[index].name);
            return Some(names);
        }
        if done[index] {
            return None;
        }
        path.push(index);
        for (needed, _) in &plugins[index].needs {
            if let Some(next) = plugins.iter().position(|other| other.type_id == *needed)
                && let Some(cycle) = visit(plugins, next, path, done)
            {
                return Some(cycle);
            }
        }
        path.pop();
        done[index] = true;
        None
    }
    let mut done = vec![false; plugins.len()];
    (0..plugins.len()).find_map(|index| visit(plugins, index, &mut Vec::new(), &mut done))
}

/// The registration surface a [`Plugin`] gets in [`build`](Plugin::build):
/// the registration methods of [`ClientBuilder`], as `&mut self` chains.
///
/// Everything registered here goes to the same client as what is
/// registered on the builder directly, and is checked together by
/// [`ClientBuilder::build`]: a command name used by two plugins is a build
/// error like any other duplicate, and the message names both.
///
/// The plugin's [error handler](Self::on_error) and its
/// [middleware](Self::middleware) for commands, components, modals,
/// autocomplete, events and outgoing messages apply only to what it
/// registers (its [scope](crate::interaction::scope)), including what the
/// plugins it adds register. Settings that belong to the whole bot (token, clock, dev guild,
/// cache policy, health server) are only on [`ClientBuilder`].
///
/// [`ClientBuilder`]: crate::client::ClientBuilder
/// [`ClientBuilder::build`]: crate::client::ClientBuilder::build
#[must_use = "an App registers through its methods; it does nothing by itself"]
pub struct App<'a> {
    setup: &'a mut Registration,
    /// The plugin being set up, in `setup.plugins`.
    index: usize,
    /// The plugin's scope in the router.
    scope: usize,
}

impl std::fmt::Debug for App<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App")
            .field("plugin", &self.name())
            .finish_non_exhaustive()
    }
}

impl App<'_> {
    /// The [name](Plugin::name) of the plugin being set up.
    pub fn name(&self) -> &'static str {
        self.setup.plugins[self.index].name
    }

    /// The time now, by the client's clock, for example to remember since
    /// when the bot runs. A clock set with
    /// [`ClientBuilder::clock`] before the plugin was added counts.
    ///
    /// # Panics
    ///
    /// When the clock is outside the years 0000 to 9999.
    ///
    /// [`ClientBuilder::clock`]: crate::client::ClientBuilder::clock
    pub fn now(&self) -> rda_model::timestamp::Timestamp {
        self.setup.now()
    }

    /// Registers `commands`: one `#[command]`/`#[group]` or a tuple of them.
    /// Works like [`ClientBuilder::commands`]; names must be unique across
    /// the whole bot, plugins included.
    ///
    /// [`ClientBuilder::commands`]: crate::client::ClientBuilder::commands
    pub fn commands(&mut self, commands: impl IntoCommands) -> &mut Self {
        self.setup.add_commands(commands);
        self
    }

    /// Registers `#[component]` handlers: one or a tuple of them. Works
    /// like [`ClientBuilder::components`]; a prefix that overlaps one of
    /// another plugin is a build error.
    ///
    /// [`ClientBuilder::components`]: crate::client::ClientBuilder::components
    pub fn components(&mut self, components: impl IntoComponents) -> &mut Self {
        self.setup.add_components(components);
        self
    }

    /// Registers `#[modal]` submission handlers: one or a tuple of them.
    /// Works like [`ClientBuilder::modals`].
    ///
    /// [`ClientBuilder::modals`]: crate::client::ClientBuilder::modals
    pub fn modals(&mut self, modals: impl IntoModals) -> &mut Self {
        self.setup.add_modals(modals);
        self
    }

    /// Adds `commands` as subcommands to the slash command group named
    /// `group`, which the bot or another plugin registers, before or after
    /// this one: so that a plugin can put `backup` into the bot's `/admin`.
    /// `commands` is one `#[command]` or a tuple of them; a `#[group]` in it
    /// becomes a subcommand group.
    ///
    /// The group's checks, cooldown, concurrency limit, permissions,
    /// middleware and error handler apply to them as to its own
    /// subcommands. So do this plugin's middleware and error handler, inside
    /// the group's, and [`toggleable`](Self::toggleable) switches them off
    /// with the plugin. In a group used from messages too (`prefix`), those
    /// that have a prefix form themselves work there as well.
    ///
    /// [`ClientBuilder::build`] reports a group that nobody registers, a
    /// name the group has already, and more than 25 subcommands, naming the
    /// plugins. Only top-level groups made with `#[group]` or
    /// [`GroupBuilder`](crate::interaction::builder::GroupBuilder) can be
    /// extended.
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// /// Shows how the bot is doing
    /// #[command]
    /// async fn status(ctx: Ctx) -> Result {
    ///     ctx.reply("All fine.").await?;
    ///     Ok(())
    /// }
    ///
    /// /// Looks after the bot
    /// #[group(subcommands(status), default_permissions = MANAGE_GUILD)]
    /// struct admin;
    ///
    /// /// Saves the server's settings
    /// #[command]
    /// async fn backup(ctx: Ctx) -> Result {
    ///     ctx.reply("Saved.").await?;
    ///     Ok(())
    /// }
    ///
    /// struct Backups;
    ///
    /// impl Plugin for Backups {
    ///     fn build(self, app: &mut App) -> Result {
    ///         app.extend_group("admin", backup); // `/admin backup`
    ///         Ok(())
    ///     }
    /// }
    ///
    /// let client = Client::builder(Token::new("token").unwrap())
    ///     .plugin(Backups)
    ///     .commands(admin)
    ///     .build()
    ///     .expect("a valid setup");
    /// assert_eq!(client.commands().len(), 1);
    /// ```
    ///
    /// [`ClientBuilder::build`]: crate::client::ClientBuilder::build
    pub fn extend_group(&mut self, group: &str, commands: impl IntoCommands) -> &mut Self {
        self.setup.add_to_group(group, commands);
        self
    }

    /// Handles the commands that have no handler of their own, like
    /// [`ClientBuilder::unknown_command`]. The bot has one such handler: a
    /// later one, from any plugin or the builder, replaces it, and
    /// [`ClientBuilder::build`] logs a warning when a plugin replaced that
    /// of another plugin or of the bot.
    ///
    /// [`ClientBuilder::unknown_command`]: crate::client::ClientBuilder::unknown_command
    /// [`ClientBuilder::build`]: crate::client::ClientBuilder::build
    pub fn unknown_command<F, Fut>(&mut self, handler: F) -> &mut Self
    where
        F: Fn(crate::interaction::ctx::Ctx) -> Fut + MaybeSend + MaybeSync + 'static,
        Fut: Future<Output = Result> + MaybeSend + 'static,
    {
        self.setup.set_unknown_command(handler);
        self
    }

    /// Answers the autocomplete requests of the commands that have no handler
    /// of their own, like [`ClientBuilder::unknown_autocomplete`]; for a
    /// plugin that handles them with
    /// [`unknown_command`](Self::unknown_command). The bot has one such
    /// completer: a later one replaces it, with a warning as there.
    ///
    /// [`ClientBuilder::unknown_autocomplete`]: crate::client::ClientBuilder::unknown_autocomplete
    pub fn unknown_autocomplete<F, Fut>(&mut self, completer: F) -> &mut Self
    where
        F: Fn(crate::interaction::autocomplete::AutocompleteCtx, String) -> Fut
            + MaybeSend
            + MaybeSync
            + 'static,
        Fut: Future + MaybeSend + 'static,
        Fut::Output: crate::interaction::autocomplete::IntoSuggestions,
    {
        self.setup.set_unknown_autocomplete(completer);
        self
    }

    /// Registers `commands` for the servers `guilds` only, like
    /// [`ClientBuilder::guild_commands`]: for a plugin whose tools belong to
    /// the bot's support server, for example. Names must be unique across
    /// the whole bot.
    ///
    /// [`ClientBuilder::guild_commands`]: crate::client::ClientBuilder::guild_commands
    pub fn guild_commands(
        &mut self,
        guilds: impl IntoIterator<Item = GuildId>,
        commands: impl IntoCommands,
    ) -> &mut Self {
        self.setup.add_guild_commands(guilds, commands);
        self
    }

    /// Registers the persistent View type `T`, like
    /// [`ClientBuilder::view`]: clicks on its components reach it, also
    /// after a restart. The plugin's component middleware, error handler and
    /// [toggle](Self::toggleable) apply to them. Another type with the same
    /// name and version is reported by [`ClientBuilder::build`].
    ///
    /// [`ClientBuilder::view`]: crate::client::ClientBuilder::view
    /// [`ClientBuilder::build`]: crate::client::ClientBuilder::build
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn view<T: crate::interaction::persistent::PersistentView>(&mut self) -> &mut Self {
        self.setup.add_view::<T>();
        self
    }

    /// Registers flows: one or a tuple of them, such as `#[flow]` functions,
    /// like [`ClientBuilder::flows`]. The plugin's
    /// component and modal middleware, error handler and
    /// [toggle](Self::toggleable) apply to the answers to its prompts.
    /// Another flow with the same name is reported by
    /// [`ClientBuilder::build`].
    ///
    /// # Panics
    ///
    /// When a flow's name is invalid or its version is 0 (see
    /// [`Router::flows`](crate::interaction::router::Router::flows)).
    ///
    /// [`ClientBuilder::flows`]: crate::client::ClientBuilder::flows
    /// [`ClientBuilder::build`]: crate::client::ClientBuilder::build
    #[cfg(all(feature = "flows", not(target_arch = "wasm32")))]
    pub fn flows(&mut self, flows: impl crate::flow::IntoFlows) -> &mut Self {
        for flow in flows.into_flows() {
            self.setup.add_flow(flow);
        }
        self
    }

    /// Adds the plugin's translations to the bot's, for its command texts
    /// and [`Ctx::t`](crate::interaction::ctx::Ctx::t).
    ///
    /// A text comes from the bot's own
    /// [`locales`](crate::client::ClientBuilder::locales) if they have its key in the
    /// user's language, else from the plugins' in the order they were added,
    /// so the bot can reword a plugin's texts. When none has the user's
    /// language, the bot's fallback locale is tried, then the plugins'. Put
    /// the plugin's name in front of its keys (`music-queue-empty`), so that
    /// they do not meet another plugin's.
    ///
    /// ```
    /// use rda::i18n::Locales;
    /// use rda::prelude::*;
    ///
    /// struct Music;
    ///
    /// impl Plugin for Music {
    ///     fn build(self, app: &mut App) -> Result {
    ///         app.locales(
    ///             Locales::new("en-US")
    ///                 .and_then(|texts| texts.add("en-US", "music-empty = The queue is empty."))
    ///                 .and_then(|texts| texts.add("de", "music-empty = Die Warteschlange ist leer."))?,
    ///         );
    ///         Ok(())
    ///     }
    /// }
    /// ```
    #[cfg(feature = "i18n")]
    pub fn locales(&mut self, locales: crate::i18n::Locales) -> &mut Self {
        let locales = std::sync::Arc::new(locales);
        self.setup.registered.locales.push(locales);
        self
    }

    /// Registers recurring tasks: one [`task`](crate::task) function, a
    /// tuple of them or a [`Tasks`](crate::tasks::Tasks) registry. Works
    /// like [`ClientBuilder::tasks`], except when the bot or a plugin added
    /// before has a task of the same name already: then this one gets the
    /// plugin's [name](Plugin::name) in front, `music:forget_old` for the
    /// task `forget_old` of the plugin `music`. Metrics and
    /// [`Tasks::get`](crate::tasks::Tasks::get) use that name.
    ///
    /// The [`on_error`](crate::tasks::Tasks::on_error) of a registry given
    /// here is told about failed runs of that registry's tasks only, instead
    /// of the bot's. The bot has one
    /// [`shutdown_grace`](crate::tasks::Tasks::shutdown_grace) for all tasks,
    /// so leave it to the bot: the first one set counts, and one from a
    /// plugin is logged as a warning.
    ///
    /// # Panics
    ///
    /// As for [`ClientBuilder::tasks`], when two tasks of this plugin have
    /// the same name. Also when the name is taken and one of the two tasks is
    /// a [singleton](crate::tasks#singletons) or a
    /// [cluster task](crate::tasks#cluster-tasks): the store knows those by
    /// their names, and with a name that depends on the order of the plugins
    /// one task could go on with the progress of the other.
    ///
    /// [`ClientBuilder::tasks`]: crate::client::ClientBuilder::tasks
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn tasks(&mut self, tasks: impl crate::tasks::IntoTasks) -> &mut Self {
        let plugin = self.name();
        self.setup.add_tasks(tasks, Some(plugin));
        self
    }

    /// Registers jobs: one [`job`](crate::job) function, a tuple of them
    /// or a [`Jobs`](crate::jobs::Jobs) registry. Works like
    /// [`ClientBuilder::jobs`]: the bot has one `Jobs`, so job names must
    /// be unique across the whole bot, plugins included, and the jobs are
    /// saved in the bot's [store](crate::client::ClientBuilder::store). A name used twice is
    /// reported by [`ClientBuilder::build`].
    ///
    /// Give the job functions alone, not a registry with settings: shard
    /// affinity, catch-up and the workers' settings hold for all jobs of the
    /// bot, so those of a plugin's registry would change the other jobs too.
    /// [`ClientBuilder::build`] logs a warning when they do.
    ///
    /// # Panics
    ///
    /// As for [`ClientBuilder::jobs`].
    ///
    /// [`ClientBuilder::jobs`]: crate::client::ClientBuilder::jobs
    /// [`ClientBuilder::build`]: crate::client::ClientBuilder::build
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn jobs(&mut self, jobs: impl crate::jobs::IntoJobs) -> &mut Self {
        self.setup.add_jobs(jobs);
        self
    }

    /// Provides a shared value to every handler (a `State<T>` parameter),
    /// like [`ClientBuilder::state`]. There is one value per type for the
    /// whole bot: a later value of the same type, from any plugin or the
    /// builder, replaces this one. Use a type of the plugin's own (such as
    /// the plugin itself) to avoid clashes: when a plugin replaces the value
    /// of another plugin or of the bot, [`ClientBuilder::build`] logs a
    /// warning. The bot, and a plugin around the one that set it, may
    /// replace a value on purpose.
    ///
    /// For a value that several plugins add to, use
    /// [`update_state`](Self::update_state).
    ///
    /// [`ClientBuilder::state`]: crate::client::ClientBuilder::state
    /// [`ClientBuilder::build`]: crate::client::ClientBuilder::build
    pub fn state<T: MaybeSend + MaybeSync + 'static>(&mut self, value: T) -> &mut Self {
        self.setup.set_state(value);
        self
    }

    /// Changes the shared value of type `T`, which starts as `T::default()`:
    /// for a value that several plugins add their part to, such as the pages
    /// of a settings menu. Handlers take the result as `State<T>`.
    ///
    /// `change` runs at once and sees what plugins added before this one
    /// left. A value the bot gave with [`ClientBuilder::state`] before is
    /// changed instead of a new one; giving one after the plugins would lose
    /// their parts and is logged as a warning.
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// /// The pages of `/settings`, one per feature.
    /// #[derive(Default)]
    /// pub struct SettingsPages(Vec<&'static str>);
    ///
    /// struct Welcome;
    ///
    /// impl Plugin for Welcome {
    ///     fn build(self, app: &mut App) -> Result {
    ///         app.update_state(|pages: &mut SettingsPages| pages.0.push("Welcome messages"));
    ///         Ok(())
    ///     }
    /// }
    ///
    /// /// Lists the settings
    /// #[command]
    /// async fn settings(ctx: Ctx, State(pages): State<SettingsPages>) -> Result {
    ///     ctx.reply(pages.0.join("\n")).await?;
    ///     Ok(())
    /// }
    /// ```
    ///
    /// [`ClientBuilder::state`]: crate::client::ClientBuilder::state
    pub fn update_state<T: Default + MaybeSend + MaybeSync + 'static>(
        &mut self,
        change: impl FnOnce(&mut T),
    ) -> &mut Self {
        self.setup.update_state(change);
        self
    }

    /// Registers an event handler, like [`ClientBuilder::on`]. The intents
    /// the event needs are added to the client's.
    ///
    /// [`ClientBuilder::on`]: crate::client::ClientBuilder::on
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn on<E: Event, M>(&mut self, handler: impl EventFn<E, M>) -> &mut Self {
        self.setup.add_handler(handler);
        self
    }

    /// Registers an event handler that runs only where the plugin is on: like
    /// [`on`](Self::on), but skipped for events of servers where this plugin
    /// or a [toggleable](Self::toggleable) one around it is off. Without a
    /// toggleable plugin it is the same as `on`.
    ///
    /// The switch is read from the store (its cache first) before the
    /// handler starts. When the store fails, the handler does not run and
    /// the error goes where the handler's own errors go. An event without a
    /// server, such as a direct message, runs it unless the plugin is off
    /// [everywhere](PluginToggles::set_everywhere). Events the bot needs to
    /// keep its data right in every server, such as one that deletes a
    /// server's rows, belong in `on`.
    ///
    /// ```
    /// use rda::plugin::Toggle;
    /// use rda::prelude::*;
    ///
    /// struct Leveling;
    ///
    /// impl Plugin for Leveling {
    ///     fn name(&self) -> &'static str {
    ///         "leveling"
    ///     }
    ///
    ///     fn build(self, app: &mut App) -> Result {
    ///         app.toggleable(Toggle::Off)
    ///             .on_enabled(async |message: MessageCreate| {
    ///                 tracing::debug!(user = %message.author.id, "earns points");
    ///                 Ok(())
    ///             });
    ///         Ok(())
    ///     }
    /// }
    /// ```
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn on_enabled<E: Event, M>(&mut self, handler: impl EventFn<E, M>) -> &mut Self {
        let scope = self.scope;
        let gate: crate::event::gated::Gate = std::sync::Arc::new(move |ctx: EventCtx, guild| {
            Box::pin(async move {
                let plugins = ctx.state::<Catalog>()?.toggles(scope);
                if plugins.is_empty() {
                    return Ok(true);
                }
                let toggles = ctx.state::<PluginToggles>()?;
                toggle::all_on(&toggles, &plugins, guild).await
            })
        });
        let owner = self.setup.router_mut().owner();
        self.setup.events.add_gated(handler, owner, &gate);
        self
    }

    /// Calls `handler` with each error of the event handlers this plugin (or a
    /// plugin it adds) registers: what [`on_error`](Self::on_error) is for
    /// commands. An error `handler` returns goes on to the plugin around this
    /// one and then to the bot
    /// ([`ClientBuilder::on_event_error`], where the rest is described).
    ///
    /// ```
    /// use rda::event::EventErrorCtx;
    /// use rda::prelude::*;
    ///
    /// struct Starboard;
    ///
    /// impl Plugin for Starboard {
    ///     fn build(self, app: &mut App) -> Result {
    ///         app.on_event_error(async |failed: EventErrorCtx| {
    ///             // Somebody deleted the message meanwhile.
    ///             if failed.error().is_not_found() {
    ///                 return Ok(());
    ///             }
    ///             failed.propagate()
    ///         });
    ///         Ok(())
    ///     }
    /// }
    /// ```
    ///
    /// [`ClientBuilder::on_event_error`]: crate::client::ClientBuilder::on_event_error
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn on_event_error<F, Fut>(&mut self, handler: F) -> &mut Self
    where
        F: Fn(crate::event::EventErrorCtx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result> + Send + 'static,
    {
        let handler = crate::event::owned::on_failure(handler);
        self.setup.events.set_on_failure(Some(self.scope), handler);
        self
    }

    /// Runs `handler` when the bot has stopped, like
    /// [`ClientBuilder::on_stopped`].
    ///
    /// [`ClientBuilder::on_stopped`]: crate::client::ClientBuilder::on_stopped
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn on_stopped<F, Fut>(&mut self, handler: F) -> &mut Self
    where
        F: Fn(crate::client::Stopped) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result> + Send + 'static,
    {
        self.setup.add_on_stopped(handler);
        self
    }

    /// Adds a middleware for what this plugin, and the plugins it adds,
    /// register: their event handlers, commands, components and modals, by
    /// the [point](mod@crate::middleware::point) it is for. It runs inside the
    /// bot's global middleware ([`ClientBuilder::middleware`]) and outside
    /// the middleware of groups and commands. Within the plugin they run in
    /// registration order. See [`scope`](crate::interaction::scope) for the
    /// whole order.
    ///
    /// An [event](crate::middleware::point::Event) middleware that does not
    /// call `next` keeps the event from the plugin's handlers and from no
    /// others. It runs once for each of these handlers, not once for all of
    /// them, and its time counts toward the handler's limit. As with
    /// [`ClientBuilder::middleware`], it runs for events Discord sends, not
    /// for those the client makes itself.
    ///
    /// Only an [interaction](crate::middleware::point::Interaction)
    /// middleware runs around every interaction of the bot, since it runs
    /// before it is known whose command or button was used.
    ///
    /// ```
    /// use rda::middleware::IgnoreBots;
    /// use rda::prelude::*;
    ///
    /// struct Leveling;
    ///
    /// impl Plugin for Leveling {
    ///     fn build(self, app: &mut App) -> Result {
    ///         // Bots earn no points; a server log still sees them.
    ///         app.middleware(IgnoreBots)
    ///             .on(async |_: MessageCreate| Ok(()));
    ///         Ok(())
    ///     }
    /// }
    /// ```
    ///
    /// [`ClientBuilder::middleware`]: crate::client::ClientBuilder::middleware
    pub fn middleware<I: Invocation>(&mut self, middleware: impl Middleware<I>) -> &mut Self {
        if TypeId::of::<I>() == TypeId::of::<point::Interaction>() {
            self.setup.add_middleware(middleware);
        } else {
            self.setup
                .router_mut()
                .plugin_scope_mut(self.scope)
                .add_any_middleware(middleware);
        }
        self
    }

    /// Makes the plugin switchable per guild: in a guild where it is off
    /// ([`PluginToggles`]), its commands, component clicks and modal
    /// submissions answer that the feature is turned off instead of
    /// running, and its autocomplete requests get no suggestions. `default` is its
    /// state in guilds that never set it. Needs a store
    /// ([`ClientBuilder::store`]); without one, [`ClientBuilder::build`]
    /// fails naming the plugin.
    ///
    /// Give the plugin a fixed [`name`](Plugin::name): the setting is stored
    /// under it. A closure plugin is named after the function around it, so
    /// two toggleable ones in one function are a build error.
    ///
    /// Event handlers added with [`on`](Self::on) run where the plugin is
    /// off too; use [`on_enabled`](Self::on_enabled) for those that should
    /// not.
    ///
    /// The gate is a middleware of this plugin for commands, components,
    /// modals and autocomplete, and runs in registration order with the others: call `toggleable`
    /// first in [`build`](Plugin::build), before
    /// [`middleware`](Self::middleware), or the middleware added before it
    /// also run in guilds where the plugin is off (a cooldown or a log
    /// line for an interaction that is then refused, for example).
    ///
    /// ```
    /// use rda::plugin::Toggle;
    /// use rda::prelude::*;
    ///
    /// struct Music;
    ///
    /// impl Plugin for Music {
    ///     fn build(self, app: &mut App) -> Result {
    ///         app.toggleable(Toggle::On)
    ///             .middleware(rda::middleware::command(async |ctx: Ctx, next| {
    ///                 // Runs only where the plugin is on.
    ///                 next.run(ctx).await
    ///             }));
    ///         Ok(())
    ///     }
    /// }
    /// ```
    ///
    /// See [Toggleable plugins](self#toggleable-plugins) for what is gated.
    ///
    /// [`ClientBuilder::store`]: crate::client::ClientBuilder::store
    /// [`ClientBuilder::build`]: crate::client::ClientBuilder::build
    pub fn toggleable(&mut self, default: Toggle) -> &mut Self {
        let gate = toggle::Gate {
            plugin: self.name(),
            default,
        };
        let record = &mut self.setup.plugins[self.index];
        record.toggleable = true;
        record.needs_store = true;
        let router = self.setup.router_mut();
        router.note_toggle(self.scope, default == Toggle::On);
        let scope = router.plugin_scope_mut(self.scope);
        scope.add_any_middleware::<point::Command>(gate);
        scope.add_any_middleware::<point::Component>(gate);
        scope.add_any_middleware::<point::Modal>(gate);
        scope.add_any_middleware::<point::Autocomplete>(gate);
        self
    }

    /// Sets the plugin's error handler, replacing an earlier one. It gets
    /// the errors of this plugin's commands, components and modals after
    /// their own error handlers (and their groups') hand them on, and
    /// before the bot's global one ([`ClientBuilder::on_error`]); a
    /// plugin added by this one hands its errors here before that. See
    /// [`scope`](crate::interaction::scope) for the chain and
    /// [`ErrorCtx::propagate`](crate::interaction::router::ErrorCtx::propagate)
    /// to hand an error on.
    ///
    /// ```
    /// use rda::prelude::*;
    /// use rda::interaction::router::ErrorCtx;
    ///
    /// struct Music;
    ///
    /// impl Plugin for Music {
    ///     fn build(self, app: &mut App) -> Result {
    ///         app.on_error(async |ctx: ErrorCtx| {
    ///             if ctx.error().is_user() {
    ///                 return ctx.propagate();
    ///             }
    ///             ctx
    ///                 .reply(Reply::new().content("The music player hit a problem."))
    ///                 .await?;
    ///             Ok(())
    ///         });
    ///         Ok(())
    ///     }
    /// }
    /// ```
    ///
    /// [`ClientBuilder::on_error`]: crate::client::ClientBuilder::on_error
    pub fn on_error(&mut self, handler: impl ErrorHandler) -> &mut Self {
        self.setup
            .router_mut()
            .plugin_scope_mut(self.scope)
            .set_on_error(handler);
        self
    }

    /// Adds the intents needed to receive `E` without a handler, like
    /// [`ClientBuilder::listen`].
    ///
    /// [`ClientBuilder::listen`]: crate::client::ClientBuilder::listen
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn listen<E: Event>(&mut self) -> &mut Self {
        let source = format!("the plugin `{}`", self.name());
        self.setup
            .add_intents(crate::event::intents_of::<E>(), source);
        self
    }

    /// Adds `intents` to the client's. Unlike
    /// [`ClientBuilder::intents`], this never removes any: the intents of
    /// the builder and of every plugin are combined, so each plugin gets
    /// what it asked for. Privileged intents must also be enabled in the
    /// developer portal.
    ///
    /// [`ClientBuilder::intents`]: crate::client::ClientBuilder::intents
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn intents(&mut self, intents: Intents) -> &mut Self {
        let source = format!("the plugin `{}`", self.name());
        self.setup.add_intents(intents, source);
        self
    }

    /// Adds another plugin, like [`ClientBuilder::plugin`]: its `build`
    /// runs at once, before the rest of this plugin's.
    ///
    /// [`ClientBuilder::plugin`]: crate::client::ClientBuilder::plugin
    pub fn plugin(&mut self, plugin: impl Plugin) -> &mut Self {
        add(self.setup, plugin);
        self
    }

    /// Adds a closure as another plugin, like
    /// [`ClientBuilder::plugin_fn`]: it runs at once, before the rest of
    /// this plugin's `build`.
    ///
    /// [`ClientBuilder::plugin_fn`]: crate::client::ClientBuilder::plugin_fn
    pub fn plugin_fn(&mut self, build: impl FnOnce(&mut App<'_>) -> Result + 'static) -> &mut Self {
        add_fn(self.setup, build);
        self
    }

    /// Adds `plugin` unless one of its type is there already: for a plugin
    /// that several others need and any of them may bring along. Unlike
    /// [`depends_on`](Self::depends_on), the bot's author need not know of
    /// it.
    ///
    /// The plugin does not become a part of this one: it is set up as if the
    /// bot had added it, so this plugin's middleware, error handler and
    /// toggle do not apply to it. The settings of the first one count. To
    /// set it up themselves, the bot's author adds it before the plugins
    /// that ensure it; after them it is a build error.
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// #[derive(Default)]
    /// struct Database;
    ///
    /// impl Plugin for Database {
    ///     fn build(self, app: &mut App) -> Result {
    ///         app.state(self);
    ///         Ok(())
    ///     }
    /// }
    ///
    /// struct Leveling;
    ///
    /// impl Plugin for Leveling {
    ///     fn build(self, app: &mut App) -> Result {
    ///         app.ensure(Database::default());
    ///         Ok(())
    ///     }
    /// }
    /// ```
    pub fn ensure<P: Plugin>(&mut self, plugin: P) -> &mut Self {
        let plugins = &self.setup.plugins;
        if plugins
            .iter()
            .any(|known| known.type_id == TypeId::of::<P>())
        {
            return self;
        }
        let (by, index) = (self.name(), plugins.len());
        let scope = self.setup.router_mut().enter_scope(None);
        add(self.setup, plugin);
        self.setup.router_mut().enter_scope(scope);
        self.setup.plugins[index].ensured_by = Some(by);
        self
    }

    /// Declares that this plugin keeps per-guild settings of type `T`
    /// ([`GuildConfig<T>`](crate::config::GuildConfig)). Needs a store, like
    /// [`requires_store`](Self::requires_store).
    ///
    /// [`ClientBuilder::build`] then fails when another plugin, or the bot
    /// with [`ClientBuilder::guild_config`], declares another type with the
    /// same [`NAME`](crate::config::ConfigSection::NAME): the two would
    /// overwrite each other's values. The type is also added to the
    /// client's [`GuildConfigs`](crate::config::GuildConfigs), with which the
    /// bot deletes or exports all settings of a guild.
    ///
    /// [`ClientBuilder::build`]: crate::client::ClientBuilder::build
    /// [`ClientBuilder::guild_config`]: crate::client::ClientBuilder::guild_config
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn guild_config<T: crate::config::ConfigSection>(&mut self) -> &mut Self {
        self.setup.declare_guild_config::<T>();
        self.requires_store()
    }

    /// Declares that this plugin's handlers take a `State<T>` that someone
    /// else provides: the bot with [`ClientBuilder::state`] or another
    /// plugin, before or after this one. When nobody does,
    /// [`ClientBuilder::build`] fails naming this plugin and `T`, instead of
    /// every use failing later.
    ///
    /// [`ClientBuilder::state`]: crate::client::ClientBuilder::state
    /// [`ClientBuilder::build`]: crate::client::ClientBuilder::build
    pub fn requires_state<T: MaybeSend + MaybeSync + 'static>(&mut self) -> &mut Self {
        self.setup.plugins[self.index]
            .needs_states
            .push((TypeId::of::<T>(), core::any::type_name::<T>()));
        self
    }

    /// Declares that this plugin reads something from the cache that the
    /// bot's [`CachePolicy`](rda_cache::CachePolicy) may not keep, such as
    /// voice states. [`ClientBuilder::build`] asks `keeps` about the policy
    /// and fails naming this plugin and `what` when the answer is `false` or
    /// the bot has no cache, instead of the plugin finding nothing at run
    /// time. The policy itself is the bot's choice: a plugin cannot change
    /// it.
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// struct VoiceTime;
    ///
    /// impl Plugin for VoiceTime {
    ///     fn build(self, app: &mut App) -> Result {
    ///         app.requires_cache("voice states", |policy| policy.voice_states);
    ///         Ok(())
    ///     }
    /// }
    /// ```
    ///
    /// [`ClientBuilder::build`]: crate::client::ClientBuilder::build
    #[cfg(feature = "cache")]
    pub fn requires_cache(
        &mut self,
        what: &'static str,
        keeps: impl Fn(&rda_cache::CachePolicy) -> bool + Send + Sync + 'static,
    ) -> &mut Self {
        self.setup.plugins[self.index]
            .needs_cache
            .push((what, Box::new(keeps)));
        self
    }

    /// Declares that this plugin keeps data in the client's
    /// [`Store`](crate::store::Store). If the client has none,
    /// [`ClientBuilder::build`] fails naming this plugin, instead of its
    /// handlers failing later.
    ///
    /// [`ClientBuilder::build`]: crate::client::ClientBuilder::build
    pub fn requires_store(&mut self) -> &mut Self {
        self.setup.plugins[self.index].needs_store = true;
        self
    }

    /// Declares that this plugin needs the plugin type `P`, for example
    /// because it reads `P`'s state. If no plugin of type `P` is added to
    /// the client, before or after this one, [`ClientBuilder::build`]
    /// fails naming both plugins.
    ///
    /// Plugins are not reordered: every plugin sets up when it is added,
    /// so a plugin must not rely on `P`'s registrations inside its own
    /// `build`. Handlers run only after the client is built, when all
    /// plugins are set up.
    ///
    /// [`ClientBuilder::build`]: crate::client::ClientBuilder::build
    pub fn depends_on<P: Plugin>(&mut self) -> &mut Self {
        self.setup.plugins[self.index]
            .needs
            .push((TypeId::of::<P>(), core::any::type_name::<P>()));
        self
    }
}
