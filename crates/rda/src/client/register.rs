//! What a builder and its plugins add to a bot.

use std::future::Future;
use std::sync::Arc;

#[cfg(feature = "http-mode")]
use rda_base::time::Clock;
use rda_model::gateway::Intents;
use rda_model::id::GuildId;
#[cfg(feature = "http-mode")]
use rda_model::secret::Token;

#[cfg(feature = "http-mode")]
use super::Client;
#[cfg(any(feature = "gateway", feature = "flows"))]
use super::views_signer;
use super::{ClientBuilder, Stopped, task_store_warning};
use crate::error::Result;
use crate::event::{Event, EventFn};
use crate::interaction::router::Router;
#[cfg(feature = "http-mode")]
use crate::setup::Registered;
use crate::setup::{IntoCommands, IntoComponents, IntoModals, Prefix, What};

/// The registration steps the builder's methods and a plugin's
/// [`App`](crate::plugin::App) share, so both register the same way.
impl ClientBuilder {
    /// Replaces the router with `change(router)`.
    pub(super) fn change_router(&mut self, change: impl FnOnce(Router) -> Router) {
        let empty = Router::new(Arc::clone(&self.clock));
        let router = std::mem::replace(&mut self.router, empty);
        self.router = change(router);
    }

    /// Adds `plugin` to the parts of a bot without a gateway, by way of a
    /// client builder that is never built.
    #[cfg(feature = "http-mode")]
    pub(crate) fn plugin_for_http(
        parts: HttpParts,
        clock: &Arc<dyn Clock>,
        plugin: impl crate::plugin::Plugin,
    ) -> HttpParts {
        // Never sent: no client is built from it.
        let Ok(token) = Token::new("http-mode") else {
            return parts;
        };
        let mut builder = Client::builder(token);
        builder.clock = Arc::clone(clock);
        builder.router = parts.router;
        builder.plugins = parts.plugins;
        builder.registered = parts.registered;
        crate::plugin::add(&mut builder, plugin);
        let mut idle = parts.idle;
        for (found, what) in [
            (!builder.events.is_empty(), "event handlers"),
            (!builder.on_stopped.is_empty(), "`on_stopped` handlers"),
            (builder.has_state::<crate::tasks::Tasks>(), "tasks"),
            (builder.has_state::<crate::jobs::Jobs>(), "jobs"),
        ] {
            if found && !idle.contains(&what) {
                idle.push(what);
            }
        }
        HttpParts {
            router: builder.router,
            plugins: builder.plugins,
            registered: builder.registered,
            components: [parts.components, builder.components].concat(),
            modals: [parts.modals, builder.modals].concat(),
            idle,
        }
    }

