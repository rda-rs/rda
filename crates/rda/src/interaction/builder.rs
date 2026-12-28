//! Commands, groups, components and modals without macros:
//! [`CommandBuilder`], [`GroupBuilder`], [`ComponentBuilder`] and
//! [`ModalHandlerBuilder`].
//!
//! `#[command]` covers most bots. The builder is for commands decided at
//! run time (from a config file, per server) and for code that avoids
//! procedural macros. The handler is an async function or closure taking a
//! [`Ctx`] and up to four [extractors](super::ctx::Extract), the same ones
//! `#[command]` parameters use; options are read with
//! [`Ctx::option`](super::ctx::Ctx::option).
//!
//! ```
//! use rda::interaction::builder::CommandBuilder;
//! use rda::interaction::ctx::Ctx;
//! use rda::model::command::CommandOption;
//!
//! let roll = CommandBuilder::slash("roll", "Rolls a die")
//!     .option(
//!         CommandOption::integer("sides", "Number of sides")
//!             .value_range(Some(2.0), Some(100.0)),
//!     )
//!     .handler(async |ctx: Ctx| {
//!         let sides: Option<i64> = ctx.option("sides")?;
//!         ctx.reply(format!("Rolling a d{}", sides.unwrap_or(6))).await?;
//!         Ok(())
//!     });
//! # let _ = roll;
//! ```

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_model::command::{CommandOption, CommandSpec};
use rda_model::permissions::Permissions;

use super::IncomingInteraction;
use super::autocomplete::{
    AutocompleteCtx, IntoSuggestions, Suggestion, suggest, withhold_suggestions,
};
use super::command::{
    Command, Defer, Options, RequiredPermissions, ResponseSettings, subcommand_at,
    unknown_subcommand,
};
use super::component::Component;
use super::concurrency::{Concurrency, ConcurrencyPermit};
use super::cooldown::Cooldown;
use super::ctx::{Ctx, Entry, Extract, take_interaction};
use super::modal::ModalHandler;
use super::needs::StateNeeds;
use super::router::ErrorHandler;
use super::scope::Scope;
use crate::error::Result;
use crate::middleware::{Middleware, point};
use crate::sync::{SharedFn, SharedFn2};

/// Builds a [`Command`] from a definition and a handler. See the
/// [module documentation](self).
///
/// What it builds is an application command only. For one that also runs as
/// a prefix command (`!roll 20`), whose options are read from the message's
/// text, use `#[command(prefix)]`.
#[derive(Clone)]
#[must_use]
pub struct CommandBuilder {
    spec: CommandSpec,
    settings: ResponseSettings,
    permissions: RequiredPermissions,
    guards: Guards,
    completers: Vec<Completion>,
    scope: Scope,
    hidden: bool,
    category: Option<String>,
    help: Option<String>,
}

impl fmt::Debug for CommandBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommandBuilder")
            .field("spec", &self.spec)
            .field("settings", &self.settings)
            .field("guards", &self.guards)
            .finish_non_exhaustive()
    }
}

type CheckFn = Arc<dyn SharedFn<Ctx, BoxFuture<'static, Result>>>;
type Completer =
    Arc<dyn SharedFn2<AutocompleteCtx, String, BoxFuture<'static, Result<Vec<Suggestion>>>>>;

/// An option's completer, and whether the built-in checks run first.
#[derive(Clone)]
struct Completion {
    option: String,
    completer: Completer,
    checked: bool,
}

/// What runs before a built handler, in the built-in order: checks, then
/// the concurrency limit, then the cooldowns, so that a use refused because
/// others are running costs nothing.
#[derive(Clone, Default)]
struct Guards {
    checks: Vec<CheckFn>,
    cooldowns: Vec<Arc<Cooldown>>,
    concurrency: Option<Arc<Concurrency>>,
}

impl fmt::Debug for Guards {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Guards")
            .field("checks", &self.checks.len())
            .field("cooldowns", &self.cooldowns)
            .field("concurrency", &self.concurrency)
            .finish()
    }
}

impl Guards {
    /// Runs only the checks, for an autocomplete request: cooldowns and
    /// concurrency limits do not apply to suggestions.
    async fn run_checks(&self, ctx: &Ctx) -> Result {
        for check in &self.checks {
            check(ctx.clone()).await?;
        }
        Ok(())
    }

    /// Runs the guards on `ctx`; the permit, if any, must be kept while
    /// the handler runs.
    async fn run(&self, ctx: &Ctx) -> Result<Option<ConcurrencyPermit>> {
        self.run_checks(ctx).await?;
        let permit = match &self.concurrency {
            Some(limit) => Some(ctx.acquire_declared(limit).await?),
            None => None,
        };
        ctx.count_uses(&self.cooldowns).await?;
        Ok(permit)
    }
}

impl CommandBuilder {
    /// A slash command `/name`.
    pub fn slash(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self::from_spec(CommandSpec::slash(name, description))
    }

    /// An entry `name` in a user's context menu (Apps).
    pub fn user_menu(name: impl Into<String>) -> Self {
        Self::from_spec(CommandSpec::user(name))
    }

    /// An entry `name` in a message's context menu (Apps).
    pub fn message_menu(name: impl Into<String>) -> Self {
        Self::from_spec(CommandSpec::message(name))
    }

    /// The primary entry point command `name` of an app with an Activity,
    /// answered by the app; see
    /// [`CommandSpec::entry_point`](rda_model::command::CommandSpec::entry_point).
    /// Its handler usually calls
    /// [`Ctx::launch_activity`](super::ctx::Ctx::launch_activity).
    pub fn entry_point(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self::from_spec(CommandSpec::entry_point(name, description))
    }

    /// A builder for a definition made elsewhere, for settings
    /// `CommandSpec` has and this builder does not wrap (permissions,
    /// contexts, localizations).
    pub fn from_spec(spec: CommandSpec) -> Self {
        Self {
            spec,
            settings: ResponseSettings::new(),
            permissions: RequiredPermissions::new(),
            guards: Guards::default(),
            completers: Vec::new(),
            scope: Scope::new(),
            hidden: false,
            category: None,
            help: None,
        }
    }

    /// Adds an option. Required options must come before optional ones.
    pub fn option(mut self, option: CommandOption) -> Self {
        self.spec = self.spec.option(option);
        self
    }

    /// Sets when an unanswered use is deferred (the `defer` key of
    /// `#[command]`).
    pub fn defer(mut self, defer: Defer) -> Self {
        self.settings = self.settings.defer(defer);
        self
    }

    /// Makes answers seen only by the user (the `ephemeral` key).
    pub fn ephemeral(self) -> Self {
        self.ephemeral_if(true)
    }

    /// Makes answers seen only by the user if `condition` is true and
    /// public if it is false. Use it when commands are built from data,
    /// such as a configuration file.
    ///
    /// Either way the choice is set on the command: with `false` its
    /// answers are public even when its group makes answers ephemeral. A
    /// handler can still choose per reply.
    pub fn ephemeral_if(mut self, condition: bool) -> Self {
        self.settings = self.settings.ephemeral(condition);
        self
    }

