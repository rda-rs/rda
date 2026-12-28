//! Commands as types: a [`Command`] carries its definition and its handler,
//! so registering it with the [`Router`](super::router::Router) also makes
//! it part of command sync, and [`Options`] reads its typed options.
//!
//! The [`#[command]`](macro@crate::command) macro generates these
//! implementations. Write one by hand where you want full control:
//!
//! ```
//! use rda::interaction::IncomingInteraction;
//! use rda::interaction::command::{Command, Options, SlashOption};
//! use rda_base::rt::BoxFuture;
//! use rda_model::command::CommandSpec;
//!
//! struct Roll;
//!
//! impl Command for Roll {
//!     fn spec(&self) -> CommandSpec {
//!         CommandSpec::slash("roll", "Roll a die")
//!             .option(<Option<i64> as SlashOption>::option("sides", "How many sides"))
//!     }
//!
//!     fn call(&self, interaction: IncomingInteraction) -> BoxFuture<'static, rda::Result> {
//!         Box::pin(async move {
//!             let sides: Option<i64> = Options::of(&interaction).get("sides")?;
//!             let _ = sides.unwrap_or(6);
//!             Ok(())
//!         })
//!     }
//! }
//! ```

use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_base::time::Wall;
use rda_model::command::{CommandOption, CommandSpec, OptionKind};
use rda_model::id::{AttachmentId, ChannelId, GenericId, GuildId, Id, RoleId, SkuId, UserId};
use rda_model::interaction::{CommandData, CommandDataOption, Parsed};
use rda_model::permissions::Permissions;
use rda_model::raw::RawValue;

use super::IncomingInteraction;
use super::autocomplete::{AutocompleteCtx, Suggestion};
use super::ctx::{GUILD_ONLY, States};
use super::resolved::Resolved;
use super::scope::Scope;
use crate::error::{Error, Result};

/// When an unanswered interaction is deferred automatically.
///
/// Discord drops an interaction that is not answered within 3 seconds.
/// By default a command that has not answered after 2.5 seconds is
/// deferred: the user sees "thinking…" and the handler has 15 minutes to
/// edit in the real answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Defer {
    /// Never deferred automatically. Use it for a handler that may open a
    /// modal late, or answers with something only a fresh response can
    /// carry; it must answer within 3 seconds or call
    /// [`Ctx::defer`](super::ctx::Ctx::defer) itself.
    Off,
    /// Deferred after 2.5 seconds. A command shows "thinking…", to everyone
    /// unless it is ephemeral. A click is only acknowledged: its message
    /// stays as it is, and the handler changes it when it is ready (what the
    /// `defer = update` of `#[component]` names); a click whose answer is a
    /// new message wants [`Reply`](Self::Reply).
    Auto,
    /// Deferred after 2.5 seconds with a placeholder only the user sees;
    /// the answer that replaces it is then ephemeral too. A click is
    /// acknowledged as with [`Auto`](Self::Auto); for a new message that only
    /// the user sees, use [`Reply`](Self::Reply) with ephemeral answers.
    Ephemeral,
    /// Deferred after 2.5 seconds with a new "thinking…" message, also
    /// for a component click (where [`Auto`](Self::Auto) acknowledges the
    /// click and leaves its message as it is). For a click whose answer is
    /// a new message rather than a change of the clicked one: `ctx.update`
    /// is an error until that message was sent.
    Reply,
}

/// How a command's interactions are answered by default: set with the
/// `defer` and `ephemeral` keys of `#[command]` and `#[group]`, or by
/// implementing [`Command::settings_at`].
///
/// `None` fields are not set here: a subcommand inherits them from its
/// group, and what is still unset has the default: [`Defer::Auto`] and
/// public answers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct ResponseSettings {
    /// When an unanswered interaction is deferred.
    pub defer: Option<Defer>,
    /// Whether answers are ephemeral (seen only by the user) unless the
    /// handler says otherwise: replies, followups and the automatic
    /// defer.
    pub ephemeral: Option<bool>,
}

impl ResponseSettings {
    /// No settings: everything inherited.
    pub const fn new() -> Self {
        Self {
            defer: None,
            ephemeral: None,
        }
    }

    /// Sets [`defer`](Self::defer).
    #[must_use]
    pub const fn defer(mut self, defer: Defer) -> Self {
        self.defer = Some(defer);
        self
    }

    /// Sets [`ephemeral`](Self::ephemeral).
    #[must_use]
    pub const fn ephemeral(mut self, ephemeral: bool) -> Self {
        self.ephemeral = Some(ephemeral);
        self
    }

    /// These settings, with each unset field taken from `parent`.
    #[must_use]
    pub const fn or(self, parent: Self) -> Self {
        Self {
            defer: match self.defer {
                Some(defer) => Some(defer),
                None => parent.defer,
            },
            ephemeral: match self.ephemeral {
                Some(ephemeral) => Some(ephemeral),
                None => parent.ephemeral,
            },
        }
    }
}

/// The users who own the application, for `owners_only` commands.
///
/// The client fills it when it starts, from the application's team (its
/// owner and its accepted admins and developers, not read-only members)
/// or its owner; [`ClientBuilder::owners`] sets a
/// fixed list instead, which the start-up read then leaves alone. Until
/// it is filled, `owners_only` commands refuse everyone. Cheap to clone;
/// clones share the list.
///
#[cfg_attr(
    feature = "gateway",
    doc = "[`ClientBuilder::owners`]: crate::client::ClientBuilder::owners"
)]
#[cfg_attr(
    not(feature = "gateway"),
    doc = "[`ClientBuilder::owners`]: crate#feature-flags"
)]
#[derive(Clone, Debug, Default)]
pub struct Owners(Arc<std::sync::RwLock<OwnerList>>);

#[derive(Debug, Default)]
struct OwnerList {
    users: Vec<UserId>,
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    fixed: bool,
    /// Whether they need no `user_permissions`.
    skip_permissions: bool,
}

impl Owners {
    /// A fixed list of `users`.
    pub fn new(users: impl IntoIterator<Item = UserId>) -> Self {
        Self(Arc::new(std::sync::RwLock::new(OwnerList {
            users: users.into_iter().collect(),
            fixed: true,
            skip_permissions: false,
        })))
    }

    /// Whether the owners may use commands without the permissions these ask
    /// of their users (`user_permissions`), as set with the method
    /// `owners_skip_permissions` of the client's or the HTTP bot's builder.
    pub fn skip_permissions(&self) -> bool {
        self.read().skip_permissions
    }

    /// The same list with [`skip_permissions`](Self::skip_permissions) set to
    /// `skip`, for a router without one of these builders, as in tests.
    #[must_use]
    pub fn with_skip_permissions(self, skip: bool) -> Self {
        self.set_skip_permissions(skip);
        self
    }

    /// Sets [`skip_permissions`](Self::skip_permissions) for all clones.
    pub(crate) fn set_skip_permissions(&self, skip: bool) {
        self.0
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .skip_permissions = skip;
    }

    /// Whether `user` is an owner.
    pub fn contains(&self, user: UserId) -> bool {
        self.read().users.contains(&user)
    }

    /// The owners.
    pub fn users(&self) -> Vec<UserId> {
        self.read().users.clone()
    }

