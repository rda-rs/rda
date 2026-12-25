//! Plugins: a feature packaged as one value that registers its commands,
//! components, event handlers, middleware and state on the client.
//!
//! A plugin is any type that implements [`Plugin`]. Its
//! [`build`](Plugin::build) gets an [`App`], which has the same
//! registration methods as [`ClientBuilder`], as `&mut self` chains. Add a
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
//! fails, two plugins with the same [name](Plugin::name), and a plugin that
//! [depends on](App::depends_on) one that was never added.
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
//! commands get no autocomplete suggestions. Its event handlers are not gated, and
//! its commands stay registered with Discord. Plugins cannot be unloaded
//! at run time; this is how a feature is switched off without a restart.
//!
//! # Ready-made plugins
//!
//! [`ReactionRoles`] hands out roles for reactions on messages.

mod reaction_roles;
mod toggle;

use std::any::TypeId;

use rda_base::rt::MaybeSend;
use rda_model::gateway::Intents;

use crate::client::{ClientBuilder, IntoCommands, IntoComponents};
use crate::error::Result;
use crate::event::{Event, EventFn};
use crate::interaction::router::ErrorHandler;
use crate::middleware::{Invocation, Middleware, point};

pub use reaction_roles::{ReactionRoleMode, ReactionRoles};
pub use toggle::{PluginToggles, Toggle};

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
pub trait Plugin: MaybeSend + 'static {
    /// The plugin's name, used in [`BuildError`](crate::client::BuildError)
    /// messages and to find a plugin added twice. Defaults to the type's
    /// path, such as `my_bot::leveling::Leveling`.
    ///
    /// Two plugins with the same name are a build error, so override it
    /// only with a name that is unique among the bot's plugins. (Closures
    /// added with [`ClientBuilder::plugin_fn`] are exempt from this check:
    /// their name is the enclosing function's, which several closures can
    /// share.)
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
    /// The error its `build` returned.
    failure: Option<String>,
}

/// Adds `plugin` to `builder`: records it and runs its `build`.
pub(crate) fn add<P: Plugin>(builder: &mut ClientBuilder, plugin: P) {
    let record = PluginRecord {
        name: plugin.name(),
        closure: false,
        type_id: TypeId::of::<P>(),
        needs: Vec::new(),
        needs_store: false,
        failure: None,
    };
    set_up(builder, record, |app| plugin.build(app));
}