    /// The usual permission setup in one call (the `permissions` key):
    /// hides the command from members without `permissions` by default
    /// (the definition's
    /// [default member permissions](CommandSpec::default_member_permissions),
    /// which server admins can change), requires them of the invoking user
    /// ([`user_permissions`](Self::user_permissions)) and of the bot
    /// ([`bot_permissions`](Self::bot_permissions)).
    ///
    /// A moderation command that bans needs `BAN_MEMBERS` on all three
    /// sides; use the separate methods when they differ. The default
    /// member permissions are replaced; the user's and the bot's
    /// requirements are added to. Only for a top-level command: a
    /// subcommand cannot have default member permissions, so give the
    /// group [`GroupBuilder::permissions`] instead.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::interaction::builder::CommandBuilder;
    /// use rda::interaction::ctx::Ctx;
    /// use rda::model::permissions::Permissions;
    ///
    /// let ban = CommandBuilder::slash("ban", "Bans a member")
    ///     .permissions(Permissions::BAN_MEMBERS)
    ///     .handler(async |_: Ctx| Ok(()));
    /// # let _ = ban;
    /// ```
    pub fn permissions(mut self, permissions: Permissions) -> Self {
        self.spec = self.spec.default_member_permissions(permissions);
        self.user_permissions(permissions)
            .bot_permissions(permissions)
    }

    /// Requires the invoking user to have `permissions` in the channel
    /// (the `user_permissions` key). Checked from the interaction payload
    /// before checks and cooldowns; skipped outside servers. Calling it
    /// again adds to the set. See [`RequiredPermissions::check`].
    pub fn user_permissions(mut self, permissions: Permissions) -> Self {
        self.permissions = self.permissions.user(permissions);
        self
    }

    /// Requires the bot to have `permissions` in the channel (the
    /// `bot_permissions` key): a use where it lacks them is refused with
    /// a message naming them, before the handler runs. Calling it again
    /// adds to the set. The set also feeds
    /// [`Router::bot_permissions`](super::router::Router::bot_permissions)
    /// for the invite link.
    pub fn bot_permissions(mut self, permissions: Permissions) -> Self {
        self.permissions = self.permissions.bot(permissions);
        self
    }

    /// Allows only the application's owners (the `owners_only` key): a
    /// use by anyone else is refused with a user error. The owners are
    /// read when the client starts (see
    /// [`Owners`](super::command::Owners)).
    pub fn owners_only(self) -> Self {
        self.owners_only_if(true)
    }

    /// Allows only the application's owners like
    /// [`owners_only`](Self::owners_only) if `condition` is true and drops
    /// that requirement from this level if it is false. Use it when
    /// commands are built from data, such as a configuration file that
    /// marks admin commands.
    pub fn owners_only_if(mut self, condition: bool) -> Self {
        self.permissions = self.permissions.owners_only_if(condition);
        self
    }

    /// Says what the command does in more words, for help listings (the `help`
    /// key); see [`Command::help`].
    pub fn help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }

    /// Shows the command under the heading `category` in help listings (the
    /// `category` key); see [`Command::category`].
    pub fn category(mut self, category: impl Into<String>) -> Self {
        self.category = Some(category.into());
        self
    }

    /// Leaves the command out of help listings such as the built-in
    /// [`help`](crate::builtins::help) (the `hidden` key). The command is
    /// still registered and works as before; see
    /// [`Command::is_hidden`] for what hiding does and does not do.
    pub fn hidden(self) -> Self {
        self.hidden_if(true)
    }

    /// Hides the command from help listings like
    /// [`hidden`](Self::hidden) if `condition` is true and lists it if it
    /// is false. Use it when commands are built from data, such as a
    /// configuration file.
    pub fn hidden_if(mut self, condition: bool) -> Self {
        self.hidden = condition;
        self
    }

    /// Requires an entitlement to `sku` (the `requires_sku` key): users
    /// without one get a premium button for it instead of the command.
    pub fn requires_sku(mut self, sku: rda_model::id::SkuId) -> Self {
        self.permissions = self.permissions.requires_sku(sku);
        self
    }

    /// Limits how often the command may be used (the `cooldown` key).
    /// Calling it again adds another limit, such as one per server next to
    /// one per user; a use must be within all of them. Give the second of
    /// two shared ones with the same scope a [name](Cooldown::named).
    pub fn cooldown(mut self, cooldown: Cooldown) -> Self {
        self.guards.cooldowns.push(Arc::new(cooldown));
        self
    }

    /// Adds a check: an `async fn(Ctx) -> Result` that must pass before
    /// the handler runs (the `check` key). Checks run in the order added;
    /// the first rejection is shown to the user.
    pub fn check<F, Fut>(mut self, check: F) -> Self
    where
        F: Fn(Ctx) -> Fut + MaybeSend + MaybeSync + 'static,
        Fut: Future<Output = Result> + MaybeSend + 'static,
    {
        self.guards
            .checks
            .push(Arc::new(move |ctx: Ctx| -> BoxFuture<'static, Result> {
                Box::pin(check(ctx))
            }));
        self
    }

    /// Lets only members with the role `role` use the command (the
    /// `check = requires_role(..)` key): a check, run in the order added.
    /// Uses outside a server are refused; see
    /// [`checks`](super::checks) for the details.
    pub fn requires_role(self, role: rda_model::id::RoleId) -> Self {
        self.check(super::checks::requires_role(role).into_fn())
    }

    /// Lets only members with at least one of `roles` use the command
    /// (the `check = any_role(..)` key): a check, run in the order added.
    /// Uses outside a server are refused; see
    /// [`checks`](super::checks) for the details.
    pub fn any_role(self, roles: impl IntoIterator<Item = rda_model::id::RoleId>) -> Self {
        self.check(super::checks::any_role(roles).into_fn())
    }

    /// Limits how many uses run at once (the `concurrency` key).
    pub fn concurrency(mut self, limit: Concurrency) -> Self {
        self.guards.concurrency = Some(Arc::new(limit));
        self
    }

    /// Suggests values for the option `option` while the user types:
    /// `completer` gets an [`AutocompleteCtx`] and the typed text and
    /// returns [`IntoSuggestions`]. The option itself must be added with
    /// [`CommandOption::autocomplete`] set.
    ///
    /// The command's permissions and checks (and its groups') run first,
    /// as on a use; a request that fails them gets no suggestions. See
    /// [`autocomplete_unchecked`](Self::autocomplete_unchecked) to skip
    /// them.
    pub fn autocomplete<F, Fut>(self, option: impl Into<String>, completer: F) -> Self
    where
        F: Fn(AutocompleteCtx, String) -> Fut + MaybeSend + MaybeSync + 'static,
        Fut: Future + MaybeSend + 'static,
        Fut::Output: IntoSuggestions,
    {
        self.completion(option.into(), completer, true)
    }

    /// [`autocomplete`](Self::autocomplete) without the built-in checks
    /// (the `checks = false` key of `#[option]`): everyone who can see the
    /// command gets the suggestions. For suggestions that reveal nothing
    /// and should stay as fast as possible.
    pub fn autocomplete_unchecked<F, Fut>(self, option: impl Into<String>, completer: F) -> Self
    where
        F: Fn(AutocompleteCtx, String) -> Fut + MaybeSend + MaybeSync + 'static,
        Fut: Future + MaybeSend + 'static,
        Fut::Output: IntoSuggestions,
    {
        self.completion(option.into(), completer, false)
    }

    fn completion<F, Fut>(mut self, option: String, completer: F, checked: bool) -> Self
    where
        F: Fn(AutocompleteCtx, String) -> Fut + MaybeSend + MaybeSync + 'static,
        Fut: Future + MaybeSend + 'static,
        Fut::Output: IntoSuggestions,
    {
        let completer: Completer = Arc::new(move |ctx, typed| {
            let suggestions = completer(ctx, typed);
            Box::pin(async move { suggestions.await.try_into_suggestions() })
        });
        self.completers.push(Completion {
            option,
            completer,
            checked,
        });
        self
    }

    /// Sets the command's error handler (the `on_error` key): it gets
    /// the command's errors first, before its groups', its plugin's and
    /// the global error handler. See [`scope`](super::scope) for the
    /// chain and how to hand an error on.
    pub fn on_error(mut self, handler: impl ErrorHandler) -> Self {
        self.scope.set_on_error(handler);
        self
    }

    /// Adds a command middleware that runs only around this command's
    /// uses (the `middleware` key), inside the global, plugin and group
    /// middleware and outside the command's permissions, checks,
    /// cooldown and concurrency limit. Several run in the order added.
    pub fn middleware(mut self, middleware: impl Middleware<point::Command>) -> Self {
        self.scope.add_middleware(middleware);
        self
    }

    /// The definition so far.
    pub fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    /// Finishes the command with its handler.
    pub fn handler<M: 'static>(self, handler: impl CtxHandler<M>) -> BuiltCommand {
        BuiltCommand {
            spec: self.spec,
            settings: self.settings,
            permissions: self.permissions,
            guards: self.guards,
            completers: Arc::new(self.completers),
            handler: Arc::new(Erase(Arc::new(handler), std::marker::PhantomData)),
            scope: self.scope,
            hidden: self.hidden,
            category: self.category,
            help: self.help,
        }
    }
}