    /// Replaces a list that is not fixed with `users` (the client's
    /// start-up read).
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    pub(crate) fn fill(&self, users: Vec<UserId>) {
        let mut list = self
            .0
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !list.fixed {
            list.users = users;
        }
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, OwnerList> {
        self.0
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Whether `user`, who lacks permissions a command asks of them (`error`), may
/// use it all the same, as an owner of a bot that
/// [lets them](Owners::skip_permissions).
pub(crate) fn owner_passes(states: &States, user: UserId, error: &Error) -> bool {
    let passes = states
        .get::<Owners>()
        .is_ok_and(|owners| owners.skip_permissions() && owners.contains(user));
    if passes {
        tracing::info!(%user, %error, "an owner of the bot uses a command without the permissions it asks for");
    }
    passes
}

/// Permissions as Discord sends them in an interaction.
fn read_permissions(value: Option<&RawValue>) -> Option<Permissions> {
    let bits = value?.as_str()?.parse::<u128>().ok()?;
    Some(Permissions::from_bits_retain(bits))
}

/// `required` without what `granted` covers; nothing for an administrator.
pub(crate) fn missing(required: Permissions, granted: Permissions) -> Permissions {
    if granted.contains(Permissions::ADMINISTRATOR) {
        Permissions::empty()
    } else {
        required.difference(granted)
    }
}

// discord: developers/interactions/receiving-and-responding.mdx,
// "Interaction Object": `member` (with `user`) in a guild, `user` in DMs.
/// The ID of the user who sent the interaction.
fn invoking_user(payload: &RawValue) -> Option<UserId> {
    let user = payload
        .get("member")
        .and_then(|member| member.get("user"))
        .or_else(|| payload.get("user"))?;
    user.get("id")?
        .as_str()?
        .parse::<u64>()
        .ok()
        .and_then(UserId::new)
}

/// The permissions a command needs when it is used: set with the
/// `user_permissions` and `bot_permissions` keys of `#[command]` and
/// `#[group]`, the builder methods of the same names, or by implementing
/// [`Command::permissions`].
///
/// These are checked by the framework, not by Discord, and are not part
/// of the definition sent to Discord. They complement
/// `default_permissions`, which only decides who *sees* the command by
/// default and which server admins can change.
///
/// Both sets are read from the interaction payload, so no cache is
/// needed: [`user`](Self::user) against `member.permissions` (the invoking
/// member's permissions in the channel, overwrites included) and
/// [`bot`](Self::bot) against `app_permissions` (the bot's permissions in
/// the channel). See [`check`](Self::check) for the exact rules.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct RequiredPermissions {
    /// What the invoking user must have (`user_permissions`).
    pub user: Permissions,
    /// What the bot must have in the channel (`bot_permissions`).
    pub bot: Permissions,
    /// Whether only the application's owners may use it (`owners_only`).
    pub owners_only: bool,
    /// The SKUs the invoking user (or their server) must be entitled to
    /// (`requires_sku`), in the order they were added, without repeats.
    /// Read them with [`skus`](Self::skus).
    skus: [Option<SkuId>; MAX_SKUS],
}

/// How many distinct SKUs one [`RequiredPermissions`] holds: enough for a
/// requirement on each level of a subcommand path (command, group,
/// subcommand) with room to spare.
const MAX_SKUS: usize = 8;

impl RequiredPermissions {
    /// No requirements.
    pub const fn new() -> Self {
        Self {
            user: Permissions::empty(),
            bot: Permissions::empty(),
            owners_only: false,
            skus: [None; MAX_SKUS],
        }
    }

    /// Requires an entitlement to `sku`, in addition to any SKU required
    /// already: users without one get a message with a premium button for
    /// the first SKU they lack instead of the command. See
    /// [`has_entitlement`] for what counts.
    ///
    /// # Panics
    ///
    /// When more than 8 distinct SKUs would be required; a SKU that is
    /// already required is not counted again.
    #[must_use]
    pub const fn requires_sku(mut self, sku: SkuId) -> Self {
        let mut index = 0;
        while index < MAX_SKUS {
            match self.skus[index] {
                Some(present) if present.get() == sku.get() => return self,
                Some(_) => index += 1,
                None => {
                    self.skus[index] = Some(sku);
                    return self;
                }
            }
        }
        panic!("a command can require at most 8 distinct SKUs");
    }

    /// The SKUs that must all be owned, in the order they were added: for
    /// a subcommand, its groups' first.
    pub fn skus(&self) -> impl Iterator<Item = SkuId> + '_ {
        self.skus.iter().map_while(|sku| *sku)
    }

    /// Allows only the application's owners (see [`Owners`]).
    #[must_use]
    pub const fn owners_only(self) -> Self {
        self.owners_only_if(true)
    }

    /// Allows only the application's owners if `condition` is true and
    /// drops that requirement if it is false, undoing an earlier
    /// [`owners_only`](Self::owners_only).
    #[must_use]
    pub const fn owners_only_if(mut self, condition: bool) -> Self {
        self.owners_only = condition;
        self
    }

    /// Adds `permissions` to what the invoking user must have.
    #[must_use]
    pub const fn user(mut self, permissions: Permissions) -> Self {
        self.user = self.user.union(permissions);
        self
    }

    /// Adds `permissions` to what the bot must have.
    #[must_use]
    pub const fn bot(mut self, permissions: Permissions) -> Self {
        self.bot = self.bot.union(permissions);
        self
    }

    /// Both requirements together: what a subcommand needs on top of its
    /// group's. Every requirement of both applies, SKUs included: a
    /// subcommand of a group that requires one SKU and that requires
    /// another itself needs both.
    ///
    /// # Panics
    ///
    /// As for [`requires_sku`](Self::requires_sku): when the two together
    /// require more than 8 distinct SKUs.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        let mut united = Self {
            user: self.user.union(other.user),
            bot: self.bot.union(other.bot),
            owners_only: self.owners_only || other.owners_only,
            skus: self.skus,
        };
        let mut index = 0;
        while index < MAX_SKUS {
            if let Some(sku) = other.skus[index] {
                united = united.requires_sku(sku);
            }
            index += 1;
        }
        united
    }

    /// Whether nothing is required.
    pub const fn is_empty(&self) -> bool {
        self.user.is_empty() && self.bot.is_empty() && !self.owners_only && self.skus[0].is_none()
    }

    /// Checks the requirements against `interaction`'s payload. The
    /// router runs this before a registered command's checks, cooldown
    /// and concurrency limit; call it yourself only for handlers
    /// registered without [`Command`] (with
    /// [`Router::command`](super::router::Router::command)).
    ///
    /// - The user requirement is checked first, against
    ///   `member.permissions`. Outside a server (DMs and group DMs, where
    ///   the payload has no `member`) there are no server permissions,
    ///   so it is skipped. A `member` without readable `permissions`
    ///   counts as having none: authority is never assumed.
    /// - The bot requirement is checked against `app_permissions`, which
    ///   Discord sends with every interaction (in DMs too, where it holds
    ///   the permissions the bot has there). If it is ever missing the
    ///   check is skipped, and a request the bot cannot make fails at
    ///   Discord instead.
    /// - `ADMINISTRATOR` satisfies every requirement, as it does on
    ///   Discord.
    /// - The bot's owners pass the user requirement when
    ///   [`Owners::skip_permissions`] is on.
    ///
    /// # Errors
    ///
    /// A [`MissingPermissions`](crate::error::ErrorKind::MissingPermissions)
    /// user error naming what is missing:
    /// [`Error::missing_user_permissions`] when the user lacks something,
    /// otherwise [`Error::missing_bot_permissions`] when the bot does. After
    /// those, [`Error::owners_only`] for someone who is not an owner of an
    /// owners-only command, and [`Error::missing_sku`] for the first SKU
    /// without an active entitlement.
    pub fn check(&self, interaction: &IncomingInteraction) -> Result<()> {
        let user = invoking_user(&interaction.payload);
        if let Err(error) = self.check_user(&interaction.payload)
            && !user.is_some_and(|user| owner_passes(&interaction.states, user, &error))
        {
            return Err(error);
        }
        self.check_bot(&interaction.payload)?;
        if self.owners_only {
            let owners = interaction.states.get::<Owners>().ok();
            // Without a known owner list nobody passes: authority is never
            // assumed.
            if !user.is_some_and(|user| owners.is_some_and(|owners| owners.contains(user))) {
                return Err(Error::owners_only());
            }
        }
        let now = interaction.responder.http().clock().wall();
        if let Some(sku) = self
            .skus()
            .find(|&sku| !has_entitlement(&interaction.payload, sku, now))
        {
            return Err(Error::missing_sku(sku));
        }
        Ok(())
    }

    /// Checks what the user needs.
    fn check_user(&self, payload: &RawValue) -> Result<()> {
        // discord: developers/interactions/receiving-and-responding.mdx,
        // "Interaction Object": `member` is sent only in a guild, and
        // developers/resources/guild.mdx, "Guild Member Object": its
        // `permissions` are "total permissions of the member in the
        // channel, including overwrites, returned when in the interaction
        // object".
        if !self.user.is_empty()
            && let Some(member) = payload.get("member")
        {
            let granted =
                read_permissions(member.get("permissions")).unwrap_or_else(Permissions::empty);
            let lacking = missing(self.user, granted);
            if !lacking.is_empty() {
                return Err(Error::missing_user_permissions(lacking));
            }
        }
        Ok(())
    }

    /// Checks what the bot needs.
    fn check_bot(&self, payload: &RawValue) -> Result<()> {
        // discord: developers/interactions/receiving-and-responding.mdx,
        // "Interaction Object": `app_permissions` is not optional; it is
        // the app's permissions "in the source location of the
        // interaction", and in (G)DMs includes ATTACH_FILES | EMBED_LINKS
        // | MENTION_EVERYONE (plus USE_EXTERNAL_EMOJIS in the bot's DM).
        if !self.bot.is_empty()
            && let Some(granted) = read_permissions(payload.get("app_permissions"))
        {
            let lacking = missing(self.bot, granted);
            if !lacking.is_empty() {
                return Err(Error::missing_bot_permissions(lacking));
            }
        }
        Ok(())
    }
}

