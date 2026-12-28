//! The interaction router: picks a handler for each command, autocomplete
//! request, component click and modal submission, and turns handler errors
//! into answers.
//!
//! Handlers return [`rda::Result`](crate::Result). On `Err`, the router's
//! error handler ([`Router::on_error`]) runs, or the default presentation
//! ([`present_error`]): a user error is shown to the user as `❌ {message}`,
//! an internal error as a generic message with a short reference. A handler
//! that returns `Ok` without answering gets a short ephemeral note, or its
//! unfilled "thinking..." placeholder removed.
//!
//! A handler that runs past its time limit (14 minutes, or what
//! `interaction_timeout` of the client's or `handler_timeout` of the HTTP
//! bot's builder says) is cancelled and treated like one that returned an
//! [`ErrorKind::HandlerTimeout`] error.
//!
//! A handler that panics 20 times within a minute is switched off for a
//! while (30 seconds, doubling on each trip, at most 15 minutes); its
//! interactions are answered with "temporarily unavailable" meanwhile, so a
//! crashing handler cannot turn every use into a silent failure.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
use std::sync::PoisonError;
use std::sync::{Arc, OnceLock};

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_base::time::Clock;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
use rda_base::time::Mono;
use rda_model::command::{CommandKind, CommandSpec};
use rda_model::id::GuildId;
use rda_model::interaction::InteractionType;
use rda_model::permissions::Permissions;

use super::autocomplete::AutocompleteCtx;
use super::command::{Command, ResponseSettings};
use super::component::Component;
use super::ctx::{Ctx, States};
use super::modal::ModalHandler;
use super::needs::{Needs, StateNeeds};
use super::notices::Notices;
use super::scope::Scope;
use super::{IncomingInteraction, InteractionCore};
use crate::error::Result;
use crate::middleware::{Chain, Invocation, Middleware, Middlewares, point};
use crate::sync::SharedFn;

mod breaker;
mod catalog;
mod dispatch;
mod error_ctx;
mod scopes;

use breaker::{BREAKER_PANICS, Breakers};
use catalog::ListedPlugin;
pub(crate) use catalog::{Catalog, Listed};
pub(crate) use dispatch::before;
use dispatch::command_type;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
use dispatch::replace_with_last;
#[cfg(feature = "test-util")]
pub use error_ctx::ErrorWatch;
pub use error_ctx::{ErrorCtx, ErrorHandler, present_error};
pub(crate) use error_ctx::{
    ErrorSource, log_handler_error, logging_installed, not_shown, present, print_to_stderr,
    run_error_handlers,
};

const UNAVAILABLE: &str = "This is temporarily unavailable. Please try again later.";

/// The metric label of what no registered handler has.
const UNKNOWN_LABEL: &str = "unknown";

const UNKNOWN: &str = "This isn't available right now.";

const EXPIRED: &str = "This menu expired.";

/// A handler the [`Router`] calls. Implemented for async closures taking an
/// [`IncomingInteraction`] and returning [`Result`].
pub trait RouteHandler: MaybeSend + MaybeSync + 'static {
    /// Handles `interaction`.
    fn call(&self, interaction: IncomingInteraction) -> BoxFuture<'static, Result>;
}

impl<F, Fut> RouteHandler for F
where
    F: Fn(IncomingInteraction) -> Fut + MaybeSend + MaybeSync + 'static,
    Fut: Future<Output = Result> + MaybeSend + 'static,
{
    fn call(&self, interaction: IncomingInteraction) -> BoxFuture<'static, Result> {
        Box::pin(self(interaction))
    }
}

type SettingsFn = Box<dyn for<'a> SharedFn<&'a IncomingInteraction, ResponseSettings>>;

type ScopesFn = Arc<dyn for<'a> SharedFn<&'a IncomingInteraction, Vec<Scope>>>;

/// The servers some commands belong to; everywhere else they do not exist.
#[derive(Debug)]
pub(crate) struct Home {
    guilds: Vec<GuildId>,
    /// The dev guild, which gets every command in a debug build.
    dev_guild: OnceLock<GuildId>,
}

impl Home {
    /// Whether the commands exist in `guild`.
    pub(crate) fn contains(&self, guild: Option<GuildId>) -> bool {
        guild.is_some_and(|guild| self.all().any(|own| own == guild))
    }

    /// The servers the bot has named.
    #[cfg(feature = "gateway")]
    pub(crate) fn named(&self) -> &[GuildId] {
        &self.guilds
    }

    /// The servers, the dev guild included.
    pub(crate) fn all(&self) -> impl Iterator<Item = GuildId> + '_ {
        self.guilds.iter().chain(self.dev_guild.get()).copied()
    }
}

/// A route: a handler, the scopes it belongs to and its panic breaker.
struct Route {
    handler: Box<dyn RouteHandler>,
    settings: Option<SettingsFn>,
    /// The command's own scopes (its groups' and its own), outermost
    /// first.
    scopes: Option<ScopesFn>,
    /// The plugin scope it was registered in.
    plugin: Option<usize>,
    /// The servers it belongs to; `None` for one that is everywhere.
    home: Option<Arc<Home>>,
    breakers: Breakers,
}

/// The route an interaction went to: what applies to it also applies to the
/// Views its handler opens, whose clicks have no route.
#[derive(Clone, Debug)]
pub(crate) struct RouteOrigin {
    /// What was used, without data of the use: `component/vote:`,
    /// `modal/vote:`, `flow/signup`, `view/my_bot::Queue`, or the command.
    pub(crate) label: String,
    /// Its scopes, outermost first.
    pub(crate) scopes: Vec<Scope>,
    /// The plugin scope it was registered in.
    pub(crate) plugin: Option<usize>,
    /// Whether its answers are ephemeral by default.
    pub(crate) ephemeral: bool,
}

impl Route {
    /// Whether it answers interactions from `guild`.
    fn serves(&self, guild: Option<GuildId>) -> bool {
        self.home.as_ref().is_none_or(|home| home.contains(guild))
    }
}

/// A plugin scope and the one it was opened in.
struct PluginScope {
    scope: Scope,
    parent: Option<usize>,
}