/// A command made by [`CommandBuilder::handler`]. Register it like a
/// `#[command]`.
#[derive(Clone)]
pub struct BuiltCommand {
    spec: CommandSpec,
    settings: ResponseSettings,
    permissions: RequiredPermissions,
    guards: Guards,
    completers: Arc<Vec<Completion>>,
    handler: Arc<dyn Run>,
    scope: Scope,
    hidden: bool,
    category: Option<String>,
    help: Option<String>,
}

impl fmt::Debug for BuiltCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BuiltCommand")
            .field("spec", &self.spec)
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl Command for BuiltCommand {
    fn spec(&self) -> CommandSpec {
        self.spec.clone()
    }

    fn needs_states(&self, needs: &mut StateNeeds) {
        self.handler.needs_states(needs);
    }

    fn call(&self, interaction: IncomingInteraction) -> BoxFuture<'static, Result> {
        let handler = Arc::clone(&self.handler);
        let guards = self.guards.clone();
        Box::pin(async move {
            let ctx = Ctx::new(interaction)?;
            let _permit = guards.run(&ctx).await?;
            handler.run(ctx).await
        })
    }

    fn autocomplete(&self, interaction: IncomingInteraction) -> BoxFuture<'static, Result> {
        let completers = Arc::clone(&self.completers);
        let checked = self.autocomplete_checks_at(&interaction, 0);
        let guards = self.guards.clone();
        Box::pin(async move {
            let ctx = AutocompleteCtx::new(interaction)?;
            if checked && let Err(error) = guards.run_checks(ctx.ctx()).await {
                withhold_suggestions(ctx.interaction(), error).await?;
                return Ok(());
            }
            let focused = ctx.focused();
            let completer = completers
                .iter()
                .find(|completion| completion.option == focused.name)
                .map(|completion| Arc::clone(&completion.completer));
            let suggestions = match completer {
                Some(completer) => completer(ctx.clone(), focused.raw).await?,
                None => Vec::new(),
            };
            suggest(&ctx.interaction().responder, suggestions).await?;
            Ok(())
        })
    }

    fn autocomplete_checks_at(&self, interaction: &IncomingInteraction, _depth: usize) -> bool {
        let Some(focused) = Options::of(interaction).focused() else {
            return true;
        };
        self.completers
            .iter()
            .find(|completion| completion.option == focused.name)
            .is_none_or(|completion| completion.checked)
    }

    fn settings(&self) -> ResponseSettings {
        self.settings
    }

    fn permissions(&self) -> RequiredPermissions {
        self.permissions
    }

    fn scope(&self) -> Scope {
        self.scope.clone()
    }

    fn is_hidden(&self) -> bool {
        self.hidden
    }

    fn category(&self) -> Option<String> {
        self.category.clone()
    }

    fn help(&self) -> Option<String> {
        self.help.clone()
    }
}

/// An async function usable as a [`CommandBuilder`], [`ComponentBuilder`] or
/// [`ModalHandlerBuilder`] handler: a context ([`Ctx`], or
/// [`ComponentCtx`](super::component::ComponentCtx) /
/// [`ModalCtx`](super::modal::ModalCtx) for components and modals)
/// followed by up to four [`Extract`] types. `Marker` tells the forms
/// apart and is inferred.
pub trait CtxHandler<Marker>: MaybeSend + MaybeSync + 'static {
    /// Extracts the parameters and runs the handler.
    fn call(self: Arc<Self>, ctx: Ctx) -> BoxFuture<'static, Result>;

    /// Names the shared values the handler cannot run without, for the
    /// warning when the bot is built. Not a public API.
    #[doc(hidden)]
    fn needs_states(needs: &mut StateNeeds)
    where
        Self: Sized,
    {
        let _ = needs;
    }
}

macro_rules! ctx_handler {
    ($($param:ident),*) => {
        impl<F, Fut, First, $($param,)*> CtxHandler<fn(First, $($param,)*)> for F
        where
            F: Fn(First, $($param,)*) -> Fut + MaybeSend + MaybeSync + 'static,
            First: Entry + MaybeSend + 'static,
            Fut: Future<Output = Result> + MaybeSend + 'static,
            $($param: Extract + MaybeSend + 'static,)*
        {
            #[allow(non_snake_case)]
            fn call(self: Arc<Self>, ctx: Ctx) -> BoxFuture<'static, Result> {
                Box::pin(async move {
                    $(let $param = <$param as Extract>::extract(&ctx).await?;)*
                    self(First::from_ctx(ctx)?, $($param,)*).await
                })
            }

            #[allow(unused_variables)]
            fn needs_states(needs: &mut StateNeeds) {
                $(<$param as Extract>::needs_states(needs);)*
            }
        }
    };
}