/// A command: its definition and its handler.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a command",
    label = "expected a `#[command]` function",
    note = "put `#[command]` on the function; several commands go in as a tuple of up to 64, `(ping, ban)`, \
            and tuples nest. Buttons and menus belong in `.components(..)`, forms in `.modals(..)`"
)]
pub trait Command: MaybeSend + MaybeSync + 'static {
    /// The definition registered with Discord.
    fn spec(&self) -> CommandSpec;

    /// Handles one use of the command.
    fn call(&self, interaction: IncomingInteraction) -> BoxFuture<'static, Result>;

    /// Answers an autocomplete request for one of the command's options
    /// (see [`autocomplete`](super::autocomplete)). The default answers
    /// with no suggestions.
    fn autocomplete(&self, interaction: IncomingInteraction) -> BoxFuture<'static, Result> {
        Box::pin(async move {
            super::autocomplete::suggest(&interaction.responder, Vec::<String>::new()).await?;
            Ok(())
        })
    }
    /// Handles a use whose subcommand path (see [`Options::subcommand`])
    /// continues at `depth` below this command: a group picks the child
    /// named there. Other commands ignore `depth`.
    fn call_at(
        &self,
        interaction: IncomingInteraction,
        depth: usize,
    ) -> BoxFuture<'static, Result> {
        let _ = depth;
        self.call(interaction)
    }

    /// [`autocomplete`](Self::autocomplete) for a command `depth` levels
    /// down a subcommand path.
    fn autocomplete_at(
        &self,
        interaction: IncomingInteraction,
        depth: usize,
    ) -> BoxFuture<'static, Result> {
        let _ = depth;
        self.autocomplete(interaction)
    }

    /// Whether the cheap built-in checks run on the autocomplete request
    /// `interaction` before its completer, for the option it focuses
    /// `depth` levels down a subcommand path.
    ///
    /// The checks are the [`permissions_at`](Self::permissions_at)
    /// requirements (user and bot permissions, `owners_only`, SKUs) and
    /// the command's and its groups' `check` functions; cooldowns and
    /// concurrency limits never run on autocomplete. A request that fails
    /// them is answered with no suggestions, never with an error message,
    /// so a user who may not run a command cannot read its suggestions
    /// either.
    ///
    /// Default: `true`. `#[option(autocomplete = f, checks = false)]`
    /// turns the checks off for one option (for suggestions that are not
    /// sensitive and must stay fast), and a group asks the subcommand
    /// named at `depth`.
    fn autocomplete_checks_at(&self, interaction: &IncomingInteraction, depth: usize) -> bool {
        let _ = (interaction, depth);
        true
    }

    /// The command's own [`ResponseSettings`]. Default: none set.
    fn settings(&self) -> ResponseSettings {
        ResponseSettings::new()
    }

    /// The settings for a use `depth` levels down a subcommand path: a
    /// group returns its child's settings, filled in with its own.
    fn settings_at(&self, interaction: &IncomingInteraction, depth: usize) -> ResponseSettings {
        let _ = (interaction, depth);
        self.settings()
    }

    /// The command's own [`RequiredPermissions`] (for a group: what every
    /// subcommand needs). Default: none.
    fn permissions(&self) -> RequiredPermissions {
        RequiredPermissions::new()
    }

    /// The permissions a use `depth` levels down a subcommand path needs:
    /// a group returns its own together with its child's, so a group's
    /// requirements are inherited by its subcommands. The router checks
    /// the result of `permissions_at(interaction, 0)` before running the
    /// command.
    fn permissions_at(
        &self,
        interaction: &IncomingInteraction,
        depth: usize,
    ) -> RequiredPermissions {
        let _ = (interaction, depth);
        self.permissions()
    }

    /// The command's own [`Scope`]: the error handler and middleware that
    /// apply only to its uses (the `on_error` and `middleware` keys of
    /// `#[command]` and `#[group]`, or the builders' `on_error` and
    /// `middleware`). Default: an empty scope.
    fn scope(&self) -> Scope {
        Scope::new()
    }

    /// The scopes of a use `depth` levels down a subcommand path,
    /// outermost first: a group returns its own [`scope`](Self::scope)
    /// followed by its child's, so the group's middleware run around the
    /// subcommand's and the subcommand's error handler runs before the
    /// group's (see [`scope`](super::scope)). The router calls
    /// `scopes_at(interaction, 0)` for each use; empty scopes are
    /// skipped.
    fn scopes_at(&self, interaction: &IncomingInteraction, depth: usize) -> Vec<Scope> {
        let _ = (interaction, depth);
        vec![self.scope()]
    }

    /// How the command is invoked from messages, if it is a prefix
    /// command too (`#[command(prefix)]`); see
    /// [`prefix`](super::prefix). Default: `None`, slash only.
    fn prefix(&self) -> Option<super::prefix::PrefixSpec> {
        None
    }

    /// Whether the command is used from messages only (`prefix_only` on
    /// `#[command]`): it is not registered with Discord, has no slash
    /// form and receives no interactions, while [`prefix`](Self::prefix)
    /// and [`call_prefix`](Self::call_prefix) work as for a hybrid
    /// command. Its [`spec`](Self::spec) still gives the name and the
    /// descriptions that help listings show. A command that returns `true`
    /// here but no [`prefix`](Self::prefix) is never invoked.
    ///
    /// Default: `false`.
    fn is_prefix_only(&self) -> bool {
        false
    }

    /// Handles one use from a message. `ctx` answers the invoking message
    /// ([`Origin::Message`](super::ctx::Origin::Message)); the text after
    /// the command name is [`prefix_arguments`](super::prefix::prefix_arguments).
    /// Called only when [`prefix`](Self::prefix) returns `Some`, after the
    /// [`permissions`](Self::permissions) were checked.
    ///
    /// The default fails with an internal error.
    fn call_prefix(&self, ctx: super::ctx::Ctx) -> BoxFuture<'static, Result> {
        let _ = ctx;
        Box::pin(async {
            Err(Error::internal(
                "the command declares a prefix form but does not implement `call_prefix`",
            ))
        })
    }

    /// The subcommands of a prefix group (`#[group(prefix)]`): the commands
    /// a message can name after the group's name (`!config set ..`).
    /// Each must have a [`prefix`](Self::prefix) form; its name and
    /// aliases are matched like a command's. Default: none, the command
    /// itself is invoked.
    fn prefix_subcommands(&self) -> Vec<Arc<dyn Command>> {
        Vec::new()
    }

    /// Handles a use from a message `depth` levels down the subcommand
    /// path the framework resolved from the message (see
    /// [`prefix_subcommand_at`](super::prefix::prefix_subcommand_at)). A
    /// group runs its own checks and hands the use to the subcommand
    /// named at `depth` with `depth + 1`. The default calls
    /// [`call_prefix`](Self::call_prefix).
    fn call_prefix_at(&self, ctx: super::ctx::Ctx, depth: usize) -> BoxFuture<'static, Result> {
        let _ = depth;
        self.call_prefix(ctx)
    }

    /// Every permission the bot may need for some use of the command: its
    /// own [`bot`](RequiredPermissions::bot) requirement and, for a group,
    /// each subcommand's. Used for a least-privilege invite link (see
    /// [`PermissionsExt::from_commands`](crate::ext::PermissionsExt::from_commands)).
    fn all_bot_permissions(&self) -> Permissions {
        self.permissions().bot
    }

    /// Names the shared values the command cannot run without, for the
    /// warning when the bot is built. Not a public API.
    #[doc(hidden)]
    fn needs_states(&self, needs: &mut super::needs::StateNeeds) {
        let _ = needs;
    }

    /// Whether the command (for a group: the whole group) is left out of
    /// help listings such as the built-in
    /// [`help`](crate::builtins::help) command (the `hidden` key of
    /// `#[command]` and `#[group]`, or the builders' `hidden`).
    ///
    /// Hiding only changes what help shows: a hidden command is still
    /// registered with Discord, appears in Discord's command picker as
    /// usual and runs for everyone allowed to use it. Use
    /// `default_permissions` or `owners_only` to limit who sees or runs
    /// it. Default: `false`.
    fn is_hidden(&self) -> bool {
        false
    }

    /// The heading under which help listings such as the built-in
    /// [`help`](crate::builtins::help) show the command and, for a group,
    /// all its subcommands (the `category` key of `#[command]` and
    /// `#[group]`, or the builders' `category`). Discord knows nothing of
    /// it. The category of a subcommand is not used: its group's is.
    ///
    /// Default: `None`, listed before every heading.
    fn category(&self) -> Option<String> {
        None
    }

    /// What the command does in more words, for help listings (the `help`
    /// key of `#[command]` and `#[group]`, or the builders' `help`): how to
    /// use it, examples. Discord knows nothing of it. Default: `None`.
    fn help(&self) -> Option<String> {
        None
    }

    /// The [`help`](Self::help) of the subcommand at `path` below this
    /// command, read as for [`is_hidden_at`](Self::is_hidden_at). A group
    /// asks its subcommands; the default knows its own only.
    fn help_at(&self, path: &[&str]) -> Option<String> {
        if path.is_empty() { self.help() } else { None }
    }

    /// Whether the subcommand at `path` below this command is hidden from
    /// help listings: `[]` is the command itself, `["add"]` its
    /// subcommand `add`, `["admin", "purge"]` the subcommand `purge` of
    /// its subcommand group `admin`.
    ///
    /// The default answers [`is_hidden`](Self::is_hidden) for every path.
    /// A group answers `true` when it is hidden itself, and otherwise asks
    /// the child named first in `path` with the rest of it, so hiding a
    /// group hides all of its subcommands and hiding a subcommand hides
    /// only that one.
    fn is_hidden_at(&self, path: &[&str]) -> bool {
        let _ = path;
        self.is_hidden()
    }

    /// Whether only the application's [`Owners`] may use the subcommand at
    /// `path` below this command (`owners_only` on it or on a group above
    /// it); `path` is read as for [`is_hidden_at`](Self::is_hidden_at).
    ///
    /// Help listings such as the built-in
    /// [`help`](crate::builtins::help) command show such commands to the
    /// owners only. This only changes what help shows; the router decides
    /// who may run a command from [`permissions_at`](Self::permissions_at).
    ///
    /// The default answers [`permissions`](Self::permissions)`().owners_only`
    /// for every path. A group answers `true` when it is owners-only
    /// itself, and otherwise asks the child named first in `path` with the
    /// rest of it, matching how a group's requirements are inherited by
    /// its subcommands.
    fn is_owners_only_at(&self, path: &[&str]) -> bool {
        let _ = path;
        self.permissions().owners_only
    }

    /// What a member needs to use the subcommand at `path` below this command
    /// (`user_permissions` on it and on the groups above it); `path` is read
    /// as for [`is_hidden_at`](Self::is_hidden_at).
    ///
    /// Help listings such as the built-in
    /// [`help`](crate::builtins::help) command leave out what the member may
    /// not use. As with [`is_owners_only_at`](Self::is_owners_only_at), the
    /// router decides who may run a command.
    ///
    /// The default answers [`permissions`](Self::permissions)`().user` for
    /// every path. A group adds its own to those of the child named first in
    /// `path`.
    fn user_permissions_at(&self, path: &[&str]) -> Permissions {
        let _ = path;
        self.permissions().user
    }

    /// Whether this is a group that looks for a subcommand it does not
    /// know among those added from elsewhere (`App::extend_group`): the
    /// groups of `#[group]` and `GroupBuilder` do.
    #[doc(hidden)]
    fn takes_extensions(&self) -> bool {
        false
    }
}