/// Routes interactions to handlers by command name or custom ID prefix.
///
/// The client builder and the HTTP-mode builder have one inside and offer the
/// same methods; build one yourself for the commands of a
/// [scope](super::scope).
#[must_use]
pub struct Router {
    clock: Arc<dyn Clock>,
    /// The command routes by kind and name; a kind of `None` is a handler
    /// added with [`command`](Self::command), for every kind.
    commands: HashMap<(Option<i64>, String), Arc<Route>>,
    autocomplete: HashMap<String, Arc<Route>>,
    components: Vec<(String, Arc<Route>)>,
    modals: Vec<(String, Arc<Route>)>,
    /// Gets the commands without a handler of their own.
    unknown_command: Option<Arc<Route>>,
    /// Gets their autocomplete requests.
    unknown_autocomplete: Option<Arc<Route>>,
    /// Turns the pages of the built-in `/help`.
    help_pages: Arc<Route>,
    on_error: Option<Arc<dyn ErrorHandler>>,
    specs: Vec<CommandSpec>,
    /// The definitions of the commands that belong to certain servers.
    guild_specs: Vec<(Arc<Home>, CommandSpec)>,
    /// The servers the commands registered now belong to.
    current_home: Option<Arc<Home>>,
    /// The union of the registered commands' bot permissions.
    bot_permissions: Permissions,
    states: States,
    /// What the bot's author was told already.
    notices: Arc<Notices>,
    middlewares: Middlewares,
    plugin_scopes: Vec<PluginScope>,
    /// The plugin scope new routes belong to.
    current_scope: Option<usize>,
    /// The commands that also run from messages.
    prefix_routes: Vec<Arc<super::prefix::PrefixRoute>>,
    /// The subcommands to add to groups once every command is registered.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pending_extensions: Vec<super::extend::Pending>,
    /// Every route with the settings all of its uses share, or `None`
    /// when they may differ (a group whose subcommands set their own):
    /// what a gateway proxy may defer for the workers.
    #[cfg_attr(not(feature = "redis-broker"), allow(dead_code))]
    defer_hints: Vec<(DeferTarget, Option<ResponseSettings>)>,
    /// The shared values the handlers cannot run without.
    needs: Needs,
}

/// The interactions a route answers, for [`Router::defer_hints`].
#[derive(Clone, Debug)]
#[cfg_attr(not(feature = "redis-broker"), allow(dead_code))]
enum DeferTarget {
    /// The command of this name, of this command type or of all.
    Command(Option<u8>, String),
    /// Components whose custom ID starts with this prefix.
    Component(String),
    /// Modals whose custom ID starts with this prefix.
    Modal(String),
}

impl fmt::Debug for Router {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Router")
            .field(
                "commands",
                &self
                    .commands
                    .keys()
                    .map(|(_, name)| name)
                    .collect::<Vec<_>>(),
            )
            .field("components", &self.components.len())
            .field("modals", &self.modals.len())
            .finish_non_exhaustive()
    }
}