ctx_handler!();
ctx_handler!(A);
ctx_handler!(A, B);
ctx_handler!(A, B, C);
ctx_handler!(A, B, C, D);

/// What the builders of component and form handlers set.
#[derive(Clone, Default)]
struct RoutedSettings {
    settings: ResponseSettings,
    permissions: RequiredPermissions,
    guild_only: bool,
    guards: Guards,
    scope: Scope,
}

impl RoutedSettings {
    /// The checks and limits, then `handler`.
    fn call(
        &self,
        handler: &Arc<dyn Run>,
        interaction: IncomingInteraction,
    ) -> BoxFuture<'static, Result> {
        let handler = Arc::clone(handler);
        let permissions = self.permissions;
        let guild_only = self.guild_only;
        let guards = self.guards.clone();
        Box::pin(async move {
            permissions.check(&interaction)?;
            let ctx = Ctx::new(interaction)?;
            if guild_only {
                ctx.guild_id()?;
            }
            let _permit = guards.run(&ctx).await?;
            handler.run(ctx).await
        })
    }
}

/// The builder of a handler routed by custom ID, and what it builds: for
/// components and for forms, which differ in the trait and the middleware.
macro_rules! routed_builder {
    (
        $(#[$builder_doc:meta])*
        $builder:ident => $(#[$built_doc:meta])* $built:ident: $handler:ident, $point:ident, $middleware:literal
    ) => {
        $(#[$builder_doc])*
        #[derive(Clone)]
        #[must_use]
        pub struct $builder {
            prefix: &'static str,
            routed: RoutedSettings,
        }

        impl $builder {
            /// Handles custom IDs starting with `prefix`. Give each handler a
            /// distinct prefix that no other prefix starts with, ending with a
            /// separator such as `:`; the client's `build` checks for overlaps.
            pub fn new(prefix: &'static str) -> Self {
                Self {
                    prefix,
                    routed: RoutedSettings::default(),
                }
            }

            /// Sets when an unanswered use is deferred (the `defer` key). A
            /// handler that opens a modal after slow work needs [`Defer::Off`]:
            /// a deferred use can no longer open one.
            pub fn defer(mut self, defer: Defer) -> Self {
                self.routed.settings = self.routed.settings.defer(defer);
                self
            }

            /// Makes its replies ephemeral by default: only the user sees them
            /// (the `ephemeral` key).
            pub fn ephemeral(self) -> Self {
                self.ephemeral_if(true)
            }

            /// [`ephemeral`](Self::ephemeral) if `condition` is `true`, public
            /// answers otherwise.
            pub fn ephemeral_if(mut self, condition: bool) -> Self {
                self.routed.settings = self.routed.settings.ephemeral(condition);
                self
            }

            /// Refuses a use outside a server (the `guild_only` key), with the
            /// text "This only works in a server.". Discord does this for
            /// commands, but a button in a direct message can be clicked there.
            pub fn guild_only(mut self) -> Self {
                self.routed.guild_only = true;
                self
            }

            /// Requires `permissions` of the user and of the bot (the
            /// `permissions` key): [`user_permissions`](Self::user_permissions)
            /// and [`bot_permissions`](Self::bot_permissions) in one.
            pub fn permissions(self, permissions: Permissions) -> Self {
                self.user_permissions(permissions)
                    .bot_permissions(permissions)
            }

            /// Requires the invoking user to have `permissions` in the channel
            /// (the `user_permissions` key); a use by anyone else is refused
            /// with a text that names what is missing. Skipped outside servers.
            /// Calling it again adds to the set. See
            /// [`RequiredPermissions::check`].
            pub fn user_permissions(mut self, permissions: Permissions) -> Self {
                self.routed.permissions = self.routed.permissions.user(permissions);
                self
            }

            /// Requires the bot to have `permissions` in the channel (the
            /// `bot_permissions` key). Calling it again adds to the set.
            pub fn bot_permissions(mut self, permissions: Permissions) -> Self {
                self.routed.permissions = self.routed.permissions.bot(permissions);
                self
            }

            /// Allows only the application's owners (the `owners_only` key);
            /// see [`Owners`](super::command::Owners).
            pub fn owners_only(self) -> Self {
                self.owners_only_if(true)
            }

            /// [`owners_only`](Self::owners_only) if `condition` is `true`.
            pub fn owners_only_if(mut self, condition: bool) -> Self {
                self.routed.permissions = self.routed.permissions.owners_only_if(condition);
                self
            }

            /// Requires an entitlement to `sku` (the `requires_sku` key): users
            /// without one get a premium button for it instead.
            ///
            /// # Panics
            ///
            /// When more than 8 distinct SKUs would be required.
            pub fn requires_sku(mut self, sku: rda_model::id::SkuId) -> Self {
                self.routed.permissions = self.routed.permissions.requires_sku(sku);
                self
            }

            /// Adds a check: an `async fn(Ctx) -> Result` that must pass before
            /// the handler runs (the `check` key). Checks run in the order
            /// added; the first rejection is shown to the user.
            pub fn check<F, Fut>(mut self, check: F) -> Self
            where
                F: Fn(Ctx) -> Fut + MaybeSend + MaybeSync + 'static,
                Fut: Future<Output = Result> + MaybeSend + 'static,
            {
                self.routed.guards.checks.push(Arc::new(
                    move |ctx: Ctx| -> BoxFuture<'static, Result> { Box::pin(check(ctx)) },
                ));
                self
            }

            /// Lets only members with the role `role` use it (the
            /// `check = requires_role(..)` key); see [`checks`](super::checks).
            pub fn requires_role(self, role: rda_model::id::RoleId) -> Self {
                self.check(super::checks::requires_role(role).into_fn())
            }

            /// Lets only members with at least one of `roles` use it (the
            /// `check = any_role(..)` key); see [`checks`](super::checks).
            pub fn any_role(self, roles: impl IntoIterator<Item = rda_model::id::RoleId>) -> Self {
                self.check(super::checks::any_role(roles).into_fn())
            }

            /// Limits how often it may be used (the `cooldown` key). Calling
            /// it again adds another limit; a use must be within all of them.
            pub fn cooldown(mut self, cooldown: Cooldown) -> Self {
                self.routed.guards.cooldowns.push(Arc::new(cooldown));
                self
            }

            /// Limits how many uses run at once (the `concurrency` key).
            pub fn concurrency(mut self, limit: Concurrency) -> Self {
                self.routed.guards.concurrency = Some(Arc::new(limit));
                self
            }

            /// Sets its own error handler (the `on_error` key): it gets the
            /// errors of this handler before the plugin's and the client's. See
            /// [`Scope::on_error`].
            pub fn on_error(mut self, handler: impl ErrorHandler) -> Self {
                self.routed.scope.set_on_error(handler);
                self
            }

            #[doc = concat!("Adds a middleware around this handler (the `middleware` key), such as one made by [`", $middleware, "`](crate::", $middleware, ").")]
            ///
            /// They run in the order added, inside those of the plugin and of
            /// the client and before the checks.
            pub fn middleware(mut self, middleware: impl Middleware<point::$point>) -> Self {
                self.routed.scope.add_middleware(middleware);
                self
            }

            /// Finishes the handler with the function that runs. It takes the
            /// context first, then up to four [`Extract`] types.
            #[must_use]
            pub fn handler<M: 'static>(self, handler: impl CtxHandler<M>) -> $built {
                $built {
                    prefix: self.prefix,
                    handler: Arc::new(Erase(Arc::new(handler), std::marker::PhantomData)),
                    routed: self.routed,
                }
            }
        }

        impl fmt::Debug for $builder {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_struct(stringify!($builder))
                    .field("prefix", &self.prefix)
                    .finish_non_exhaustive()
            }
        }

        $(#[$built_doc])*
        #[derive(Clone)]
        pub struct $built {
            prefix: &'static str,
            handler: Arc<dyn Run>,
            routed: RoutedSettings,
        }

        impl fmt::Debug for $built {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_struct(stringify!($built))
                    .field("prefix", &self.prefix)
                    .finish_non_exhaustive()
            }
        }

        impl $handler for $built {
            fn prefix(&self) -> &'static str {
                self.prefix
            }

            fn needs_states(&self, needs: &mut StateNeeds) {
                self.handler.needs_states(needs);
            }

            fn call(&self, interaction: IncomingInteraction) -> BoxFuture<'static, Result> {
                self.routed.call(&self.handler, interaction)
            }

            fn settings(&self) -> ResponseSettings {
                self.routed.settings
            }

            fn scope(&self) -> Scope {
                self.routed.scope.clone()
            }
        }
    };
}