/// The subcommand name at `depth` of `interaction`'s path, for groups.
///
/// # Errors
///
/// An internal [`Error`] when the path is shorter: the registered command
/// does not match the code.
pub(crate) fn subcommand_at(interaction: &IncomingInteraction, depth: usize) -> Result<String> {
    Options::of(interaction)
        .subcommand()
        .get(depth)
        .map(|name| (*name).to_owned())
        .ok_or_else(|| {
            Error::internal("no subcommand was given; is the registered command out of date?")
                .outdated_command()
        })
}

/// The error for a subcommand the group does not know.
pub(crate) fn unknown_subcommand(name: &str) -> Error {
    Error::internal(format!(
        "unknown subcommand `{name}`; is the registered command out of date?"
    ))
    .outdated_command()
}

/// The option being typed in an autocomplete request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Focused {
    /// The option's name.
    pub name: String,
    /// What the user typed so far, as text. For number options it can be
    /// incomplete (`""`, `"-"`, `"1e"`), so parse it leniently.
    pub raw: String,
}

/// A type a slash command option can be read as.
///
/// Implemented for `String`, the integer types, `f64`, `bool`, user,
/// channel, role, mentionable and attachment IDs, the objects those IDs
/// name (see [`resolved`](super::resolved): users, members, roles,
/// channels and attachments), types read from the text of a STRING option
/// (`Duration`, `MessageLink`, `AnyEmoji` and others), and `Option<T>` of
/// these (an optional option).
///
/// A type made from the option's value alone implements
/// [`from_value`](Self::from_value). A type that needs the objects
/// Discord sent along (the interaction's resolved data) also implements
/// [`from_resolved`](Self::from_resolved), which is what
/// [`Options::get`] calls.
pub trait SlashOption: Sized {
    /// The option's type.
    const KIND: OptionKind;
    /// Whether the user must give it.
    const REQUIRED: bool = true;

    /// Reads the value Discord sent (`None` when the user left it out).
    ///
    /// # Errors
    ///
    /// A [`OptionError`] when the value is missing or has the wrong type.
    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError>;

    /// Reads the value Discord sent together with the interaction's
    /// `resolved` data, for types that turn an ID into the object it
    /// names. [`Options::get`] and [`Options::partial`] call this. The
    /// default calls [`from_value`](Self::from_value).
    ///
    /// # Errors
    ///
    /// A [`OptionError`] when the value is missing, has the wrong type or
    /// names an object the interaction holds no data for; see
    /// [`OptionErrorKind`] for which errors are shown to the user.
    fn from_resolved(
        value: Option<&RawValue>,
        resolved: &Resolved<'_>,
    ) -> Result<Self, OptionError> {
        let _ = resolved;
        Self::from_value(value)
    }

    /// The option's definition, for the command's [`CommandSpec`].
    fn option(name: &str, description: &str) -> CommandOption {
        let option = CommandOption::new(Self::KIND, name, description);
        if Self::REQUIRED {
            option.required()
        } else {
            option
        }
    }
}

/// A group of options read together: a struct whose fields are options.
/// Derive it with `#[derive(rda::Args)]`; as a command parameter its
/// options are flattened into the command's.
pub trait Args: Sized {
    /// The fields' option definitions, in order.
    fn options() -> Vec<CommandOption>;

    /// Reads every field.
    ///
    /// # Errors
    ///
    /// Those of [`Options::get`]: an internal [`Error`] when an option is
    /// missing or mistyped, a user error when its value cannot be used.
    fn read(options: &Options<'_>) -> Result<Self>;

    /// Suggestions for `focused` if one of the fields completes it.
    fn complete<'a>(
        ctx: &'a AutocompleteCtx,
        focused: &'a Focused,
    ) -> Option<BoxFuture<'a, Result<Vec<Suggestion>>>> {
        let _ = (ctx, focused);
        None
    }

    /// Whether the field option `option` opted out of the built-in checks
    /// on autocomplete (`#[option(autocomplete = f, checks = false)]`;
    /// see [`Command::autocomplete_checks_at`]). Default: `false`.
    fn autocomplete_unchecked(option: &str) -> bool {
        let _ = option;
        false
    }
}

/// How the `#[command]` macro treats a parameter: as one option
/// ([`SlashOption`]) or as a flattened group ([`Args`]). The compiler picks
/// the one impl that applies, which the macro cannot do from tokens.
pub(crate) mod param {
    use rda_base::rt::MaybeSend;

    use super::super::ctx::{Ctx, Extract};
    use super::super::modal::Modal;
    use super::super::needs::StateNeeds;
    use super::{
        Args, AutocompleteCtx, BoxFuture, CommandOption, Focused, Result, SlashOption, Suggestion,
    };

    /// Marks [`SlashOption`] parameters.
    pub struct OptionMarker;
    /// Marks [`Args`] parameters.
    pub struct ArgsMarker;
    /// Marks [`Extract`] parameters.
    pub struct ExtractMarker;
    /// Marks [`Modal`] form parameters.
    pub struct ModalMarker;