impl Router {
    /// A router with no routes.
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            commands: HashMap::new(),
            autocomplete: HashMap::new(),
            components: Vec::new(),
            modals: Vec::new(),
            unknown_command: None,
            unknown_autocomplete: None,
            help_pages: Arc::new(Route {
                handler: Box::new(crate::builtins::turn_help_page),
                settings: None,
                scopes: None,
                plugin: None,
                home: None,
                breakers: Breakers::default(),
            }),
            on_error: None,
            specs: Vec::new(),
            guild_specs: Vec::new(),
            current_home: None,
            bot_permissions: Permissions::empty(),
            notices: Arc::default(),
            middlewares: Middlewares::default(),
            plugin_scopes: Vec::new(),
            current_scope: None,
            prefix_routes: Vec::new(),
            pending_extensions: Vec::new(),
            defer_hints: Vec::new(),
            needs: Needs::default(),
            states: {
                let mut states = States::default();
                states.insert(super::cooldown::CommandCooldowns::default());
                states.insert(super::concurrency::CommandConcurrency::default());
                states.insert(super::guild_state::GuildValues::default());
                states.insert(Catalog::default());
                states.insert(super::background::Background::default());
                #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
                states.insert(super::local::Interactor::new());
                #[cfg(feature = "cache")]
                states.insert(crate::resolve::RestMemo::default());
                states
            },
        }
    }

    /// A warning for each handler that takes a `State<T>` nothing provides.
    /// Ask once everything is registered: a plugin may add the value last.
    #[cfg(any(
        all(feature = "gateway", not(target_arch = "wasm32")),
        feature = "http-mode"
    ))]
    pub(crate) fn missing_states(&self) -> Vec<String> {
        self.needs.missing(&self.states)
    }

    /// The shared values, for event handlers.
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    pub(crate) fn states(&self) -> States {
        self.states.clone()
    }

    /// The clock of the routes.
    pub(crate) fn clock(&self) -> Arc<dyn Clock> {
        Arc::clone(&self.clock)
    }

    /// Uses `clock` instead of the one given to [`new`](Self::new).
    pub(crate) fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Provides a shared value to every handler: a
    /// [`State<T>`](super::ctx::State) command parameter, or
    /// [`Ctx::state`](super::ctx::Ctx::state). One value per type; a second
    /// value of the same type replaces the first. The value is shared, not
    /// cloned, so it does not have to be `Clone`.
    pub fn state<T: MaybeSend + MaybeSync + 'static>(mut self, value: T) -> Self {
        self.states.insert(value);
        self
    }

    /// Gives the resolver chain an [`ExternalStore`](rda_cache::ExternalStore)
    /// to ask when the local cache does not have a guild's data, before a
    /// REST request: every handler context's `resolve()` (such as
    /// [`Ctx::resolve`](super::ctx::Ctx::resolve)) and `Resolver`
    /// parameter then use it. A second call replaces the first store.
    ///
    /// A typical store is the cache projection a gateway proxy writes to
    /// Redis (`rda::redis::RedisCacheProjection`, feature `redis`), read by
    /// workers whose partitions do not hold a guild and by HTTP-mode bots,
    /// which have no gateway cache. A store that cannot answer is treated
    /// like a miss: the lookup goes on to Discord.
    ///
    /// This is not the bot's durable [`Store`](crate::store::Store) for
    /// its own state; the external store only holds Discord's guild data.
    #[cfg(feature = "cache")]
    pub fn external_store(self, store: impl rda_cache::ExternalStore) -> Self {
        self.state(crate::resolve::ExternalSource(Arc::new(store)))
    }

    /// Replaces the [`RestMemo`](crate::resolve::RestMemo) in which every
    /// handler context's `resolve()` (and `Resolver` parameter) remembers
    /// the guilds, channels and threads it had to fetch over REST because
    /// neither the local cache nor the external store had them. The
    /// default keeps them for 10 seconds, at most 1000 of each kind; when
    /// the gateway runs, the client also forgets a value as soon as an
    /// event changes it. Pass [`RestMemo::disabled`](crate::resolve::RestMemo::disabled)
    /// to ask Discord every time, or a shorter or longer time to trade
    /// requests against how old permissions computed from REST data can
    /// be.
    #[cfg(feature = "cache")]
    pub fn resolver_memo(self, memo: crate::resolve::RestMemo) -> Self {
        self.state(memo)
    }

    /// Registers `command`: routes its uses and its autocomplete requests
    /// to it and adds its definition to [`specs`](Self::specs), for command
    /// sync.
    ///
    /// Each use is first checked against the command's
    /// [`permissions_at`](Command::permissions_at) (its
    /// `user_permissions` and `bot_permissions`, a group's included),
    /// after the middleware and before the command's own checks,
    /// cooldown and concurrency limit, so a refused use costs nothing.
    ///
    /// Its autocomplete requests go through the same permissions (and the
    /// command's `check` functions) first, unless the focused option
    /// opted out (see [`Command::autocomplete_checks_at`]); a refused
    /// request gets no suggestions. Cooldowns and concurrency limits do
    /// not apply to autocomplete.
    ///
    /// The command's [scopes](Command::scopes_at) (its own error handler
    /// and middleware, and its groups') apply to its uses; its error
    /// handlers also get the errors of its autocomplete requests.
    pub fn register(mut self, command: impl Command) -> Self {
        // On wasm32 a command need not be `Send`: everything runs on the
        // one JavaScript thread.
        #[cfg_attr(target_arch = "wasm32", allow(clippy::arc_with_non_send_sync))]
        let command = Arc::new(command);
        self.add_command(command, Vec::new());
        self
    }

    /// [`register`](Self::register)s `command`, whose subcommands
    /// `extensions` came from elsewhere.
    fn add_command(&mut self, command: Arc<dyn Command>, extensions: Vec<super::extend::Added>) {
        let spec = command.spec();
        let name = spec.name().to_owned();
        let kind = i64::from(spec.kind().value());
        // A group's subcommands may each set their own.
        let fixed = (!spec.has_subcommands()).then(|| command.settings());
        let target = DeferTarget::Command(Some(spec.kind().value()), name.clone());
        let slash = spec.kind() == CommandKind::Slash;
        #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
        let audience = super::local::Audience::of(&spec);
        self.bot_permissions |= command.all_bot_permissions();
        if let Ok(catalog) = self.states.get::<Catalog>() {
            let mut listed = Listed::new(Arc::clone(&command), self.current_scope);
            listed.extensions = extensions
                .iter()
                .map(|added| (added.name.clone(), added.scope))
                .collect();
            listed.home.clone_from(&self.current_home);
            catalog.write().push(listed);
        }
        let prefix_only = command.is_prefix_only();
        let mut needs = StateNeeds::of(if slash && !prefix_only {
            format!("/{name}")
        } else {
            name.clone()
        });
        command.needs_states(&mut needs);
        self.needs
            .add(needs, |path| format!("the command `{path}`"));
        if !prefix_only {
            match &self.current_home {
                Some(home) => self.guild_specs.push((Arc::clone(home), spec)),
                None => self.specs.push(spec),
            }
        }
        if let Some(spec) = command.prefix() {
            let for_prefix = Arc::clone(&command);
            self.prefix_routes
                .push(Arc::new(super::prefix::PrefixRoute {
                    spec,
                    prefix_only,
                    permissions: command.permissions(),
                    ephemeral: command.settings().ephemeral.unwrap_or(false),
                    scope: command.scope(),
                    plugin: self.current_scope,
                    home: self.current_home.clone(),
                    subcommands: command.prefix_subcommands(),
                    extensions: extensions
                        .into_iter()
                        .map(|added| (added.name, added.scopes))
                        .collect(),
                    call: Box::new(move |ctx| for_prefix.call_prefix(ctx)),
                }));
        }
        if prefix_only {
            // Discord never sends an interaction for it.
            return;
        }
        self.defer_hints.push((target, fixed));
        let for_autocomplete = Arc::clone(&command);
        let for_settings = Arc::clone(&command);
        let for_scopes = Arc::clone(&command);
        let scopes: ScopesFn =
            Arc::new(move |interaction: &IncomingInteraction| for_scopes.scopes_at(interaction, 0));
        // The permission built-ins run on autocomplete too (innermost,
        // like on a use), unless the focused option opted out; a refusal
        // is an empty list.
        let mut autocomplete = self.route(move |interaction: IncomingInteraction| {
            if for_autocomplete.autocomplete_checks_at(&interaction, 0)
                && let Err(error) = for_autocomplete
                    .permissions_at(&interaction, 0)
                    .check(&interaction)
            {
                return Box::pin(async move {
                    super::autocomplete::withhold_suggestions(&interaction, error).await?;
                    Ok(())
                }) as BoxFuture<'static, Result>;
            }
            for_autocomplete.autocomplete(interaction)
        });
        autocomplete.scopes = Some(Arc::clone(&scopes));
        autocomplete.home.clone_from(&self.current_home);
        // discord: interactions/application-commands.mdx, "Application
        // Command Structure": only CHAT_INPUT commands have options, so
        // only they autocomplete; the requests are keyed by name, and a
        // context menu command of the same name must not take the slash
        // command's place.
        if slash {
            self.autocomplete
                .insert(name.clone(), Arc::new(autocomplete));
        }
        let route = Route {
            handler: Box::new(move |interaction: IncomingInteraction| {
                // Discord sends no use that the definition does not allow.
                #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
                if interaction.responder.is_local()
                    && let Err(error) = audience.check(&interaction.payload)
                {
                    return Box::pin(async move { Err(error) }) as BoxFuture<'static, Result>;
                }
                if let Err(error) = command.permissions_at(&interaction, 0).check(&interaction) {
                    return Box::pin(async move { Err(error) }) as BoxFuture<'static, Result>;
                }
                command.call(interaction)
            }),
            settings: Some(Box::new(move |interaction: &IncomingInteraction| {
                for_settings.settings_at(interaction, 0)
            })),
            scopes: Some(scopes),
            plugin: self.current_scope,
            home: self.current_home.clone(),
            breakers: Breakers::default(),
        };
        self.commands.insert((Some(kind), name), Arc::new(route));
    }

    /// Every registered command.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn registered_commands(&self) -> Vec<Arc<dyn Command>> {
        let catalog = self.states.get::<Catalog>();
        let listed = catalog.map(|catalog| catalog.listed()).unwrap_or_default();
        listed.into_iter().map(|listed| listed.command).collect()
    }

    /// Adds `command` as a subcommand of the slash command `group` when the
    /// bot is built; see `App::extend_group`.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn extend_group(&mut self, group: &str, command: Arc<dyn Command>) {
        self.pending_extensions.push(super::extend::Pending {
            group: group.to_owned(),
            command,
            owner: self.owner(),
        });
    }

    /// Adds the subcommands of [`extend_group`](Self::extend_group) to their
    /// groups, now that every command is registered.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn apply_extensions(&mut self, problems: &mut Vec<String>) {
        let Ok(catalog) = self.states.get::<Catalog>() else {
            return;
        };
        let pending = std::mem::take(&mut self.pending_extensions);
        for (group, added) in super::extend::by_group(pending) {
            let is_group = |spec: &CommandSpec| {
                spec.kind() == CommandKind::Slash && spec.name() == group.as_str()
            };
            let listed = catalog.listed();
            let found = listed.iter().position(|listed| is_group(&listed.spec));
            let Some(place) = found else {
                problems.extend(super::extend::missing(&group, &added));
                continue;
            };
            let base = &listed[place];
            let around = self.scope_path(base.scope);
            let added: Vec<super::extend::Added> = added
                .into_iter()
                .map(|pending| super::extend::Added {
                    name: pending.command.spec().name().to_owned(),
                    // The scopes the group is in as well already apply.
                    scopes: self
                        .scope_path(pending.owner.scope)
                        .into_iter()
                        .filter(|index| !around.contains(index))
                        .map(|index| self.plugin_scopes[index].scope.clone())
                        .collect(),
                    scope: pending.owner.scope,
                    owner: pending.owner,
                    command: pending.command,
                })
                .collect();
            let owner = self.owner_of(base.scope);
            let added = super::extend::check(&*base.command, owner, added, problems);
            if added.is_empty() {
                continue;
            }
            catalog
                .extensions
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .add(&group, &added);
            let extended = Arc::new(super::extend::Extended::new(
                Arc::clone(&base.command),
                added.clone(),
            ));
            // Registered again in the group's place, so the order stays.
            let spec = self.specs.iter().position(is_group);
            let hint = self.defer_hints.iter().position(|(target, _)| {
                matches!(target, DeferTarget::Command(Some(1), name) if *name == group)
            });
            let prefix = base.command.prefix().and_then(|base| {
                self.prefix_routes
                    .iter()
                    .position(|route| route.spec.name == base.name)
            });
            let outer = self.enter_scope(base.scope);
            self.add_command(extended, added);
            self.enter_scope(outer);
            replace_with_last(&mut catalog.write(), Some(place));
            replace_with_last(&mut self.specs, spec);
            replace_with_last(&mut self.defer_hints, hint);
            replace_with_last(&mut self.prefix_routes, prefix);
        }
    }

    /// Registers a routed `component` (from `#[rda::component]`): clicks
    /// whose custom ID starts with its template's static prefix reach it.
    /// When several prefixes match, the longest wins.
    pub fn register_component(mut self, component: impl Component) -> Self {
        let prefix = component.prefix();
        let mut needs = StateNeeds::of(prefix);
        component.needs_states(&mut needs);
        self.needs
            .add(needs, |path| format!("the component `{path}`"));
        let (settings, scope) = (component.settings(), component.scope());
        self.defer_hints
            .push((DeferTarget::Component(prefix.into()), Some(settings)));
        let route = self.routed(settings, scope, move |interaction: IncomingInteraction| {
            component.call(interaction)
        });
        self.components.push((prefix.into(), Arc::new(route)));
        self
    }

    /// Registers a routed form handler (from `#[rda::modal]`): submissions
    /// whose custom ID starts with its template's static prefix reach it.
    pub fn register_modal(mut self, handler: impl ModalHandler) -> Self {
        let prefix = handler.prefix();
        let mut needs = StateNeeds::of(prefix);
        handler.needs_states(&mut needs);
        self.needs.add(needs, |path| format!("the modal `{path}`"));
        let (settings, scope) = (handler.settings(), handler.scope());
        self.defer_hints
            .push((DeferTarget::Modal(prefix.into()), Some(settings)));
        let route = self.routed(settings, scope, move |interaction: IncomingInteraction| {
            handler.call(interaction)
        });
        self.modals.push((prefix.into(), Arc::new(route)));
        self
    }

    /// The route of a component or form handler with its own `settings` and
    /// `scope`.
    fn routed(
        &self,
        settings: ResponseSettings,
        scope: Scope,
        handler: impl RouteHandler,
    ) -> Route {
        let mut route = self.route(handler);
        route.settings = Some(Box::new(move |_: &IncomingInteraction| settings));
        if !scope.is_empty() {
            route.scopes = Some(Arc::new(move |_: &IncomingInteraction| vec![scope.clone()]));
        }
        route
    }

    /// Replaces every command definition with `change(definition)`; the
    /// client uses it to add translations.
    #[cfg_attr(not(feature = "i18n"), allow(dead_code))]
    pub(crate) fn map_specs(&mut self, mut change: impl FnMut(CommandSpec) -> CommandSpec) {
        let before = std::mem::take(&mut self.specs);
        self.specs = before.iter().cloned().map(&mut change).collect();
        if let Ok(catalog) = self.states.get::<Catalog>() {
            for listed in catalog.write().iter_mut() {
                // Each command is changed once: `change` may count or
                // collect them. The catalog also holds the prefix-only
                // commands, which `specs` leaves out.
                let place = before.iter().position(|spec| {
                    spec.kind() == listed.spec.kind() && spec.name() == listed.spec.name()
                });
                listed.spec = match place {
                    Some(place) => self.specs[place].clone(),
                    None => change(listed.spec.clone()),
                };
                for (_, spec) in &mut self.guild_specs {
                    if spec.kind() == listed.spec.kind() && spec.name() == listed.spec.name() {
                        *spec = listed.spec.clone();
                    }
                }
            }
        }
    }

    /// What a gateway proxy may defer for the workers running this router,
    /// with `fallback` for the settings no route sets: each route's
    /// automatic defer, as the worker would send it. A group whose
    /// subcommands may set their own is never deferred by the proxy.
    #[cfg(feature = "redis-broker")]
    pub(crate) fn defer_registry(
        &self,
        fallback: ResponseSettings,
    ) -> rda_redis::broker::claims::DeferRegistry {
        use super::command::Defer;
        use rda_model::interaction::ApplicationCommandType;
        use rda_redis::broker::claims::{DeferMode, DeferRegistry};
        let mut registry = DeferRegistry::new();
        for (target, settings) in &self.defer_hints {
            let mode = match settings.map(|settings| settings.or(fallback)) {
                None => DeferMode::Off,
                Some(settings) => {
                    let ephemeral = settings.ephemeral == Some(true);
                    match settings.defer {
                        Some(Defer::Auto) => DeferMode::auto(ephemeral),
                        Some(Defer::Ephemeral) => DeferMode::auto(true),
                        Some(Defer::Reply) => DeferMode::reply(ephemeral),
                        _ => DeferMode::Off,
                    }
                }
            };
            match target {
                DeferTarget::Command(kind, name) => {
                    let kind = kind.map(|kind| ApplicationCommandType::from_value(kind.into()));
                    registry.command(kind, name, mode);
                }
                DeferTarget::Component(prefix) => registry.component(prefix, mode),
                DeferTarget::Modal(prefix) => registry.modal(prefix, mode),
            }
        }
        registry
    }

    /// The custom ID prefixes of the component and modal routes, each
    /// with `"component"` or `"modal"`, for the setup checks.
    pub(crate) fn custom_id_prefixes(&self) -> impl Iterator<Item = (&'static str, &str)> {
        let components = self
            .components
            .iter()
            .map(|(prefix, _)| ("component", prefix.as_str()));
        let modals = self
            .modals
            .iter()
            .map(|(prefix, _)| ("modal", prefix.as_str()));
        components.chain(modals)
    }

    /// Registers with `add` the commands that belong to `guilds` alone.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn in_guilds(
        mut self,
        mut guilds: Vec<GuildId>,
        add: impl FnOnce(Self) -> Self,
    ) -> Self {
        guilds.sort_unstable();
        guilds.dedup();
        self.current_home = Some(Arc::new(Home {
            guilds,
            dev_guild: OnceLock::new(),
        }));
        let mut router = add(self);
        router.current_home = None;
        router
    }

    /// The definitions of the commands that belong to certain servers.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn guild_specs(&self) -> &[(Arc<Home>, CommandSpec)] {
        &self.guild_specs
    }

    /// Makes the commands that belong to certain servers work in the dev
    /// guild too.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn add_dev_guild(&self, guild: GuildId) {
        let specs = self.guild_specs.iter().map(|(home, _)| home);
        // Commands that are used through messages only have no definition.
        let prefixed = self.prefix_routes.iter();
        for home in specs.chain(prefixed.filter_map(|route| route.home.as_ref())) {
            if !home.guilds.contains(&guild) {
                let _ = home.dev_guild.set(guild);
            }
        }
    }

    /// Whether commands without a handler of their own are handled.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn handles_unknown_commands(&self) -> bool {
        self.unknown_command.is_some()
    }

    /// The registered commands that also run from messages.
    pub(crate) fn prefix_routes(&self) -> &[Arc<super::prefix::PrefixRoute>] {
        &self.prefix_routes
    }

    /// The definitions of the registered [`Command`]s, to pass to
    /// [`Http::sync_commands`](rda_http::client::Http::sync_commands).
    pub fn specs(&self) -> &[CommandSpec] {
        &self.specs
    }

    /// Every permission the registered commands may need the bot to have:
    /// the union of their
    /// [`all_bot_permissions`](Command::all_bot_permissions), subcommands
    /// included. Request it in the bot's invite link to ask for no more
    /// than the commands use; see
    /// [`PermissionsExt::from_commands`](crate::ext::PermissionsExt::from_commands)
    /// for the same without a router.
    ///
    /// Handlers added with [`command`](Self::command) declare nothing, so
    /// they add nothing.
    pub fn bot_permissions(&self) -> Permissions {
        self.bot_permissions
    }

    /// Handles the command `name`, of every kind (slash and context
    /// menu). A command [registered](Self::register) under the same name
    /// takes the uses of its own kind instead.
    pub fn command(mut self, name: impl Into<String>, handler: impl RouteHandler) -> Self {
        let route = Arc::new(self.route(handler));
        let name = name.into();
        self.defer_hints.push((
            DeferTarget::Command(None, name.clone()),
            Some(ResponseSettings::new()),
        ));
        self.commands.insert((None, name), route);
        self
    }

    /// Handles the commands that have no handler of their own, such as those
    /// a server made for itself; see
    /// `ClientBuilder::unknown_command`. A second call replaces the first.
    ///
    /// Without it such a command is answered with "This isn't available
    /// right now.", and logged as a warning the first time.
    pub fn unknown_command<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(Ctx) -> Fut + MaybeSend + MaybeSync + 'static,
        Fut: Future<Output = Result> + MaybeSend + 'static,
    {
        let handler = Arc::new(handler);
        let route = self.route(move |interaction: IncomingInteraction| {
            let handler = Arc::clone(&handler);
            async move { handler(Ctx::new(interaction)?).await }
        });
        self.unknown_command = Some(Arc::new(route));
        self
    }

    /// Suggests values for the options of commands that have no handler of
    /// their own; see `ClientBuilder::unknown_autocomplete`. A second call
    /// replaces the first.
    ///
    /// Without it nothing is suggested for such a command.
    pub fn unknown_autocomplete<F, Fut>(mut self, completer: F) -> Self
    where
        F: Fn(AutocompleteCtx, String) -> Fut + MaybeSend + MaybeSync + 'static,
        Fut: Future + MaybeSend + 'static,
        Fut::Output: super::autocomplete::IntoSuggestions,
    {
        let completer = Arc::new(completer);
        let route = self.route(move |interaction: IncomingInteraction| {
            let completer = Arc::clone(&completer);
            async move {
                let ctx = AutocompleteCtx::new(interaction)?;
                let typed = ctx.focused().raw;
                let suggestions = super::autocomplete::IntoSuggestions::try_into_suggestions(
                    completer(ctx.clone(), typed).await,
                )?;
                super::autocomplete::suggest(&ctx.interaction().responder, suggestions).await?;
                Ok(())
            }
        });
        self.unknown_autocomplete = Some(Arc::new(route));
        self
    }

    /// Handles autocomplete requests of the command `name`.
    pub fn autocomplete(mut self, name: impl Into<String>, handler: impl RouteHandler) -> Self {
        let route = Arc::new(self.route(handler));
        self.autocomplete.insert(name.into(), route);
        self
    }

    /// Handles component clicks whose custom ID starts with `prefix`; the
    /// longest matching prefix wins.
    pub fn component(mut self, prefix: impl Into<String>, handler: impl RouteHandler) -> Self {
        let route = Arc::new(self.route(handler));
        let prefix = prefix.into();
        self.defer_hints.push((
            DeferTarget::Component(prefix.clone()),
            Some(ResponseSettings::new()),
        ));
        self.components.push((prefix, route));
        self
    }

    /// Handles modal submissions whose custom ID starts with `prefix`; the
    /// longest matching prefix wins.
    pub fn modal(mut self, prefix: impl Into<String>, handler: impl RouteHandler) -> Self {
        let route = Arc::new(self.route(handler));
        let prefix = prefix.into();
        self.defer_hints.push((
            DeferTarget::Modal(prefix.clone()),
            Some(ResponseSettings::new()),
        ));
        self.modals.push((prefix, route));
        self
    }

    /// Sets the global error handler, replacing an earlier one. It gets
    /// the errors of every route after the error handlers of the route's
    /// command, groups and plugin have handed them on, and before the
    /// default presentation ([`present_error`]). See
    /// [`scope`](super::scope) for the whole chain.
    pub fn on_error(mut self, handler: impl ErrorHandler) -> Self {
        self.on_error = Some(Arc::new(handler));
        self
    }

    /// Whether a global error handler is set.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn has_error_handler(&self) -> bool {
        self.on_error.is_some()
    }

    /// A route for `handler` in the current plugin scope.
    fn route(&self, handler: impl RouteHandler) -> Route {
        Route {
            handler: Box::new(handler),
            settings: None,
            scopes: None,
            plugin: self.current_scope,
            home: None,
            breakers: Breakers::default(),
        }
    }

    /// The error handlers for a route in `scopes`, the innermost first and
    /// the global one last.
    pub(crate) fn error_handlers(&self, scopes: &[Scope]) -> Vec<Arc<dyn ErrorHandler>> {
        scopes
            .iter()
            .rev()
            .filter_map(|scope| scope.error_handler().cloned())
            .chain(self.on_error.clone())
            .collect()
    }

    /// Adds a middleware, after the ones of its point added so far: a
    /// [`middleware::command`](crate::middleware::command),
    /// [`component`](crate::middleware::component),
    /// [`modal`](crate::middleware::modal),
    /// [`autocomplete`](crate::middleware::autocomplete),
    /// [`interaction`](crate::middleware::interaction) or
    /// [`outgoing`](crate::middleware::outgoing) one, or your own
    /// [`Middleware`] type. See the [`middleware`](crate::middleware)
    /// module for the order and how a middleware stops a call.
    ///
    /// Event middleware ([`point::Event`]) only run when the router is
    /// part of a [`Client`]: register them with
    /// [`ClientBuilder::middleware`].
    ///
    #[cfg_attr(feature = "gateway", doc = "[`Client`]: crate::client::Client")]
    #[cfg_attr(not(feature = "gateway"), doc = "[`Client`]: crate#feature-flags")]
    #[cfg_attr(
        feature = "gateway",
        doc = "[`ClientBuilder::middleware`]: crate::client::ClientBuilder::middleware"
    )]
    #[cfg_attr(
        not(feature = "gateway"),
        doc = "[`ClientBuilder::middleware`]: crate#feature-flags"
    )]
    pub fn middleware<I: Invocation>(mut self, middleware: impl Middleware<I>) -> Self {
        self.middlewares.add(middleware);
        self
    }

    /// The registered middleware of point `I`.
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    pub(crate) fn middleware_chain<I: Invocation>(&self) -> Chain<I> {
        self.middlewares.chain()
    }

    /// The chain of point `I` for a route in `scopes`: the global
    /// middleware first (outermost), then each scope's.
    pub(crate) fn chain<I: crate::middleware::ScopedInvocation>(
        &self,
        scopes: &[Scope],
    ) -> Chain<I> {
        Chain::concat(
            std::iter::once(self.middlewares.chain::<I>())
                .chain(scopes.iter().map(Scope::chain::<I>)),
        )
    }

    /// Makes `interaction`'s responder pass its replies through the
    /// global outgoing middleware and those of `scopes`, the global ones
    /// outermost. Only the first call per interaction counts.
    fn attach_outgoing(&self, interaction: &IncomingInteraction, scopes: &[Scope]) {
        let chain = Chain::concat(
            std::iter::once(self.middlewares.chain::<point::Outgoing>())
                .chain(scopes.iter().map(Scope::chain::<point::Outgoing>)),
        );
        if !chain.is_empty() {
            interaction.responder.set_outgoing(chain);
        }
    }

    /// The `handler` label of the route `core` goes to, without a
    /// subcommand: the command's name, or the registered custom ID prefix of a component or modal
    /// (never the whole custom ID, which may carry data), or `unknown`, also
    /// for the commands [`unknown_command`](Self::unknown_command) gets.
    fn metric_label(&self, core: &InteractionCore) -> String {
        let by_prefix = |routes: &[(String, Arc<Route>)]| {
            let custom_id = core.custom_id.as_deref()?;
            routes
                .iter()
                .map(|(prefix, _)| prefix)
                .filter(|prefix| custom_id.starts_with(prefix.as_str()))
                .max_by_key(|prefix| prefix.len())
                .cloned()
        };
        let label = match core.kind {
            // A name without a handler of its own was chosen by a server, and
            // there can be any number of those.
            InteractionType::ApplicationCommand => core.name.clone().filter(|name| {
                let mut key = (Some(command_type(core)), name.clone());
                let registered = self.commands.contains_key(&key);
                key.0 = None;
                registered || self.commands.contains_key(&key)
            }),
            InteractionType::ApplicationCommandAutocomplete => core
                .name
                .clone()
                .filter(|name| self.autocomplete.contains_key(name)),
            InteractionType::MessageComponent => by_prefix(&self.components)
                .or_else(|| is_help_page(core).then(|| crate::builtins::HELP_PAGES.to_owned())),
            InteractionType::ModalSubmit => by_prefix(&self.modals),
            _ => None,
        };
        label.unwrap_or_else(|| UNKNOWN_LABEL.to_owned())
    }

    /// Whether each handler whose panic breaker ever opened has it open at
    /// `now`, by the handler's metric label, for `rda_handler_circuit_open`.
    /// A label shared by several routes (a command and its autocomplete)
    /// is open while any of them is. Handlers whose breaker never opened
    /// are left out.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn circuits(&self, now: Mono) -> Vec<(String, bool)> {
        let routes = self
            .commands
            .values()
            .chain(self.autocomplete.values())
            .chain(self.components.iter().map(|(_, route)| route))
            .chain(self.modals.iter().map(|(_, route)| route))
            .chain(&self.unknown_command)
            .chain(&self.unknown_autocomplete);
        let mut circuits: Vec<(String, bool)> = Vec::new();
        for route in routes {
            for breaker in route.breakers.lock().values() {
                let Some(label) = &breaker.label else {
                    continue;
                };
                let open = breaker.is_open(now);
                match circuits.iter_mut().find(|(known, _)| known == label) {
                    Some((_, known)) => *known |= open,
                    None => circuits.push((label.clone(), open)),
                }
            }
        }
        circuits
    }

    fn find(&self, core: &InteractionCore) -> Option<Arc<Route>> {
        let by_prefix = |routes: &[(String, Arc<Route>)]| {
            let custom_id = core.custom_id.as_deref()?;
            routes
                .iter()
                .filter(|(prefix, _)| custom_id.starts_with(prefix.as_str()))
                .max_by_key(|(prefix, _)| prefix.len())
                .map(|(_, route)| Arc::clone(route))
        };
        match core.kind {
            InteractionType::ApplicationCommand => {
                // A slash command and a context menu command may share a
                // name, so the kind picks the route; a handler added by
                // name alone takes what no registered command does.
                let mut key = (Some(command_type(core)), core.name.clone()?);
                // A server may have made a command of its own with the name
                // of one that belongs to another server.
                if let Some(route) = self.commands.get(&key)
                    && route.serves(core.guild_id)
                {
                    return Some(Arc::clone(route));
                }
                key.0 = None;
                let named = self.commands.get(&key);
                named.or(self.unknown_command.as_ref()).cloned()
            }
            InteractionType::ApplicationCommandAutocomplete => {
                let named = self.autocomplete.get(core.name.as_deref()?);
                let named = named.filter(|route| route.serves(core.guild_id));
                named.or(self.unknown_autocomplete.as_ref()).cloned()
            }
            InteractionType::MessageComponent => by_prefix(&self.components)
                .or_else(|| is_help_page(core).then(|| Arc::clone(&self.help_pages))),
            InteractionType::ModalSubmit => by_prefix(&self.modals),
            _ => None,
        }
    }
}