routed_builder! {
    /// Builds a button or menu handler without macros: it gets every click
    /// whose custom ID starts with the prefix. Register the result with
    /// [`ClientBuilder::components`], like a `#[component]`.
    ///
    /// Its methods say who may use it, how often and who sees the answer, like
    /// the keys of `#[component]`. They run in the same order: middleware,
    /// permissions, checks, concurrency, cooldown, then the handler.
    ///
    /// The handler reads the rest of the ID itself, from
    /// [`ComponentCtx::custom_id`](super::component::ComponentCtx::custom_id).
    /// For submitted forms there is [`ModalHandlerBuilder`].
    ///
    /// ```
    /// use rda::interaction::builder::ComponentBuilder;
    /// use rda::interaction::component::ComponentCtx;
    /// use rda::interaction::cooldown::Cooldown;
    /// use rda::model::permissions::Permissions;
    /// use std::time::Duration;
    ///
    /// let close = ComponentBuilder::new("ticket-close:")
    ///     .user_permissions(Permissions::MANAGE_THREADS)
    ///     .cooldown(Cooldown::per_user(Duration::from_secs(10)))
    ///     .handler(async |ctx: ComponentCtx| {
    ///         let ticket = ctx.custom_id().trim_start_matches("ticket-close:");
    ///         ctx.update(format!("Ticket {ticket} is closed.")).await?;
    ///         Ok(())
    ///     });
    /// # let _ = close;
    /// ```
    ///
    #[cfg_attr(
        feature = "gateway",
        doc = "[`ClientBuilder::components`]: crate::client::ClientBuilder::components"
    )]
    #[cfg_attr(
        not(feature = "gateway"),
        doc = "[`ClientBuilder::components`]: crate#feature-flags"
    )]
    ComponentBuilder =>
    /// A button or menu handler made by [`ComponentBuilder::handler`].
    BuiltComponent: Component, Component, "middleware::component"
}

routed_builder! {
    /// Builds a handler of submitted forms without macros: it gets every form
    /// whose custom ID starts with the prefix. Register the result with
    /// [`ClientBuilder::modals`], like a `#[modal]`.
    ///
    /// Its methods are those of [`ComponentBuilder`]. The handler reads the
    /// fields with [`ModalCtx::form`](super::modal::ModalCtx::form). To build
    /// the form that the user sees, see [`modal`](super::modal).
    ///
    /// ```
    /// use rda::interaction::builder::ModalHandlerBuilder;
    /// use rda::interaction::modal::ModalCtx;
    ///
    /// #[derive(rda::Modal)]
    /// #[modal(title = "Rename")]
    /// struct Rename {
    ///     #[input(label = "New name", max_length = 32)]
    ///     name: String,
    /// }
    ///
    /// let rename = ModalHandlerBuilder::new("rename")
    ///     .ephemeral()
    ///     .handler(async |ctx: ModalCtx| {
    ///         let form: Rename = ctx.form()?;
    ///         ctx.reply(format!("Renamed to {}.", form.name)).await?;
    ///         Ok(())
    ///     });
    /// # let _ = rename;
    /// ```
    ///
    #[cfg_attr(
        feature = "gateway",
        doc = "[`ClientBuilder::modals`]: crate::client::ClientBuilder::modals"
    )]
    #[cfg_attr(
        not(feature = "gateway"),
        doc = "[`ClientBuilder::modals`]: crate#feature-flags"
    )]
    ModalHandlerBuilder =>
    /// A form handler made by [`ModalHandlerBuilder::handler`].
    BuiltModal: ModalHandler, Modal, "middleware::modal"
}

/// The handler with its marker erased.
trait Run: MaybeSend + MaybeSync + 'static {
    fn run(&self, ctx: Ctx) -> BoxFuture<'static, Result>;
    fn needs_states(&self, needs: &mut StateNeeds);
}

struct Erase<H, M>(H, std::marker::PhantomData<fn() -> M>);

impl<H, M> Run for Erase<Arc<H>, M>
where
    H: CtxHandler<M>,
    M: 'static,
{
    fn run(&self, ctx: Ctx) -> BoxFuture<'static, Result> {
        Arc::clone(&self.0).call(ctx)
    }

    fn needs_states(&self, needs: &mut StateNeeds) {
        <H as CtxHandler<M>>::needs_states(needs);
    }
}

/// Builds a command with subcommands without macros: `/tag add`,
/// `/tag remove`. The children are any [`Command`]s, built or from
/// `#[command]`/`#[group]`; Discord allows two levels (a group of groups
/// of subcommands).
///
/// ```
/// use rda::interaction::builder::{CommandBuilder, GroupBuilder};
/// use rda::interaction::ctx::Ctx;
///
/// let add = CommandBuilder::slash("add", "Adds a tag").handler(async |ctx: Ctx| {
///     ctx.reply("Added").await?;
///     Ok(())
/// });
/// let tag = GroupBuilder::new("tag", "Manages tags").subcommand(add).build();
/// # let _ = tag;
/// ```
#[derive(Clone)]
#[must_use]
pub struct GroupBuilder {
    spec: CommandSpec,
    settings: ResponseSettings,
    permissions: RequiredPermissions,
    guards: Guards,
    children: Vec<(String, Arc<dyn Command>)>,
    scope: Scope,
    hidden: bool,
    category: Option<String>,
    help: Option<String>,
}