    /// A command parameter.
    #[diagnostic::on_unimplemented(
        message = "`{Self}` can't be a command parameter",
        label = "not an option or extractor type",
        note = "use a type implementing `SlashOption` (String, integers, f64, bool, IDs, \
                User, Member, Role, a channel type, Mentionable, Attachment, \
                `Message` (with the `cache` feature), a `#[derive(Choice)]` enum or `Option` \
                of these), a `#[derive(Args)]` struct \
                or an extractor (`State<T>` or a type implementing `Extract`)"
    )]
    pub trait Param<M>: Sized {
        /// The parameter's option definitions (none for extractors).
        fn param_options(name: &str, description: &str) -> Vec<CommandOption>;
        /// Reads the parameter for one use.
        ///
        /// # Errors
        ///
        /// As for [`Options::get`](super::Options::get) or
        /// [`Extract::extract`].
        fn param_read<'a>(ctx: &'a Ctx, name: &'a str) -> BoxFuture<'a, Result<Self>>;
        /// Suggestions for `focused`, if the parameter completes it.
        fn param_complete<'a>(
            _ctx: &'a AutocompleteCtx,
            _focused: &'a Focused,
        ) -> Option<BoxFuture<'a, Result<Vec<Suggestion>>>> {
            None
        }
        /// Whether the parameter's option `option` opted out of the
        /// built-in checks on autocomplete.
        fn param_autocomplete_unchecked(_option: &str) -> bool {
            false
        }
        /// Names the shared values the parameter cannot do without.
        fn param_needs_states(_needs: &mut StateNeeds) {}
    }

    impl<T: SlashOption + MaybeSend + 'static> Param<OptionMarker> for T {
        fn param_options(name: &str, description: &str) -> Vec<CommandOption> {
            vec![T::option(name, description)]
        }

        fn param_read<'a>(ctx: &'a Ctx, name: &'a str) -> BoxFuture<'a, Result<Self>> {
            let value = ctx.options().get(name);
            Box::pin(async move { value })
        }
    }

    impl<T: Args + MaybeSend + 'static> Param<ArgsMarker> for T {
        fn param_options(_: &str, _: &str) -> Vec<CommandOption> {
            T::options()
        }

        fn param_read<'a>(ctx: &'a Ctx, _: &'a str) -> BoxFuture<'a, Result<Self>> {
            let value = T::read(&ctx.options());
            Box::pin(async move { value })
        }

        fn param_complete<'a>(
            ctx: &'a AutocompleteCtx,
            focused: &'a Focused,
        ) -> Option<BoxFuture<'a, Result<Vec<Suggestion>>>> {
            T::complete(ctx, focused)
        }

        fn param_autocomplete_unchecked(option: &str) -> bool {
            T::autocomplete_unchecked(option)
        }
    }

    impl<T: Modal + MaybeSend + 'static> Param<ModalMarker> for T {
        fn param_options(_: &str, _: &str) -> Vec<CommandOption> {
            Vec::new()
        }

        fn param_read<'a>(ctx: &'a Ctx, _: &'a str) -> BoxFuture<'a, Result<Self>> {
            let form = match ctx.interaction() {
                Some(interaction) => T::read(interaction),
                None => Err(crate::Error::needs_interaction()),
            };
            Box::pin(async move { form })
        }
    }

    impl<T: Extract + MaybeSend + 'static> Param<ExtractMarker> for T {
        fn param_options(_: &str, _: &str) -> Vec<CommandOption> {
            Vec::new()
        }

        fn param_read<'a>(ctx: &'a Ctx, _: &'a str) -> BoxFuture<'a, Result<Self>> {
            Box::pin(T::extract(ctx))
        }

        fn param_needs_states(needs: &mut StateNeeds) {
            T::needs_states(needs);
        }
    }

    /// Marks message parameters: a STRING option with a message link or
    /// ID, fetched when the command runs.
    #[cfg(feature = "cache")]
    pub struct MessageMarker;

    /// A message, named in a STRING option by link or ID and fetched as in
    /// a prefix command: only messages of the server the command was used
    /// in that the user can read.
    #[cfg(feature = "cache")]
    impl Param<MessageMarker> for rda_model::message::Message {
        fn param_options(name: &str, description: &str) -> Vec<CommandOption> {
            vec![String::option(name, description)]
        }

        fn param_read<'a>(ctx: &'a Ctx, name: &'a str) -> BoxFuture<'a, Result<Self>> {
            Box::pin(async move {
                let text: String = ctx.options().get(name)?;
                let label = format!("Option `{name}`");
                crate::interaction::prefix::read_message(ctx, text.trim(), &label)
                    .await?
                    .ok_or_else(|| {
                        let shown = text.replace('`', "'");
                        let mut error = super::OptionError::invalid_text(
                            crate::texts::OPTION_NOT_A_MESSAGE,
                            format!("is not a message link or ID: `{shown}`."),
                        );
                        error.name = name.to_owned();
                        error.into_error()
                    })
            })
        }
    }

    /// An optional message; see the impl for `Message`.
    #[cfg(feature = "cache")]
    impl Param<MessageMarker> for Option<rda_model::message::Message> {
        fn param_options(name: &str, description: &str) -> Vec<CommandOption> {
            vec![Option::<String>::option(name, description)]
        }

        fn param_read<'a>(ctx: &'a Ctx, name: &'a str) -> BoxFuture<'a, Result<Self>> {
            Box::pin(async move {
                match ctx.options().get::<Option<String>>(name)? {
                    None => Ok(None),
                    Some(_) => {
                        <rda_model::message::Message as Param<MessageMarker>>::param_read(ctx, name)
                            .await
                            .map(Some)
                    }
                }
            })
        }
    }
}

/// An option that could not be read. Its [`kind`](Self::kind) says
/// whether the code is at fault or the user, see [`OptionErrorKind`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct OptionError {
    /// The option's name (empty until [`Options::get`] fills it in).
    pub name: String,
    /// What was wrong, as the end of a sentence about the option
    /// ("is missing", "is not a member of this server.").
    pub what: Cow<'static, str>,
    /// Who is at fault, and how the error reaches the user.
    pub kind: OptionErrorKind,
    /// The key of the framework text that translates `what`, for a value
    /// RDA itself refuses (such as a malformed duration).
    text: Option<&'static str>,
}

/// The kind of an [`OptionError`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum OptionErrorKind {
    /// The option is missing or has an unexpected type: the registered
    /// command and the code disagree. An internal error; the user reads that
    /// the command was changed and to try again in a moment.
    Mismatch,
    /// The option needs a server and the command was used outside one,
    /// such as a [`Member`](super::resolved::Member) in a DM. A user
    /// error ("This only works in a server."); `Option<T>` reads as
    /// `None`.
    OutsideGuild,
    /// The option names something the interaction has no data for, such
    /// as a user who is not a member of the server. A user error;
    /// `Option<T>` reads as `None`.
    Unavailable,
    /// The user gave a value the option does not accept, such as a file
    /// of the wrong type. A user error, also for `Option<T>`.
    Invalid,
}

impl OptionError {
    /// A [`Mismatch`](OptionErrorKind::Mismatch) error: the option `what`
    /// ("is not one of the choices").
    pub fn new(what: impl Into<Cow<'static, str>>) -> Self {
        Self::of(OptionErrorKind::Mismatch, what)
    }

    /// An [`OutsideGuild`](OptionErrorKind::OutsideGuild) error.
    pub fn outside_guild() -> Self {
        Self::of(OptionErrorKind::OutsideGuild, "only works in a server.")
    }

    /// An [`Unavailable`](OptionErrorKind::Unavailable) error; `what` is
    /// shown to the user after the option's name.
    pub fn unavailable(what: impl Into<Cow<'static, str>>) -> Self {
        Self::of(OptionErrorKind::Unavailable, what)
    }

    /// An [`Invalid`](OptionErrorKind::Invalid) error; `what` is shown to
    /// the user after the option's name.
    pub fn invalid(what: impl Into<Cow<'static, str>>) -> Self {
        Self::of(OptionErrorKind::Invalid, what)
    }

    fn of(kind: OptionErrorKind, what: impl Into<Cow<'static, str>>) -> Self {
        Self {
            name: String::new(),
            what: what.into(),
            kind,
            text: None,
        }
    }

    /// An [`Invalid`](OptionErrorKind::Invalid) error whose text is the
    /// framework text `key`, with the option's name as `$option`.
    pub(crate) fn invalid_text(key: &'static str, what: impl Into<Cow<'static, str>>) -> Self {
        Self::invalid(what).translated(key)
    }

    /// Gives the error the framework text `key`, with the option's name as
    /// `$option`.
    pub(crate) fn translated(mut self, key: &'static str) -> Self {
        self.text = Some(key);
        self
    }

    /// Whether an optional option reads as `None` instead of failing.
    fn means_absent(&self) -> bool {
        matches!(
            self.kind,
            OptionErrorKind::OutsideGuild | OptionErrorKind::Unavailable
        )
    }

    /// The error a handler sees for the option `name`.
    pub(crate) fn into_error_of(mut self, name: &str) -> Error {
        self.name = name.to_owned();
        self.into_error()
    }