/// Whether `core` is a click on a confirmation or on pages. No handler has
/// those buttons, so the prompt is over.
fn is_prompt(core: &InteractionCore) -> bool {
    core.kind == InteractionType::MessageComponent
        && core
            .custom_id
            .as_deref()
            .is_some_and(|id| id.starts_with("rda:confirm:") || id.starts_with("rda:page:"))
}

/// Whether `core` is a click on the pages of the built-in `/help`.
fn is_help_page(core: &InteractionCore) -> bool {
    core.custom_id
        .as_deref()
        .is_some_and(|id| id.starts_with(crate::builtins::HELP_PAGES))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;
    use crate::interaction::router::breaker::Breaker;
    use crate::interaction::router::error_ctx::stderr_report;

    fn at(secs: u64) -> Mono {
        Mono::from_nanos(secs * 1_000_000_000)
    }

    #[test]
    fn mapped_definitions_stay_with_their_commands() {
        use super::super::builder::CommandBuilder;
        use super::super::ctx::Ctx;

        struct PrefixOnly;
        impl Command for PrefixOnly {
            fn spec(&self) -> CommandSpec {
                CommandBuilder::slash("whisper", "Tells a secret")
                    .handler(async |_: Ctx| Ok(()))
                    .spec()
            }
            fn is_prefix_only(&self) -> bool {
                true
            }
            fn call(&self, _: IncomingInteraction) -> BoxFuture<'static, Result> {
                Box::pin(async { Ok(()) })
            }
        }

        let roll = CommandBuilder::slash("roll", "Rolls a die").handler(async |_: Ctx| Ok(()));
        let mut router = Router::new(Arc::new(rda_rt::tokio::RealClock::new()))
            .state(Catalog::default())
            .register(PrefixOnly)
            .register(roll);
        let mut mapped = Vec::new();
        router.map_specs(|spec| {
            mapped.push(spec.name().to_owned());
            spec
        });
        mapped.sort();
        assert_eq!(mapped, ["roll", "whisper"], "each once, as help shows both");
        let catalog = router.states.get::<Catalog>().unwrap();
        for listed in catalog.read().iter() {
            assert_eq!(listed.spec.name(), listed.command.spec().name());
        }
    }

    #[test]
    fn the_names_servers_choose_are_no_metric_labels() {
        use super::super::builder::CommandBuilder;
        use super::super::ctx::Ctx;

        let handler = async |_: Ctx| Ok(());
        let router = Router::new(Arc::new(rda_rt::tokio::RealClock::new()))
            .register(CommandBuilder::slash("ban", "Bans").handler(handler))
            .unknown_command(handler);
        let label = |name: &str| {
            let payload = serde_json::json!({
                "id": "1", "application_id": "2", "type": 2, "token": "t", "version": 1,
                "data": {"id": "3", "name": name, "type": 1}
            });
            let raw: rda_model::raw::RawValue = serde_json::from_value(payload).unwrap();
            let (core, _) = InteractionCore::parse(&raw).unwrap();
            router.metric_label(&core)
        };
        assert_eq!(label("ban"), "ban");
        assert_eq!(label("rules-of-server-1"), "unknown");
    }

    #[cfg(feature = "redis-broker")]
    #[test]
    fn the_defer_registry_mirrors_each_routes_automatic_defer() {
        use super::super::builder::{CommandBuilder, GroupBuilder};
        use super::super::command::Defer;
        use super::super::ctx::Ctx;
        use rda_model::interaction::{ApplicationCommandType, InteractionType};
        use rda_redis::broker::claims::{ClaimHolder, InteractionFacts};

        let handler = async |_: Ctx| Ok(());
        let raw = |_: IncomingInteraction| async { Ok(()) };
        let router = Router::new(Arc::new(rda_rt::tokio::RealClock::new()))
            .register(CommandBuilder::slash("stats", "Shows the stats").handler(handler))
            .register(
                CommandBuilder::slash("secret", "Tells a secret")
                    .ephemeral()
                    .handler(handler),
            )
            .register(
                CommandBuilder::slash("form", "Opens a form")
                    .defer(Defer::Off)
                    .handler(handler),
            )
            .register(
                GroupBuilder::new("config", "Changes the settings")
                    .subcommand(CommandBuilder::slash("show", "Shows them").handler(handler))
                    .build(),
            )
            .component("vote:", raw);
        let registry = router.defer_registry(ResponseSettings::new().defer(Defer::Auto));
        let decide = |kind: u8, name: Option<&str>, custom_id: Option<&str>| {
            let mut facts = InteractionFacts::new(InteractionType::from_value(kind.into()));
            facts.command_type = Some(ApplicationCommandType::Chat);
            facts.name = name;
            facts.custom_id = custom_id;
            facts.has_message = kind == 3;
            registry.defer_for(&facts)
        };
        let public = Some(ClaimHolder::deferred(false));
        assert_eq!(decide(2, Some("stats"), None), public);
        assert_eq!(
            decide(2, Some("secret"), None),
            Some(ClaimHolder::deferred(true))
        );
        assert_eq!(decide(2, Some("form"), None), None);
        // A group's subcommands may each set their own.
        assert_eq!(decide(2, Some("config"), None), None);
        assert_eq!(
            decide(3, None, Some("vote:1")),
            Some(ClaimHolder::DeferredUpdate)
        );

        // With the worker's automatic defer off, nothing is deferred.
        let off = router.defer_registry(ResponseSettings::new().defer(Defer::Off));
        let mut facts = InteractionFacts::new(InteractionType::ApplicationCommand);
        facts.name = Some("stats");
        assert_eq!(off.defer_for(&facts), None);
    }

    #[test]
    fn a_breaker_opens_on_the_twentieth_panic_and_closes_after_its_cooldown() {
        let mut breaker = Breaker::default();
        for _ in 1..BREAKER_PANICS {
            assert!(!breaker.record_panic(at(1), "crash"));
        }
        assert!(breaker.label.is_none(), "not labelled before a trip");
        assert!(breaker.record_panic(at(1), "crash"), "the 20th opens it");
        assert!(breaker.is_open(at(30)));
        assert!(!breaker.close_if_over(at(30)), "still cooling down");
        assert!(breaker.close_if_over(at(31)));
        assert!(!breaker.close_if_over(at(32)), "closed once");
        assert_eq!(breaker.label.as_deref(), Some("crash"));
    }

    #[test]
    fn a_breaker_forgets_its_trips_after_a_quiet_hour() {
        let mut breaker = Breaker::default();
        let mut trip = |now: u64| {
            for _ in 0..BREAKER_PANICS {
                breaker.record_panic(at(now), "crash");
            }
            breaker.open_until
        };
        assert_eq!(trip(0), Some(at(30)));
        assert_eq!(trip(100), Some(at(160)), "the second trip doubles it");
        assert_eq!(
            trip(100 + 3600),
            Some(at(100 + 3600 + 30)),
            "an hour later it starts from the shortest cooldown again"
        );
    }

    /// A subscriber that drops everything, to stand for an installed one.
    struct Installed;

    impl tracing::Subscriber for Installed {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            false
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, _: &tracing::Event<'_>) {}
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    #[test]
    fn stderr_reports_only_stand_in_for_a_missing_subscriber() {
        // No test in this binary installs a global subscriber.
        assert!(!logging_installed());
        tracing::subscriber::with_default(Installed, || assert!(logging_installed()));
    }

    #[test]
    fn a_stderr_report_names_the_handler_the_reference_and_every_cause() {
        let io = std::io::Error::other("connection reset");
        let error = Error::from(io).context("loading the profile");
        let reference = error.reference();
        let text = stderr_report("profile", &reference, &error);
        let mut lines = text.lines();
        assert_eq!(
            lines.next(),
            Some(
                format!(
                    "rda: the handler `profile` failed (ref {reference}): \
                     loading the profile: connection reset"
                )
                .as_str()
            )
        );
        assert_eq!(
            lines.next(),
            Some(format!("  what to do: {}", error.docs_url()).as_str())
        );
        assert!(lines.next().unwrap().contains("rda::telemetry::init()"));
        assert_eq!(lines.next(), None);

        #[derive(Debug)]
        struct Outer(std::io::Error);
        impl fmt::Display for Outer {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("the query failed")
            }
        }
        impl std::error::Error for Outer {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }
        let error = Error::from(Outer(std::io::Error::other("timed out")));
        let text = stderr_report("stats", &error.reference(), &error);
        assert!(
            text.contains("): the query failed\n  caused by: timed out\n  what to do: "),
            "{text}"
        );
    }

    #[test]
    #[cfg(feature = "gateway")]
    fn circuits_list_the_handlers_whose_breaker_opened() {
        async fn crash(_: IncomingInteraction) -> Result {
            Ok(())
        }
        let clock: Arc<dyn Clock> = Arc::new(rda_rt::test::TestClock::new(
            rda_base::time::Wall::from_unix_millis(0),
        ));
        let router = Router::new(clock)
            .command("crash", crash)
            .command("fine", crash)
            .component("vote:", crash);
        assert!(router.circuits(at(0)).is_empty());
        let route = router.commands.get(&(None, "crash".to_owned())).unwrap();
        for _ in 0..BREAKER_PANICS {
            let _ = route.breakers.record_panic("", at(1), "crash");
        }
        assert_eq!(router.circuits(at(2)), [("crash".to_owned(), true)]);
        // Closed again, but still listed, so the gauge goes back to 0.
        assert_eq!(router.circuits(at(60)), [("crash".to_owned(), false)]);
    }
}