impl fmt::Debug for GroupBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<_> = self.children.iter().map(|(name, _)| name).collect();
        f.debug_struct("GroupBuilder")
            .field("spec", &self.spec)
            .field("children", &names)
            .finish_non_exhaustive()
    }
}

impl GroupBuilder {
    /// A group `/name`.
    pub fn new(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self::from_spec(CommandSpec::slash(name, description))
    }

    /// A group from a definition made elsewhere, for top-level settings
    /// (permissions, contexts, localizations). Its options are replaced
    /// by the subcommands.
    pub fn from_spec(spec: CommandSpec) -> Self {
        Self {
            spec,
            settings: ResponseSettings::new(),
            permissions: RequiredPermissions::new(),
            guards: Guards::default(),
            children: Vec::new(),
            scope: Scope::new(),
            hidden: false,
            category: None,
            help: None,
        }
    }

    /// Adds a subcommand (or a nested group), named by its own definition.
    ///
    /// Its definition must not have settings only a top-level command can
    /// have (default member permissions, contexts, installation types, the
    /// age restriction): set them on the group with
    /// [`from_spec`](Self::from_spec). A subcommand that has them makes the
    /// group's definition invalid, which the client reports when it is
    /// built.
    pub fn subcommand(mut self, command: impl Command) -> Self {
        let name = command.spec().name().to_owned();
        self.children.push((name, Arc::new(command)));
        self
    }

    /// Sets the defer mode subcommands inherit unless they set their own.
    pub fn defer(mut self, defer: Defer) -> Self {
        self.settings = self.settings.defer(defer);
        self
    }

    /// Makes answers ephemeral for subcommands that do not say otherwise.
    pub fn ephemeral(self) -> Self {
        self.ephemeral_if(true)
    }

    /// Makes answers ephemeral for subcommands that do not say otherwise if
    /// `condition` is true, and public for them if it is false.
    pub fn ephemeral_if(mut self, condition: bool) -> Self {
        self.settings = self.settings.ephemeral(condition);
        self
    }

    /// Adds a check that runs before every subcommand's own.
    pub fn check<F, Fut>(mut self, check: F) -> Self
    where
        F: Fn(Ctx) -> Fut + MaybeSend + MaybeSync + 'static,
        Fut: Future<Output = Result> + MaybeSend + 'static,
    {
        self.guards
            .checks
            .push(Arc::new(move |ctx: Ctx| -> BoxFuture<'static, Result> {
                Box::pin(check(ctx))
            }));
        self
    }

    /// Lets only members with the role `role` use the subcommands (the
    /// `check = requires_role(..)` key on a group), before their own
    /// checks. Uses outside a server are refused; see
    /// [`checks`](super::checks) for the details.
    pub fn requires_role(self, role: rda_model::id::RoleId) -> Self {
        self.check(super::checks::requires_role(role).into_fn())
    }

    /// Lets only members with at least one of `roles` use the subcommands
    /// (the `check = any_role(..)` key on a group), before their own
    /// checks. Uses outside a server are refused; see
    /// [`checks`](super::checks) for the details.
    pub fn any_role(self, roles: impl IntoIterator<Item = rda_model::id::RoleId>) -> Self {
        self.check(super::checks::any_role(roles).into_fn())
    }

    /// The usual permission setup for every subcommand in one call (the
    /// `permissions` key on a group): the group's default member
    /// permissions (replaced), and the user's and the bot's requirement
    /// for every subcommand (added to); see
    /// [`CommandBuilder::permissions`].
    pub fn permissions(mut self, permissions: Permissions) -> Self {
        self.spec = self.spec.default_member_permissions(permissions);
        self.user_permissions(permissions)
            .bot_permissions(permissions)
    }

    /// Requires the invoking user to have `permissions` for every
    /// subcommand (the `user_permissions` key on a group); a subcommand's
    /// own requirement adds to it.
    pub fn user_permissions(mut self, permissions: Permissions) -> Self {
        self.permissions = self.permissions.user(permissions);
        self
    }

    /// Requires the bot to have `permissions` for every subcommand (the
    /// `bot_permissions` key on a group); a subcommand's own requirement
    /// adds to it.
    pub fn bot_permissions(mut self, permissions: Permissions) -> Self {
        self.permissions = self.permissions.bot(permissions);
        self
    }

    /// Allows only the application's owners (the `owners_only` key): a
    /// use by anyone else is refused with a user error. The owners are
    /// read when the client starts (see
    /// [`Owners`](super::command::Owners)).
    pub fn owners_only(self) -> Self {
        self.owners_only_if(true)
    }

    /// Allows only the application's owners like
    /// [`owners_only`](Self::owners_only) if `condition` is true and drops
    /// that requirement from this level if it is false. Use it when
    /// commands are built from data, such as a configuration file that
    /// marks admin commands.
    pub fn owners_only_if(mut self, condition: bool) -> Self {
        self.permissions = self.permissions.owners_only_if(condition);
        self
    }

    /// Says what the group does in more words, for help listings (the `help`
    /// key); see [`Command::help`].
    pub fn help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }

    /// Shows the group under the heading `category` in help listings (the
    /// `category` key); see [`Command::category`].
    pub fn category(mut self, category: impl Into<String>) -> Self {
        self.category = Some(category.into());
        self
    }

    /// Leaves the group and all of its subcommands out of help listings
    /// such as the built-in [`help`](crate::builtins::help) (the `hidden`
    /// key on a group). The group is still registered and works as
    /// before; see [`Command::is_hidden`] for what hiding does and does
    /// not do. To hide a single subcommand, hide that subcommand instead.
    pub fn hidden(self) -> Self {
        self.hidden_if(true)
    }

    /// Hides the group from help listings like
    /// [`hidden`](Self::hidden) if `condition` is true and lists it if it
    /// is false; a subcommand hidden on its own stays hidden. Use it when
    /// commands are built from data, such as a configuration file.
    pub fn hidden_if(mut self, condition: bool) -> Self {
        self.hidden = condition;
        self
    }

    /// Requires an entitlement to `sku` (the `requires_sku` key): users
    /// without one get a premium button for it instead of the command.
    pub fn requires_sku(mut self, sku: rda_model::id::SkuId) -> Self {
        self.permissions = self.permissions.requires_sku(sku);
        self
    }

    /// A cooldown shared by all subcommands. Calling it again adds another; a
    /// use must be within all of them.
    pub fn cooldown(mut self, cooldown: Cooldown) -> Self {
        self.guards.cooldowns.push(Arc::new(cooldown));
        self
    }

    /// A concurrency limit shared by all subcommands.
    pub fn concurrency(mut self, limit: Concurrency) -> Self {
        self.guards.concurrency = Some(Arc::new(limit));
        self
    }

    /// Sets the group's error handler (the `on_error` key on a group):
    /// it gets the errors of every subcommand after the subcommand's own
    /// error handler (and a nested group's) handed them on.
    pub fn on_error(mut self, handler: impl ErrorHandler) -> Self {
        self.scope.set_on_error(handler);
        self
    }

    /// Adds a command middleware that runs around every subcommand's uses
    /// (the `middleware` key on a group), outside the subcommands' own
    /// middleware and inside the global and plugin ones.
    pub fn middleware(mut self, middleware: impl Middleware<point::Command>) -> Self {
        self.scope.add_middleware(middleware);
        self
    }

    /// Finishes the group.
    pub fn build(self) -> BuiltGroup {
        let spec = self.children.iter().fold(self.spec, |spec, (_, child)| {
            spec.option(child.spec().into_option())
        });
        BuiltGroup {
            spec,
            settings: self.settings,
            permissions: self.permissions,
            guards: self.guards,
            children: Arc::new(self.children),
            scope: self.scope,
            hidden: self.hidden,
            category: self.category,
            help: self.help,
        }
    }
}