    #[cfg(feature = "http-mode")]
    fn has_state<T: Send + Sync + 'static>(&self) -> bool {
        self.router.states().get::<T>().is_ok()
    }

    pub(crate) fn router_mut(&mut self) -> &mut Router {
        &mut self.router
    }

    pub(crate) fn add_commands(&mut self, commands: impl IntoCommands) {
        self.change_router(|router| commands.register_into(router));
    }

    pub(crate) fn add_components(&mut self, components: impl IntoComponents) {
        for component in components.into_components() {
            self.components.push(Prefix {
                text: component.prefix(),
                owner: self.router.owner(),
            });
            self.change_router(|router| router.register_component(component));
        }
    }

    pub(crate) fn add_modals(&mut self, modals: impl IntoModals) {
        for modal in modals.into_modals() {
            self.modals.push(Prefix {
                text: modal.prefix(),
                owner: self.router.owner(),
            });
            self.change_router(|router| router.register_modal(modal));
        }
    }

    /// Adds the persistent View type `T`, unless another type has its name.
    #[cfg(feature = "gateway")]
    pub(crate) fn add_view<T: crate::interaction::persistent::PersistentView>(&mut self) {
        use crate::interaction::persistent::{ViewTags, type_tag};
        let known = self.router.states().get::<ViewTags>().ok();
        let known = known.and_then(|tags| tags.type_name(&type_tag::<T>()));
        if known == Some(std::any::type_name::<T>()) {
            // Registering a type twice changes nothing.
            return;
        }
        let name = format!("{} (version {})", T::NAME, T::VERSION);
        let owner = self.router.owner();
        if self.registered.claim(What::View, &name, owner) {
            self.change_router(Router::view::<T>);
        }
    }

    /// Adds `flow`, unless another one has its name.
    #[cfg(feature = "flows")]
    pub(crate) fn add_flow(&mut self, flow: crate::flow::FlowDef) {
        let owner = self.router.owner();
        if self.registered.claim(What::Flow, flow.name(), owner) {
            self.change_router(|router| router.flows(flow));
        }
    }

    /// Adds subcommands to the group `group` of the bot.
    pub(crate) fn add_to_group(&mut self, group: &str, commands: impl IntoCommands) {
        // An empty router collects them, whatever `commands` is.
        let collected = commands.register_into(Router::new(Arc::clone(&self.clock)));
        for command in collected.registered_commands() {
            self.router.extend_group(group, command);
        }
    }

    pub(crate) fn set_unknown_command<F, Fut>(&mut self, handler: F)
    where
        F: Fn(crate::interaction::ctx::Ctx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result> + Send + 'static,
    {
        /// Stands for the handler among the values there is one of.
        struct UnknownCommands;
        self.note_value::<UnknownCommands>("the handler of unknown commands");
        self.change_router(|router| router.unknown_command(handler));
    }

    pub(crate) fn set_unknown_autocomplete<F, Fut>(&mut self, completer: F)
    where
        F: Fn(crate::interaction::autocomplete::AutocompleteCtx, String) -> Fut
            + Send
            + Sync
            + 'static,
        Fut: Future + Send + 'static,
        Fut::Output: crate::interaction::autocomplete::IntoSuggestions,
    {
        /// Stands for the completer among the values there is one of.
        struct UnknownAutocomplete;
        self.note_value::<UnknownAutocomplete>("the autocomplete of unknown commands");
        self.change_router(|router| router.unknown_autocomplete(completer));
    }

    pub(crate) fn add_guild_commands(
        &mut self,
        guilds: impl IntoIterator<Item = GuildId>,
        commands: impl IntoCommands,
    ) {
        let guilds = guilds.into_iter().collect();
        self.change_router(|router| {
            router.in_guilds(guilds, |router| commands.register_into(router))
        });
    }

    /// Notes that the current plugin, or the bot, sets the one value of type
    /// `T`, called `what`.
    fn note_value<T: 'static>(&mut self, what: &str) {
        let router = &self.router;
        self.registered
            .set_value::<T>(what, router.owner(), |outer, inner| {
                router.encloses(outer, inner)
            });
    }

    /// Provides a shared value the bot's author or a plugin gave.
    pub(crate) fn set_state<T: Send + Sync + 'static>(&mut self, value: T) {
        self.note_value::<T>(&format!(
            "the state of type `{}`",
            std::any::type_name::<T>()
        ));
        self.add_state(value);
    }

    /// Changes the shared value of type `T`, made with `T::default()` when
    /// there is none yet.
    pub(crate) fn update_state<T: Default + Send + Sync + 'static>(
        &mut self,
        change: impl FnOnce(&mut T),
    ) {
        let owner = self.router.owner();
        self.registered.add_to_value::<T>(owner);
        if !self.router.update_state(change) {
            self.registered.problems.push(format!(
                "{owner} cannot change the state of type `{}` with `update_state`: it is shared \
                 already",
                std::any::type_name::<T>()
            ));
        }
    }

    pub(crate) fn declare_guild_config<T: crate::config::ConfigSection>(&mut self) {
        let owner = self.router.owner();
        self.registered.claim_settings::<T>(T::NAME, owner);
        let known = self.router.states().get::<crate::config::GuildConfigs>();
        let known = known.map(|known| (*known).clone()).unwrap_or_default();
        self.add_state(known.with::<T>());
    }

    pub(crate) fn add_jobs(&mut self, jobs: impl crate::jobs::IntoJobs) {
        use crate::setup::Owner;
        let owner = self.router.owner();
        let jobs = jobs.add_to(crate::jobs::Jobs::unbound(Arc::clone(&self.clock)));
        self.registered.job_settings(owner, jobs.shared_settings());
        if let Ok(known) = self.router.states().get::<crate::jobs::Jobs>() {
            // Those given with `state(..)` were not claimed.
            for name in known.names() {
                self.registered.assume(What::Job, name, Owner::default());
            }
        }
        let taken: Vec<&'static str> = jobs
            .names()
            .into_iter()
            // The bot and every plugin may have cluster tasks: `merge` joins
            // the jobs that run them.
            .filter(|name| *name != <crate::tasks::TaskOccurrences as crate::jobs::JobHandler>::NAME)
            .filter(|name| !self.registered.claim(What::Job, name, owner))
            .collect();
        let jobs = jobs.without(&taken);
        let known = self
            .router
            .states()
            .get::<crate::jobs::Jobs>()
            .map(|known| (*known).clone())
            .unwrap_or_else(|_| crate::jobs::Jobs::unbound(Arc::clone(&self.clock)));
        self.add_state(known.merge(jobs));
    }

    /// Gives job functions registered without a `Jobs` registry the bot's
    /// store, or reports that there is none.
    pub(super) fn bind_jobs(&mut self, problems: &mut Vec<String>) {
        let Ok(jobs) = self.router.states().get::<crate::jobs::Jobs>() else {
            return;
        };
        if jobs.is_bound() {
            return;
        }
        match self.router.states().get::<crate::store::Store>() {
            Ok(store) => {
                let jobs = (*jobs).clone().bind((*store).clone());
                self.add_state(jobs);
            }
            Err(_) => problems.push(
                "jobs were registered with `jobs(..)` but the bot has no store to save them in; \
                 add one with `store(..)` (for example `Store::redis(..)`), or give a `Jobs` \
                 made from a store"
                    .to_owned(),
            ),
        }
    }

    /// Lets the bot's jobs run its cluster tasks, once every plugin has
    /// added its own, and warns about tasks that cannot run.
    pub(super) fn bind_tasks(&mut self) {
        let Ok(tasks) = self.router.states().get::<crate::tasks::Tasks>() else {
            return;
        };
        let jobs = self.jobs_or_store();
        if let Some(warning) = task_store_warning(&tasks, jobs.is_some()) {
            tracing::warn!("{warning}");
        }
        if let Some(jobs) = jobs
            && tasks.has_cluster_tasks()
        {
            self.add_state(jobs.run_tasks(&tasks));
        }
    }

    /// The bot's jobs, or ones made from its store when it registered none.
    fn jobs_or_store(&self) -> Option<crate::jobs::Jobs> {
        let states = self.router.states();
        if let Ok(jobs) = states.get::<crate::jobs::Jobs>()
            && jobs.is_bound()
        {
            return Some(crate::jobs::Jobs::clone(&jobs));
        }
        let store = states.get::<crate::store::Store>().ok()?;
        Some(crate::jobs::Jobs::new(crate::store::Store::clone(&store)))
    }

    /// Lets the bot's jobs remove the components of Views and flows that
    /// expire, for those that ask for it, and warns when no store can.
    pub(super) fn bind_expiry(&mut self) {
        use crate::jobs::JobHandler;

        #[cfg(feature = "gateway")]
        {
            use crate::interaction::persistent::{PersistentViewExpiry, ViewTags};

            let tags = self.router.states().get::<ViewTags>().ok();
            let views = tags
                .as_ref()
                .map_or(&[][..], |tags| tags.removed_on_expiry());
            if !views.is_empty() {
                match self.jobs_or_store() {
                    Some(jobs) if jobs.is_registered(PersistentViewExpiry::NAME) => {}
                    Some(jobs) => self.add_state(jobs.register(PersistentViewExpiry)),
                    None => tracing::warn!(
                        "the Views `{}` remove their components when they expire \
                         (`remove_on_expiry`), which needs a store; the bot has none, so the \
                         components stay. Add one with `store(..)`, for example \
                         `Store::redis(..)`",
                        views.join("`, `")
                    ),
                }
            }
        }
        #[cfg(feature = "flows")]
        if self
            .router
            .states()
            .get::<crate::flow::FlowRegistry>()
            .is_ok()
            && let Some(jobs) = self.jobs_or_store()
            && !jobs.is_registered(crate::flow::FlowTimeouts::NAME)
        {
            self.add_state(jobs.register(crate::flow::FlowTimeouts));
        }
    }

    /// Adds tasks, those of the plugin `plugin` or of the bot itself.
    pub(crate) fn add_tasks(
        &mut self,
        tasks: impl crate::tasks::IntoTasks,
        plugin: Option<&'static str>,
    ) {
        let known = self
            .router
            .states()
            .get::<crate::tasks::Tasks>()
            .map(|known| (*known).clone())
            .unwrap_or_default();
        let tasks = match plugin {
            Some(plugin) => {
                let tasks = tasks.add_to(crate::tasks::Tasks::default());
                if let Some(grace) = tasks.grace() {
                    self.registered.note(format!(
                        "the plugin `{plugin}` gave a `Tasks` registry with a `shutdown_grace` of \
                         {grace:?}: the bot has one grace for all tasks, {:?}; set it on the \
                         bot's own `Tasks`, before the plugins are added",
                        known.grace().unwrap_or(grace)
                    ));
                }
                known.merge_plugin(tasks, plugin)
            }
            None => tasks.add_to(known),
        };
        self.add_state(tasks);
    }

    /// Makes the signer of [`views_secret_from_env`](Self::views_secret_from_env)
    /// with the final clock, or records why it cannot.
    #[cfg(any(feature = "gateway", feature = "flows"))]
    pub(super) fn add_views_signer(&mut self, problems: &mut Vec<String>) {
        let secret = self.views_secret.take();
        match views_signer(secret, &self.router, &self.clock) {
            Ok(None) => {}
            Ok(Some(signer)) => self.add_state(signer),
            Err(problem) => problems.push(problem),
        }
    }

    pub(crate) fn add_state<T: Send + Sync + 'static>(&mut self, value: T) {
        self.change_router(|router| router.state(value));
    }

    pub(crate) fn add_handler<E: Event, M>(&mut self, handler: impl EventFn<E, M>) {
        self.events.add_from(handler, self.router.owner());
    }

    pub(crate) fn add_on_stopped<F, Fut>(&mut self, handler: F)
    where
        F: Fn(Stopped) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result> + Send + 'static,
    {
        self.on_stopped
            .push(Arc::new(move |stopped| Box::pin(handler(stopped))));
    }

    pub(crate) fn add_middleware<I: crate::middleware::Invocation>(
        &mut self,
        middleware: impl crate::middleware::Middleware<I>,
    ) {
        self.change_router(|router| router.middleware(middleware));
    }

    /// Adds `intents` that `source` (a phrase for messages) needs.
    pub(crate) fn add_intents(&mut self, intents: Intents, source: impl Into<String>) {
        self.listened |= intents;
        self.listened_by.add(intents, source);
    }
}

/// What a bot without a gateway takes from its plugins.
#[cfg(feature = "http-mode")]
pub(crate) struct HttpParts {
    pub(crate) router: Router,
    pub(crate) plugins: Vec<crate::plugin::PluginRecord>,
    pub(crate) registered: Registered,
    pub(crate) components: Vec<Prefix>,
    pub(crate) modals: Vec<Prefix>,
    /// What the plugins registered that never runs without a gateway.
    pub(crate) idle: Vec<&'static str>,
}