    /// The error a handler sees: internal for a mismatch, a user error
    /// otherwise.
    fn into_error(self) -> Error {
        match self.kind {
            OptionErrorKind::OutsideGuild => Error::user_text(crate::texts::GUILD_ONLY, GUILD_ONLY),
            OptionErrorKind::Invalid | OptionErrorKind::Unavailable if self.text.is_some() => {
                let english = self.to_string();
                let key = self.text.unwrap_or_default();
                Error::user_text_with(
                    key,
                    &english,
                    vec![("option", crate::texts::Value::Text(self.name))],
                )
            }
            OptionErrorKind::Unavailable | OptionErrorKind::Invalid => {
                Error::user(self.to_string())
            }
            OptionErrorKind::Mismatch => Error::from(self).outdated_command(),
        }
    }
}

impl fmt::Display for OptionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            OptionErrorKind::Mismatch => write!(
                f,
                "option `{}` {}; is the registered command out of date?",
                self.name, self.what
            ),
            _ => write!(f, "`{}` {}", self.name, self.what),
        }
    }
}

impl std::error::Error for OptionError {}

fn wrong(what: &'static str) -> OptionError {
    OptionError::new(what)
}

fn required(value: Option<&RawValue>) -> Result<&RawValue, OptionError> {
    value.ok_or_else(|| wrong("is missing"))
}

impl SlashOption for String {
    const KIND: OptionKind = OptionKind::String;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        let text = required(value)?
            .as_str()
            .ok_or_else(|| wrong("is not text"))?;
        Ok(text.to_owned())
    }
}

impl SlashOption for i64 {
    const KIND: OptionKind = OptionKind::Integer;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        required(value)?
            .as_i64()
            .ok_or_else(|| wrong("is not a whole number"))
    }
}

impl SlashOption for f64 {
    const KIND: OptionKind = OptionKind::Number;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        match required(value)? {
            RawValue::Float(number) => Ok(*number),
            #[expect(clippy::cast_precision_loss, reason = "Discord numbers are doubles")]
            RawValue::Int(number) => Ok(*number as f64),
            _ => Err(wrong("is not a number")),
        }
    }
}

impl SlashOption for bool {
    const KIND: OptionKind = OptionKind::Boolean;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        match required(value)? {
            RawValue::Bool(value) => Ok(*value),
            _ => Err(wrong("is not true or false")),
        }
    }
}

macro_rules! narrow_integer {
    ($($type:ty),* $(,)?) => {$(
        /// Read as `i64` and checked to fit.
        impl SlashOption for $type {
            const KIND: OptionKind = OptionKind::Integer;

            fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
                let number = i64::from_value(value)?;
                <$type>::try_from(number).map_err(|_| wrong("is out of range"))
            }

            /// Limited to the type's range, so Discord rejects other
            /// values before the bot sees them.
            fn option(name: &str, description: &str) -> CommandOption {
                // discord: developers/interactions/application-commands.mdx,
                // "Application Command Option Type": INTEGER options take
                // values from -(2^53 - 1) to 2^53 - 1.
                #[allow(clippy::cast_precision_loss, reason = "2^53 - 1 converts exactly")]
                const LIMIT: f64 = rda_model::command::INTEGER_MAX as f64;
                #[allow(clippy::cast_precision_loss, reason = "only 64-bit limits lose precision, and they are clamped to Discord's range")]
                let range = ((<$type>::MIN as f64).max(-LIMIT), (<$type>::MAX as f64).min(LIMIT));
                CommandOption::new(OptionKind::Integer, name, description)
                    .required()
                    .value_range(Some(range.0), Some(range.1))
            }
        }
    )*};
}

narrow_integer!(i8, i16, i32, isize, u8, u16, u32, u64, usize);

/// IDs arrive as strings.
fn id<M>(value: Option<&RawValue>) -> Result<Id<M>, OptionError> {
    let text = required(value)?
        .as_str()
        .ok_or_else(|| wrong("is not an ID"))?;
    text.parse().map_err(|_| wrong("is not an ID"))
}

macro_rules! id_option {
    ($($type:ty => $kind:ident),* $(,)?) => {$(
        impl SlashOption for $type {
            const KIND: OptionKind = OptionKind::$kind;

            fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
                id(value)
            }
        }
    )*};
}

id_option! {
    UserId => User,
    ChannelId => Channel,
    RoleId => Role,
    GenericId => Mentionable,
    AttachmentId => Attachment,
}

// discord: developers/interactions/application-commands.mdx,
// "Application Command Option Type": Discord has no duration type, so a
// duration is a STRING option the bot parses.
/// A duration the user types, such as `30s`, `10m`, `2h`, `1d`, `1w` or
/// `1h30m`: a string option, parsed when the command runs.
///
/// The text is whole numbers each followed by a unit, in any ASCII case,
/// optionally separated by spaces (`1h 30m`, `3 days`): `s`/`sec`/
/// `second(s)`, `m`/`min`/`minute(s)`, `h`/`hr`/`hour(s)`, `d`/`day(s)`
/// and `w`/`week(s)`. A bare number is refused, since `10` could mean
/// seconds or minutes. It is the same syntax a prefix command reads for
/// a `Duration` parameter, so a hybrid command accepts the same text in
/// both forms.
///
/// Text that does not parse is a user error, shown in the user's
/// language: "`duration` is not a duration such as `10m`, `2h` or
/// `1h30m`." (framework text `rda-invalid-duration`, with the option's
/// name as `$option`; German built in). `0s` parses as
/// [`Duration::ZERO`](std::time::Duration::ZERO): give the range your
/// command allows (for example Discord's 28-day limit for timeouts) with
/// `min` and `max`; a user outside of it is told the limit.
///
/// # Examples
///
/// ```no_run
/// use rda::prelude::*;
///
/// /// Starts a timer
/// #[command]
/// async fn timer(
///     ctx: Ctx,
///     #[option(desc = "How long, such as 10m or 1h30m", min = secs(10), max = days(1))]
///     length: Duration,
/// ) -> Result {
///     ctx.reply(format!("Timer set for {} seconds.", length.as_secs()))
///         .await?;
///     Ok(())
/// }
/// # let _ = timer;
/// ```
impl SlashOption for std::time::Duration {
    const KIND: OptionKind = OptionKind::String;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        use rda_model::utils::args::FromArg as _;

        let text = required(value)?
            .as_str()
            .ok_or_else(|| wrong("is not text"))?;
        Self::from_arg(text).map_err(|_| {
            OptionError::invalid_text(
                crate::texts::INVALID_DURATION,
                "is not a duration such as `10m`, `2h` or `1h30m`.",
            )
        })
    }
}

/// A link to a message, from a STRING option: what the Discord client
/// copies with "Copy Message Link". See
/// [`MessageLink`](rda_model::utils::args::MessageLink) for the accepted
/// forms; it reads the same way from a prefix command's text.
///
/// Text that is not a message link is a user error naming the option and
/// showing what a link looks like. Fetch the message with the link's channel and message
/// IDs; the link alone does not say whether it exists.
impl SlashOption for rda_model::utils::args::MessageLink {
    const KIND: OptionKind = OptionKind::String;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        let text = required(value)?
            .as_str()
            .ok_or_else(|| wrong("is not text"))?;
        Self::parse(text.trim()).ok_or_else(|| {
            OptionError::invalid_text(
                crate::texts::OPTION_NOT_A_MESSAGE,
                "is not a message link such as \
                 `https://discord.com/channels/123/456/789`.",
            )
        })
    }
}

/// Any emoji, from a STRING option: a Unicode emoji or a custom one, which the
/// client writes as `<:name:id>`. Other text is a user error that names the
/// option. See [`AnyEmoji`](rda_model::utils::args::AnyEmoji).
impl SlashOption for rda_model::utils::args::AnyEmoji {
    const KIND: OptionKind = OptionKind::String;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        let text = required(value)?
            .as_str()
            .ok_or_else(|| wrong("is not text"))?;
        Self::parse(text).ok_or_else(|| {
            OptionError::invalid_text(crate::texts::INVALID_EMOJI, "is not an emoji.")
        })
    }
}

/// A point in time, from a STRING option: a timestamp of Discord's message
/// markup (`<t:1766700000>` or `<t:1766700000:R>`), or a time in RFC 3339
/// with its offset (`2027-01-31T18:00:00Z`). Say in the option's description
/// what it takes. For "in two hours", take a `Duration`.
///
/// Other text is a user error (framework text `rda-invalid-time`, with the
/// option's name as `$option`; German built in). A time in the past is read
/// like any other: compare it with the clock where that matters.
///
/// # Examples
///
/// ```no_run
/// use rda::model::format::TimestampStyle;
/// use rda::model::timestamp::Timestamp;
/// use rda::prelude::*;
///
/// /// Announces a raid
/// #[command]
/// async fn raid(ctx: Ctx, #[option(desc = "When it starts, such as <t:1766700000>")] start: Timestamp) -> Result {
///     ctx.reply(format!("The raid starts {}.", start.format(TimestampStyle::Relative))).await?;
///     Ok(())
/// }
/// # let _ = raid;
/// ```
impl SlashOption for rda_model::timestamp::Timestamp {
    const KIND: OptionKind = OptionKind::String;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        use rda_model::utils::args::FromArg as _;