/// A group made by [`GroupBuilder::build`]. Register it like a `#[group]`.
#[derive(Clone)]
pub struct BuiltGroup {
    spec: CommandSpec,
    settings: ResponseSettings,
    permissions: RequiredPermissions,
    guards: Guards,
    children: Arc<Vec<(String, Arc<dyn Command>)>>,
    scope: Scope,
    hidden: bool,
    category: Option<String>,
    help: Option<String>,
}

impl fmt::Debug for BuiltGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BuiltGroup")
            .field("spec", &self.spec)
            .finish_non_exhaustive()
    }
}

impl BuiltGroup {
    fn child(&self, interaction: &IncomingInteraction, depth: usize) -> Result<Arc<dyn Command>> {
        let name = subcommand_at(interaction, depth)?;
        self.children
            .iter()
            .find(|(child, _)| *child == name)
            .map(|(_, command)| Arc::clone(command))
            .or_else(|| super::extend::of_interaction(interaction, depth, &name))
            .ok_or_else(|| unknown_subcommand(&name))
    }
}

impl Command for BuiltGroup {
    fn spec(&self) -> CommandSpec {
        self.spec.clone()
    }

    fn needs_states(&self, needs: &mut StateNeeds) {
        for (_, child) in self.children.iter() {
            needs.subcommand(&**child);
        }
    }