/// Adds the closure plugin `build` to `builder`: records it, named after
/// the closure's type (the enclosing function's path), and runs it.
pub(crate) fn add_fn<F>(builder: &mut ClientBuilder, build: F)
where
    F: FnOnce(&mut App<'_>) -> Result + 'static,
{
    let record = PluginRecord {
        name: core::any::type_name::<F>(),
        closure: true,
        type_id: TypeId::of::<F>(),
        needs: Vec::new(),
        needs_store: false,
        failure: None,
    };
    set_up(builder, record, build);
}

/// Records the plugin `record` and runs its `build` in its own scope.
fn set_up(
    builder: &mut ClientBuilder,
    record: PluginRecord,
    build: impl FnOnce(&mut App<'_>) -> Result,
) {
    let index = builder.plugins.len();
    let name = record.name;
    builder.plugins.push(record);
    // Everything the plugin registers belongs to its scope, inside the
    // scope of the plugin that added it, if any.
    let (outer, scope) = builder.router_mut().open_scope();
    builder.router_mut().name_plugin(scope, name);
    let mut app = App {
        builder: &mut *builder,
        index,
        scope,
    };
    let built = build(&mut app);
    builder.router_mut().close_scope(outer);
    if let Err(error) = built {
        builder.plugins[index].failure = Some(error.to_string());
    }
}

/// Adds a sentence to `problems` for each failed plugin, duplicate name,
/// missing dependency and missing store, in the order the plugins were
/// added.
pub(crate) fn check(plugins: &[PluginRecord], has_store: bool, problems: &mut Vec<String>) {
    for (index, plugin) in plugins.iter().enumerate() {
        if let Some(failure) = &plugin.failure {
            problems.push(format!(
                "the plugin `{}` failed to set up: {failure}",
                plugin.name
            ));
        }
        let first = plugins
            .iter()
            .position(|other| !other.closure && other.name == plugin.name);
        if !plugin.closure && first.is_some_and(|first| first < index) {
            problems.push(format!(
                "the plugin `{}` is added more than once; add each plugin once, and give \
                 different plugins different names (`Plugin::name`)",
                plugin.name
            ));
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
/// error like any other duplicate.
///
/// The plugin's [error handler](Self::on_error) and its command,
/// component and outgoing [middleware](Self::middleware) apply only to
/// the commands, components and modals it registers (its
/// [scope](crate::interaction::scope)), including those of plugins it
/// adds. Settings that belong to the whole bot (token, clock, dev guild,
/// cache policy, health server) are only on [`ClientBuilder`].
#[must_use = "an App registers through its methods; it does nothing by itself"]
pub struct App<'a> {
    builder: &'a mut ClientBuilder,
    /// The plugin being set up, in `builder.plugins`.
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
        self.builder.plugins[self.index].name
    }

    /// The time now, by the client's clock, for example to remember since
    /// when the bot runs. A clock set with
    /// [`ClientBuilder::clock`] before the plugin was added counts.
    ///
    /// # Panics
    ///
    /// When the clock is outside the years 0000 to 9999.
    pub fn now(&self) -> rda_model::timestamp::Timestamp {
        self.builder.now()
    }

    /// Registers `commands`: one `#[command]`/`#[group]` or a tuple of them.
    /// Works like [`ClientBuilder::commands`]; names must be unique across
    /// the whole bot, plugins included.
    pub fn commands(&mut self, commands: impl IntoCommands) -> &mut Self {
        self.builder.add_commands(commands);
        self
    }

    /// Registers `#[component]` handlers: one or a tuple of them. Works
    /// like [`ClientBuilder::components`]; a prefix that overlaps one of
    /// another plugin is a build error.
    pub fn components(&mut self, components: impl IntoComponents) -> &mut Self {
        self.builder.add_components(components);
        self
    }

    /// Registers `#[modal]` submission handlers: one or a tuple of them.
    /// Works like [`ClientBuilder::modals`].
    pub fn modals(&mut self, modals: impl IntoComponents) -> &mut Self {
        self.builder.add_modals(modals);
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
    /// # Panics
    ///
    /// As for [`ClientBuilder::tasks`], when two tasks of this plugin have
    /// the same name. Also when the name is taken and one of the two tasks is
    /// a [singleton](crate::tasks#singletons) or a
    /// [cluster task](crate::tasks#cluster-tasks): the store knows those by
    /// their names, and with a name that depends on the order of the plugins
    /// one task could go on with the progress of the other.
    pub fn tasks(&mut self, tasks: impl crate::tasks::IntoTasks) -> &mut Self {
        let plugin = self.name();
        self.builder.add_tasks(tasks, Some(plugin));
        self
    }

    /// Registers jobs: one [`job`](crate::job) function, a tuple of them
    /// or a [`Jobs`](crate::jobs::Jobs) registry. Works like
    /// [`ClientBuilder::jobs`]: the bot has one `Jobs`, so job names must
    /// be unique across the whole bot, plugins included, and the jobs are
    /// saved in the bot's [store](ClientBuilder::store).
    ///
    /// # Panics
    ///
    /// As for [`ClientBuilder::jobs`].
    pub fn jobs(&mut self, jobs: impl crate::jobs::IntoJobs) -> &mut Self {
        self.builder.add_jobs(jobs);
        self
    }

    /// Provides a shared value to every handler (a `State<T>` parameter),
    /// like [`ClientBuilder::state`]. There is one value per type for the
    /// whole bot: a later value of the same type, from any plugin or the
    /// builder, replaces this one. Use a type of the plugin's own (such as
    /// the plugin itself) to avoid clashes.
    pub fn state<T: Send + Sync + 'static>(&mut self, value: T) -> &mut Self {
        self.builder.add_state(value);
        self
    }

    /// Registers an event handler, like [`ClientBuilder::on`]. The intents
    /// the event needs are added to the client's.
    pub fn on<E: Event, M>(&mut self, handler: impl EventFn<E, M>) -> &mut Self {
        self.builder.add_handler(handler);
        self
    }

    /// Runs `handler` when the bot has stopped, like
    /// [`ClientBuilder::on_stopped`].
    pub fn on_stopped<F, Fut>(&mut self, handler: F) -> &mut Self
    where
        F: Fn(crate::client::Stopped) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result> + Send + 'static,
    {
        self.builder.add_on_stopped(handler);
        self
    }

    /// Adds a middleware for this plugin's interactions.
    ///
    /// A [command](crate::middleware::point::Command),
    /// [component](crate::middleware::point::Component) or
    /// [outgoing](crate::middleware::point::Outgoing) middleware runs only
    /// for the commands, components and modals this plugin (or a plugin
    /// it adds) registers, inside the bot's global middleware and outside
    /// the middleware of its groups and commands. Within the plugin they
    /// run in registration order. See [`scope`](crate::interaction::scope)
    /// for the whole order.
    ///
    /// An [event](crate::middleware::point::Event) middleware cannot be
    /// limited to a plugin, since events belong to no plugin: it runs
    /// around every event of the bot, like one added with
    /// [`ClientBuilder::middleware`].
    pub fn middleware<I: Invocation>(&mut self, middleware: impl Middleware<I>) -> &mut Self {
        if TypeId::of::<I>() == TypeId::of::<point::Event>() {
            self.builder.add_middleware(middleware);
        } else {
            self.builder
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
    /// ([`ClientBuilder::store`]); without one, its interactions fail with
    /// an internal error naming the missing store.
    ///
    /// The gate is a command and component middleware of this plugin and
    /// runs in registration order with the others: call `toggleable`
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
    pub fn toggleable(&mut self, default: Toggle) -> &mut Self {
        let gate = toggle::Gate {
            plugin: self.name(),
            default,
        };
        let router = self.builder.router_mut();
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
    pub fn on_error(&mut self, handler: impl ErrorHandler) -> &mut Self {
        self.builder
            .router_mut()
            .plugin_scope_mut(self.scope)
            .set_on_error(handler);
        self
    }

    /// Adds the intents needed to receive `E` without a handler, like
    /// [`ClientBuilder::listen`].
    pub fn listen<E: Event>(&mut self) -> &mut Self {
        let source = format!("the plugin `{}`", self.name());
        self.builder
            .add_intents(crate::event::intents_of::<E>(), source);
        self
    }

    /// Adds `intents` to the client's. Unlike
    /// [`ClientBuilder::intents`], this never removes any: the intents of
    /// the builder and of every plugin are combined, so each plugin gets
    /// what it asked for. Privileged intents must also be enabled in the
    /// developer portal.
    pub fn intents(&mut self, intents: Intents) -> &mut Self {
        let source = format!("the plugin `{}`", self.name());
        self.builder.add_intents(intents, source);
        self
    }

    /// Adds another plugin, like [`ClientBuilder::plugin`]: its `build`
    /// runs at once, before the rest of this plugin's.
    pub fn plugin(&mut self, plugin: impl Plugin) -> &mut Self {
        add(self.builder, plugin);
        self
    }

    /// Adds a closure as another plugin, like
    /// [`ClientBuilder::plugin_fn`]: it runs at once, before the rest of
    /// this plugin's `build`.
    pub fn plugin_fn(&mut self, build: impl FnOnce(&mut App<'_>) -> Result + 'static) -> &mut Self {
        add_fn(self.builder, build);
        self
    }

    /// Declares that this plugin keeps data in the client's
    /// [`Store`](crate::store::Store). If the client has none,
    /// [`ClientBuilder::build`] fails naming this plugin, instead of its
    /// handlers failing later.
    pub fn requires_store(&mut self) -> &mut Self {
        self.builder.plugins[self.index].needs_store = true;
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
    pub fn depends_on<P: Plugin>(&mut self) -> &mut Self {
        self.builder.plugins[self.index]
            .needs
            .push((TypeId::of::<P>(), core::any::type_name::<P>()));
        self
    }
}