        let text = required(value)?
            .as_str()
            .ok_or_else(|| wrong("is not text"))?;
        Self::from_arg(text).map_err(|_| {
            OptionError::invalid_text(
                crate::texts::INVALID_TIME,
                "is not a time such as `<t:1766700000>`.",
            )
        })
    }
}

/// A color, from a STRING option: `#5865F2`, `0x5865F2`, `#fff` or a name
/// such as `blue`; see [`Color::parse`](rda_model::color::Color::parse).
/// Other text is a user error (framework text `rda-invalid-color`, with the
/// option's name as `$option`; German built in).
impl SlashOption for rda_model::color::Color {
    const KIND: OptionKind = OptionKind::String;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        let text = required(value)?
            .as_str()
            .ok_or_else(|| wrong("is not text"))?;
        Self::parse(text).ok_or_else(|| {
            OptionError::invalid_text(
                crate::texts::INVALID_COLOR,
                "is not a color such as `#5865F2` or `blue`.",
            )
        })
    }
}

/// The code of an invite, from a STRING option with the code or the link; see
/// [`InviteCode`](rda_model::utils::args::InviteCode) for the accepted
/// forms. It says nothing about whether the invite works: look it up with
/// [`fetch_invite`](crate::ext::fetch_invite). Other text is a user error
/// (framework text `rda-invalid-invite`; German built in).
impl SlashOption for rda_model::utils::args::InviteCode {
    const KIND: OptionKind = OptionKind::String;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        let text = required(value)?
            .as_str()
            .ok_or_else(|| wrong("is not text"))?;
        Self::parse(text).ok_or_else(|| {
            OptionError::invalid_text(
                crate::texts::INVALID_INVITE,
                "is not an invite such as `https://discord.gg/abc`.",
            )
        })
    }
}

/// The ID of a custom emoji, from a STRING option with the emoji
/// (`<:name:id>`) or the ID alone. A Unicode emoji has none: to take both,
/// use [`AnyEmoji`](rda_model::utils::args::AnyEmoji). Other text is a user
/// error (framework text `rda-invalid-custom-emoji`; German built in).
impl SlashOption for rda_model::id::EmojiId {
    const KIND: OptionKind = OptionKind::String;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        use rda_model::utils::args::FromArg as _;

        let text = required(value)?
            .as_str()
            .ok_or_else(|| wrong("is not text"))?;
        Self::from_arg(text).map_err(|_| {
            OptionError::invalid_text(
                crate::texts::INVALID_CUSTOM_EMOJI,
                "is not a server's own emoji.",
            )
        })
    }
}

impl<T: SlashOption> SlashOption for Option<T> {
    const KIND: OptionKind = T::KIND;
    const REQUIRED: bool = false;

    /// `T`'s definition (choices, ranges and all), made optional.
    fn option(name: &str, description: &str) -> CommandOption {
        T::option(name, description).optional()
    }

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        Self::from_resolved(value, &Resolved::default())
    }

    /// `None` when the user left the option out, and when `T` reports the
    /// value as [outside a server](OptionErrorKind::OutsideGuild) or
    /// [unavailable](OptionErrorKind::Unavailable).
    fn from_resolved(
        value: Option<&RawValue>,
        resolved: &Resolved<'_>,
    ) -> Result<Self, OptionError> {
        match value {
            None | Some(RawValue::Null) => Ok(None),
            Some(value) => match T::from_resolved(Some(value), resolved) {
                Ok(value) => Ok(Some(value)),
                Err(error) if error.means_absent() => Ok(None),
                Err(error) => Err(error),
            },
        }
    }
}

/// The options of a slash command use, with subcommands unwrapped.
#[derive(Clone, Debug)]
pub struct Options<'a> {
    data: Option<&'a CommandData>,
    subcommand: Vec<&'a str>,
    options: &'a [Parsed<CommandDataOption>],
    resolved: Resolved<'a>,
}

impl<'a> Options<'a> {
    /// The options of `interaction` (none for other interaction types).
    /// If a subcommand was used, these are the subcommand's options.
    pub fn of(interaction: &'a IncomingInteraction) -> Self {
        Self::from_data(interaction.data().as_command(), interaction.core.guild_id)
    }

    /// No options, for a use without interaction data (a prefix
    /// command).
    pub(crate) fn empty() -> Self {
        Self::from_data(None, None)
    }

    /// The options of the command data `data`, used in the server
    /// `guild`; `None` for a use in a direct message.
    pub fn from_data(data: Option<&'a CommandData>, guild: Option<GuildId>) -> Self {
        Self {
            data,
            subcommand: data.map(CommandData::subcommand_path).unwrap_or_default(),
            options: data.map_or(&[], CommandData::leaf_options),
            // discord: developers/interactions/receiving-and-responding.mdx,
            // "Application Command Data Structure": `resolved` sits next to
            // the top-level `options`, also when a subcommand was used.
            resolved: Resolved::new(data.map(|data| &data.resolved), guild),
        }
    }

    /// The typed command data the options come from; `None` for a prefix
    /// command and for interactions that are not commands.
    pub fn data(&self) -> Option<&'a CommandData> {
        self.data
    }

    /// The objects Discord sent for the IDs in the options.
    pub fn resolved(&self) -> Resolved<'a> {
        self.resolved
    }

    /// The subcommand path used (`["config", "set"]` for
    /// `/settings config set`), empty without subcommands.
    pub fn subcommand(&self) -> &[&'a str] {
        &self.subcommand
    }

    /// The option `name`, if given and readable.
    fn find(&self, name: &str) -> Option<&'a CommandDataOption> {
        self.options
            .iter()
            .filter_map(Parsed::value)
            .find(|option| option.name == name)
    }

    /// The raw value of option `name`, if given.
    pub fn raw(&self, name: &str) -> Option<&'a RawValue> {
        self.find(name)?.value.as_ref()
    }

    /// The option being typed, in an autocomplete request.
    pub fn focused(&self) -> Option<Focused> {
        let option = self
            .options
            .iter()
            .filter_map(Parsed::value)
            .find(|option| option.focused)?;
        let raw = match &option.value {
            Some(RawValue::String(text)) => text.to_string(),
            Some(RawValue::Int(number)) => number.to_string(),
            Some(RawValue::UInt(number)) => number.to_string(),
            Some(RawValue::Float(number)) => number.to_string(),
            _ => String::new(),
        };
        Some(Focused {
            name: option.name.to_string(),
            raw,
        })
    }

    /// Option `name` as a `T` if it is given and valid, `None` otherwise.
    /// Never fails: in an autocomplete request the other options may be
    /// half-typed.
    pub fn partial<T: SlashOption>(&self, name: &str) -> Option<T> {
        self.raw(name)
            .and_then(|value| T::from_resolved(Some(value), &self.resolved).ok())
    }

    /// Option `name` as a `T`; use `Option<T>` for an optional option.
    ///
    /// # Errors
    ///
    /// An internal [`Error`] wrapping [`OptionError`] when the option is
    /// missing or has another type, which means the registered command
    /// does not match the code. A user [`Error`] when the value cannot be
    /// used: a [`Member`](super::resolved::Member) outside a server ("This
    /// only works in a server."), a user who is not a member, or a value
    /// the option rejects (see [`OptionErrorKind`]).
    pub fn get<T: SlashOption>(&self, name: &str) -> Result<T> {
        T::from_resolved(self.raw(name), &self.resolved).map_err(|error| error.into_error_of(name))
    }
}