    fn call(&self, interaction: IncomingInteraction) -> BoxFuture<'static, Result> {
        self.call_at(interaction, 0)
    }

    fn autocomplete(&self, interaction: IncomingInteraction) -> BoxFuture<'static, Result> {
        self.autocomplete_at(interaction, 0)
    }

    fn call_at(
        &self,
        interaction: IncomingInteraction,
        depth: usize,
    ) -> BoxFuture<'static, Result> {
        let child = self.child(&interaction, depth);
        let guards = self.guards.clone();
        Box::pin(async move {
            let child = child?;
            let ctx = Ctx::new(interaction)?;
            let _permit = guards.run(&ctx).await?;
            child.call_at(take_interaction(ctx)?, depth + 1).await
        })
    }

    fn autocomplete_at(
        &self,
        interaction: IncomingInteraction,
        depth: usize,
    ) -> BoxFuture<'static, Result> {
        let child = self.child(&interaction, depth);
        let checked = self.autocomplete_checks_at(&interaction, depth);
        let guards = self.guards.clone();
        Box::pin(async move {
            let child = child?;
            if !checked || guards.checks.is_empty() {
                return child.autocomplete_at(interaction, depth + 1).await;
            }
            let ctx = AutocompleteCtx::new(interaction)?;
            if let Err(error) = guards.run_checks(ctx.ctx()).await {
                withhold_suggestions(ctx.interaction(), error).await?;
                return Ok(());
            }
            child
                .autocomplete_at(ctx.into_interaction(), depth + 1)
                .await
        })
    }

    fn autocomplete_checks_at(&self, interaction: &IncomingInteraction, depth: usize) -> bool {
        self.child(interaction, depth).map_or(true, |child| {
            child.autocomplete_checks_at(interaction, depth + 1)
        })
    }

    fn settings(&self) -> ResponseSettings {
        self.settings
    }

    fn settings_at(&self, interaction: &IncomingInteraction, depth: usize) -> ResponseSettings {
        match self.child(interaction, depth) {
            Ok(child) => child.settings_at(interaction, depth + 1).or(self.settings),
            Err(_) => self.settings,
        }
    }

    fn permissions(&self) -> RequiredPermissions {
        self.permissions
    }

    fn permissions_at(
        &self,
        interaction: &IncomingInteraction,
        depth: usize,
    ) -> RequiredPermissions {
        match self.child(interaction, depth) {
            Ok(child) => self
                .permissions
                .union(child.permissions_at(interaction, depth + 1)),
            Err(_) => self.permissions,
        }
    }

    fn scope(&self) -> Scope {
        self.scope.clone()
    }

    fn scopes_at(&self, interaction: &IncomingInteraction, depth: usize) -> Vec<Scope> {
        let mut scopes = vec![self.scope.clone()];
        if let Ok(child) = self.child(interaction, depth) {
            scopes.extend(child.scopes_at(interaction, depth + 1));
        }
        scopes
    }

    fn all_bot_permissions(&self) -> Permissions {
        self.children
            .iter()
            .fold(self.permissions.bot, |all, (_, child)| {
                all | child.all_bot_permissions()
            })
    }

    fn is_hidden(&self) -> bool {
        self.hidden
    }

    fn category(&self) -> Option<String> {
        self.category.clone()
    }

    fn help(&self) -> Option<String> {
        self.help.clone()
    }

    fn help_at(&self, path: &[&str]) -> Option<String> {
        let Some((name, rest)) = path.split_first() else {
            return self.help.clone();
        };
        let (_, child) = self.children.iter().find(|(child, _)| child == name)?;
        child.help_at(rest)
    }

    fn is_hidden_at(&self, path: &[&str]) -> bool {
        if self.hidden {
            return true;
        }
        let Some((name, rest)) = path.split_first() else {
            return false;
        };
        self.children
            .iter()
            .find(|(child, _)| child == name)
            .is_some_and(|(_, child)| child.is_hidden_at(rest))
    }

    fn is_owners_only_at(&self, path: &[&str]) -> bool {
        if self.permissions.owners_only {
            return true;
        }
        let Some((name, rest)) = path.split_first() else {
            return false;
        };
        self.children
            .iter()
            .find(|(child, _)| child == name)
            .is_some_and(|(_, child)| child.is_owners_only_at(rest))
    }

    fn user_permissions_at(&self, path: &[&str]) -> Permissions {
        let below = path.split_first().and_then(|(name, rest)| {
            let (_, child) = self.children.iter().find(|(child, _)| child == name)?;
            Some(child.user_permissions_at(rest))
        });
        self.permissions.user | below.unwrap_or_default()
    }

    fn takes_extensions(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_setters_with_a_condition_match_the_plain_ones() {
        let command = || CommandBuilder::slash("info", "Show info");
        let on = command().ephemeral_if(true).owners_only_if(true);
        let plain = command().ephemeral().owners_only();
        assert_eq!(on.settings, plain.settings);
        assert_eq!(on.permissions, plain.permissions);
        let off = command()
            .ephemeral()
            .owners_only()
            .ephemeral_if(false)
            .owners_only_if(false);
        assert_eq!(off.settings.ephemeral, Some(false));
        assert!(!off.permissions.owners_only);

        let group = || GroupBuilder::new("tag", "Manage tags");
        let on = group().ephemeral_if(true).owners_only_if(true);
        let plain = group().ephemeral().owners_only();
        assert_eq!(on.settings, plain.settings);
        assert_eq!(on.permissions, plain.permissions);
        let off = group()
            .owners_only()
            .owners_only_if(false)
            .ephemeral_if(false);
        assert_eq!(off.settings.ephemeral, Some(false));
        assert!(!off.permissions.owners_only);
    }

    #[test]
    fn the_permissions_shorthand_sets_all_three() {
        let handler = async |_: Ctx| Ok(());
        let ban = CommandBuilder::slash("ban", "Ban a member")
            .bot_permissions(Permissions::EMBED_LINKS)
            .permissions(Permissions::BAN_MEMBERS)
            .handler(handler);
        let json = ban.spec().normalized().to_json();
        let ban_bit = Permissions::BAN_MEMBERS.bits().to_string();
        assert!(
            json.contains(&format!(r#""default_member_permissions":"{ban_bit}""#)),
            "{json}"
        );
        let required = Command::permissions(&ban);
        assert_eq!(required.user, Permissions::BAN_MEMBERS);
        assert_eq!(
            required.bot,
            Permissions::BAN_MEMBERS | Permissions::EMBED_LINKS
        );

        let group = GroupBuilder::new("mod", "Moderation")
            .permissions(Permissions::KICK_MEMBERS)
            .subcommand(CommandBuilder::slash("kick", "Kick a member").handler(handler))
            .build();
        assert_eq!(group.spec().validate(), Ok(()));
        assert!(
            group
                .spec()
                .normalized()
                .to_json()
                .contains("default_member_permissions"),
        );
    }

    #[test]
    fn a_subcommand_with_top_level_settings_makes_the_group_invalid() {
        let handler = async |_: Ctx| Ok(());
        let ban = CommandBuilder::from_spec(
            CommandSpec::slash("ban", "Ban a member")
                .default_member_permissions(Permissions::BAN_MEMBERS),
        )
        .handler(handler);
        let moderation = GroupBuilder::new("mod", "Moderation")
            .subcommand(ban)
            .build();
        let error = moderation.spec().validate().unwrap_err();
        assert_eq!(error.path, "mod ban");
        let mut problems = Vec::new();
        let clock = Arc::new(rda_rt::test::TestClock::new(
            rda_base::time::Wall::from_unix_millis(0),
        ));
        let router = crate::interaction::router::Router::new(clock).register(moderation);
        crate::setup::check_commands(&router, &mut problems);
        assert_eq!(problems.len(), 1, "{problems:?}");

        let allowed = GroupBuilder::from_spec(
            CommandSpec::slash("mod", "Moderation")
                .default_member_permissions(Permissions::BAN_MEMBERS),
        )
        .subcommand(CommandBuilder::slash("ban", "Ban a member").handler(handler))
        .build();
        assert_eq!(allowed.spec().validate(), Ok(()));
    }

    #[test]
    fn hidden_commands_and_subcommands_are_reported_by_path() {
        let handler = async |_: Ctx| Ok(());
        let command = || CommandBuilder::slash("info", "Show info");
        assert!(!command().handler(handler).is_hidden());
        assert!(command().hidden().handler(handler).is_hidden());
        assert!(command().hidden_if(true).handler(handler).is_hidden());
        assert!(
            !command()
                .hidden()
                .hidden_if(false)
                .handler(handler)
                .is_hidden()
        );

        let add = CommandBuilder::slash("add", "Add a tag").handler(handler);
        let purge = CommandBuilder::slash("purge", "Remove all tags")
            .hidden()
            .handler(handler);
        let admin = GroupBuilder::new("admin", "Tag administration")
            .subcommand(purge)
            .build();
        let tag = GroupBuilder::new("tag", "Manage tags")
            .subcommand(add.clone())
            .subcommand(admin.clone())
            .build();
        assert!(!tag.is_hidden());
        assert!(!tag.is_hidden_at(&[]));
        assert!(!tag.is_hidden_at(&["add"]));
        assert!(!tag.is_hidden_at(&["admin"]));
        assert!(tag.is_hidden_at(&["admin", "purge"]));
        assert!(!tag.is_hidden_at(&["unknown"]));

        let hidden = GroupBuilder::new("tag", "Manage tags")
            .subcommand(add)
            .subcommand(admin)
            .hidden()
            .build();
        assert!(hidden.is_hidden());
        assert!(hidden.is_hidden_at(&["add"]));
        assert!(hidden.is_hidden_at(&["admin", "purge"]));
    }

    #[test]
    fn owner_only_commands_and_subcommands_are_reported_by_path() {
        let handler = async |_: Ctx| Ok(());
        let info = CommandBuilder::slash("info", "Show info");
        assert!(!info.clone().handler(handler).is_owners_only_at(&[]));
        assert!(info.owners_only().handler(handler).is_owners_only_at(&[]));

        let add = CommandBuilder::slash("add", "Add a tag").handler(handler);
        let purge = CommandBuilder::slash("purge", "Remove all tags")
            .owners_only()
            .handler(handler);
        let admin = GroupBuilder::new("admin", "Tag administration")
            .subcommand(purge)
            .build();
        let tag = GroupBuilder::new("tag", "Manage tags")
            .subcommand(add.clone())
            .subcommand(admin.clone())
            .build();
        assert!(!tag.is_owners_only_at(&[]));
        assert!(!tag.is_owners_only_at(&["add"]));
        assert!(!tag.is_owners_only_at(&["admin"]));
        assert!(tag.is_owners_only_at(&["admin", "purge"]));
        assert!(!tag.is_owners_only_at(&["unknown"]));

        let owners = GroupBuilder::new("tag", "Manage tags")
            .subcommand(add)
            .subcommand(admin)
            .owners_only()
            .build();
        assert!(owners.is_owners_only_at(&[]));
        assert!(owners.is_owners_only_at(&["add"]));
        assert!(owners.is_owners_only_at(&["admin", "purge"]));
    }
}