/// Whether `payload` (an interaction) carries an entitlement to `sku`
/// that is in force at `now`: not deleted, not consumed, started and not
/// ended. Discord sends the invoking user's (and, in a server, the
/// server's) entitlements with every interaction of a monetized app, so
/// this needs no request. The rule is the one of
/// [`EntitlementExt::is_active`](crate::monetization::EntitlementExt::is_active);
/// [`Ctx::entitlements`](crate::interaction::ctx::Ctx::entitlements) gives
/// the entitlements typed.
///
/// A missing or `null` `starts_at` / `ends_at` means no limit on that
/// side. A value that is not a valid timestamp makes the entitlement not
/// count: the gate fails closed rather than grant a SKU whose dates it
/// cannot read (as [`Ctx::entitlements`](crate::interaction::ctx::Ctx::entitlements)
/// skips such an entry).
pub fn has_entitlement(payload: &RawValue, sku: SkuId, now: Wall) -> bool {
    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Interaction Object" (`entitlements`), and developers/resources/
    // entitlement.mdx, "Entitlement Structure" (`sku_id`, `deleted`,
    // `consumed`, `starts_at`, `ends_at`).
    let Some(RawValue::Array(entitlements)) = payload.get("entitlements") else {
        return false;
    };
    let sku = sku.get().to_string();
    // `Err` for a value that is not a timestamp.
    let time = |field: Option<&RawValue>| match field {
        None | Some(RawValue::Null) => Ok(None),
        Some(RawValue::String(text)) => rda_model::timestamp::Timestamp::parse(text)
            .map(Some)
            .map_err(drop),
        Some(_) => Err(()),
    };
    entitlements.iter().any(|entitlement| {
        let flag = |name| matches!(entitlement.get(name), Some(RawValue::Bool(true)));
        let (Ok(starts_at), Ok(ends_at)) = (
            time(entitlement.get("starts_at")),
            time(entitlement.get("ends_at")),
        ) else {
            return false;
        };
        entitlement.get("sku_id").and_then(RawValue::as_str) == Some(sku.as_str())
            && crate::monetization::in_force(
                flag("deleted"),
                flag("consumed"),
                starts_at,
                ends_at,
                now,
            )
    })
}

#[cfg(test)]
mod tests {
    use rda_model::json::FromJson;

    use super::*;

    #[test]
    fn owners_only_with_a_condition_matches_the_plain_setter() {
        let required = RequiredPermissions::new;
        assert_eq!(required().owners_only_if(true), required().owners_only());
        assert_eq!(required().owners_only().owners_only_if(false), required());
    }

    fn command(json: &str) -> CommandData {
        let data = rda_model::interaction::InteractionData::parse(
            rda_model::interaction::InteractionType::ApplicationCommand,
            Some(data(json)),
        );
        data.as_command().unwrap().clone()
    }

    fn data(json: &str) -> RawValue {
        RawValue::from_json(&mut json.as_bytes().to_vec()).unwrap()
    }

    #[test]
    fn message_links_read_from_string_options() {
        use rda_model::utils::args::MessageLink;

        let used = command(
            r#"{"name": "quote", "options": [{"name": "link", "type": 3, "value":
            " https://ptb.discord.com/channels/81384788765712384/381880193700069377/806164913558781963 "},
            {"name": "bad", "type": 3, "value": "https://discord.com/channels/1/2/3"}]}"#,
        );
        let options = Options::from_data(Some(&used), None);
        let link = options.get::<MessageLink>("link").unwrap();
        assert_eq!(link.message_id().get(), 806_164_913_558_781_963);
        let error = options.get::<MessageLink>("bad").unwrap_err();
        assert!(error.is_user());
        assert!(
            error.to_string().contains("is not a message link"),
            "{error}"
        );
        assert_eq!(options.get::<Option<MessageLink>>("missing").unwrap(), None);
    }

    #[test]
    fn options_read_typed_values_and_unwrap_subcommands() {
        let plain = command(
            r#"{"name": "roll", "options": [{"name": "sides", "type": 4, "value": 20},
            {"name": "label", "type": 3, "value": "d20"}, {"name": "who", "type": 6, "value": "42"}]}"#,
        );
        let options = Options::from_data(Some(&plain), None);
        assert_eq!(options.get::<i64>("sides").unwrap(), 20);
        assert_eq!(options.get::<f64>("sides").unwrap(), 20.0);
        assert_eq!(options.get::<usize>("sides").unwrap(), 20);
        assert_eq!(options.get::<String>("label").unwrap(), "d20");
        assert_eq!(
            options.get::<UserId>("who").unwrap(),
            UserId::new(42).unwrap()
        );
        assert_eq!(options.get::<Option<bool>>("loud").unwrap(), None);
        let error = options.get::<bool>("sides").unwrap_err();
        assert!(!error.is_user());
        assert!(
            error
                .to_string()
                .contains("option `sides` is not true or false")
        );
        assert!(options.subcommand().is_empty());

        let nested = command(
            r#"{"name": "settings", "options": [{"name": "config", "type": 2, "options": [
            {"name": "set", "type": 1, "options": [{"name": "key", "type": 3, "value": "lang"}]}]}]}"#,
        );
        let options = Options::from_data(Some(&nested), None);
        assert_eq!(options.subcommand(), ["config", "set"]);
        assert_eq!(options.get::<String>("key").unwrap(), "lang");
    }

    #[test]
    fn resolved_options_report_user_errors_by_kind() {
        let payload = command(
            r#"{"name": "info", "options": [{"name": "who", "type": 6, "value": "42"}],
            "resolved": {"users": {"42": {"id": "42", "username": "ada", "discriminator": "0"}}}}"#,
        );
        let in_dm = Options::from_data(Some(&payload), None);
        let user: rda_model::user::User = in_dm.get("who").unwrap();
        assert_eq!(user.username.as_str(), "ada");
        let error = in_dm
            .get::<super::super::resolved::Member>("who")
            .unwrap_err();
        assert!(error.is_user());
        assert_eq!(error.to_string(), GUILD_ONLY);
        assert!(
            in_dm
                .get::<Option<super::super::resolved::Member>>("who")
                .unwrap()
                .is_none()
        );

        let in_guild = Options::from_data(Some(&payload), GuildId::new(5));
        let error = in_guild
            .get::<super::super::resolved::Member>("who")
            .unwrap_err();
        assert!(error.is_user());
        assert_eq!(error.to_string(), "`who` is not a member of this server.");
        assert!(in_guild.partial::<rda_model::user::User>("who").is_some());
    }

    #[test]
    fn option_definitions_follow_the_type() {
        let required = <i64 as SlashOption>::option("n", "A number");
        let optional = <Option<i64> as SlashOption>::option("n", "A number");
        assert_ne!(required, optional);
        let spec = CommandSpec::slash("x", "x").option(required);
        assert!(spec.normalized().to_json().contains(r#""required":true"#));

        // Discord's INTEGER range ends at 2^53 - 1, sent as an integer.
        let unsigned = CommandSpec::slash("x", "x").option(<u64 as SlashOption>::option("n", "n"));
        assert_eq!(unsigned.validate(), Ok(()));
        let json = unsigned.normalized().to_json();
        assert!(
            json.contains(r#""max_value":9007199254740991"#) && json.contains(r#""min_value":0"#),
            "{json}"
        );
        let size = CommandSpec::slash("x", "x").option(<usize as SlashOption>::option("n", "n"));
        assert_eq!(size.validate(), Ok(()));
        let json = size.normalized().to_json();
        assert!(json.contains(r#""min_value":0"#), "{json}");
    }

    #[test]
    fn entitlements_count_only_while_in_force() {
        let sku = SkuId::new(9).unwrap();
        let now = Wall::from_unix_millis(1_767_225_600_000); // 2026-01-01
        let with = |fields: &str| {
            data(&format!(
                r#"{{"entitlements":[{{"sku_id":"9","deleted":false{fields}}}]}}"#
            ))
        };
        assert!(has_entitlement(&with(""), sku, now));
        assert!(has_entitlement(
            &with(r#","ends_at":"2026-06-01T00:00:00+00:00""#),
            sku,
            now
        ));
        assert!(!has_entitlement(
            &with(r#","ends_at":"2025-12-31T00:00:00+00:00""#),
            sku,
            now
        ));
        assert!(!has_entitlement(
            &with(r#","starts_at":"2026-02-01T00:00:00+00:00""#),
            sku,
            now
        ));
        assert!(!has_entitlement(&with(r#","consumed":true"#), sku, now));
        assert!(!has_entitlement(
            &data(r#"{"entitlements":[{"sku_id":"9","deleted":true}]}"#),
            sku,
            now
        ));
        assert!(!has_entitlement(
            &data(r#"{"entitlements":[{"sku_id":"8"}]}"#),
            sku,
            now
        ));
        assert!(!has_entitlement(&data("{}"), sku, now));
    }

    #[test]
    fn an_entitlement_with_unreadable_dates_does_not_count() {
        let sku = SkuId::new(9).unwrap();
        let now = Wall::from_unix_millis(1_767_225_600_000); // 2026-01-01
        let with = |fields: &str| {
            data(&format!(
                r#"{{"entitlements":[{{"sku_id":"9","deleted":false{fields}}}]}}"#
            ))
        };
        assert!(has_entitlement(
            &with(r#","starts_at":null,"ends_at":null"#),
            sku,
            now
        ));
        assert!(!has_entitlement(
            &with(r#","ends_at":"yesterday""#),
            sku,
            now
        ));
        assert!(!has_entitlement(&with(r#","starts_at":"soon""#), sku, now));
        assert!(!has_entitlement(&with(r#","ends_at":17"#), sku, now));
    }
}
