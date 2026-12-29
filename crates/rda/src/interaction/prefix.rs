//! Prefix commands: commands invoked by a message such as `!roll 20`.
//!
//! A `#[command]` with the `prefix` key is a *hybrid* command: the same
//! handler serves the slash command and invocations from messages. Its
//! parameters are read from the message text with
//! [`FromArg`](rda_model::utils::args::FromArg) (see
//! [`rda_model::utils::args`] for the quoting rules), and its [`Ctx`]
//! reports [`Origin::Message`](super::ctx::Origin::Message):
//!
//! ```no_run
//! use rda::prelude::*;
//!
//! /// Rolls a die
//! #[command(prefix, aliases = ["r"])]
//! async fn roll(ctx: Ctx, sides: Option<i64>) -> Result {
//!     let sides = sides.unwrap_or(6);
//!     ctx.reply(format!("You rolled a {}.", sides / 2)).await?;
//!     Ok(())
//! }
//!
//! # async fn run(token: rda::model::secret::Token) -> Result {
//! Client::builder(token)
//!     .commands(roll)
//!     .prefix(PrefixConfig::new().prefix("!"))
//!     .intents(Intents::GUILDS | Intents::MESSAGE_CONTENT)
//!     .run()
//!     .await
//! # }
//! ```
//!
//! `/roll 20`, `!roll 20`, `!r 20` and `@Bot roll 20` all run the handler.
//!
//! # The Message Content intent
//!
//! Without the privileged `MESSAGE_CONTENT` intent Discord sends messages
//! with empty text, except in DMs with the bot and in messages that
//! mention it. So without the intent only DMs and a mention of the bot
//! (unless [`PrefixConfig::without_mention`] turns it off) work as triggers;
//! the client warns at start-up when prefixes are set but the intent is not.
//! Once a bot can reach 10,000 users the intent needs Discord's approval, renewed
//! every year; slash commands need nothing and are the recommended way for
//! new bots.
//!
//! # Differences from slash commands
//!
//! - Answers are channel messages: see [`Ctx::reply`],
//!   [`Ctx::defer`] and [`PrefixConfig::ephemeral`].
//! - A modal or an Activity must answer an interaction, so opening one
//!   from the invocation fails with
//!   [`ErrorKind::NeedsInteraction`](crate::error::ErrorKind::NeedsInteraction).
//!   Components on the bot's answers work as for slash commands: a click
//!   is an interaction, so Views, persistent Views, waits for a
//!   component, `Ctx::paginate` and `Ctx::confirm` (feature `gateway`) answer it (and a
//!   click may open a modal). "Only the invoker" means the message's
//!   author.
//! - Permissions come from the cache, since a message carries none: see
//!   [`RequiredPermissions`](super::command::RequiredPermissions).
//! - A server's command permission overwrites (Server Settings >
//!   Integrations), which Discord applies to slash commands only, refuse
//!   a prefix use when any of them denies it; allow overwrites grant
//!   nothing. See [`PrefixConfig::without_command_permissions`].
//! - Middleware and error handlers apply as for slash uses: the global
//!   ones, the plugin's (its per-guild switch included) and the
//!   command's own. Error handlers see the use through
//!   [`ErrorCtx::message`](super::router::ErrorCtx::message).
//! - A prefix command runs like an event handler: in its channel's turn,
//!   with the time limit of event handlers (60 s by default, see
//!   `ClientBuilder::event_handler_timeout`).
//!   While it waits for a click, a form or an event, the limit stands
//!   still and the channel's next messages are handled. Spawn longer work.
//! - Messages from bots (the bot itself included), webhooks and system
//!   messages never invoke a command, except from the bots and webhooks
//!   listed in [`PrefixConfig::allow_bots`].
//!
//! # Groups
//!
//! `#[group(prefix, subcommands(..))]` makes a group that messages invoke
//! as `!config set lang de`: the word after the group's name picks the
//! subcommand (by name or alias), and the rest is its options. Every
//! listed subcommand needs `prefix` (or `prefix_only`) itself; nested
//! groups work the same way. A missing or unknown subcommand is answered
//! with the subcommands to choose from. The group's checks, permissions,
//! middleware and error handler apply to its subcommands as for slash
//! uses.

mod attachment;
#[cfg(feature = "cache")]
mod channel;
pub(crate) mod choices;
#[cfg(feature = "cache")]
mod message;
#[cfg(feature = "cache")]
pub(crate) use message::read_message;
// Without the gateway no message reaches the dispatcher; its routes are
// still built so commands register the same way in every build.
#[cfg_attr(not(feature = "gateway"), allow(dead_code, unused_imports))]
mod dispatch;
mod text;

pub use text::{CodeBlock, KeyValueArgs};
mod usage;
pub use self::usage::{PrefixArg, PrefixArgKind};
#[cfg_attr(not(feature = "gateway"), allow(dead_code))]
pub(crate) mod edits;
#[cfg(feature = "cache")]
mod object;
#[cfg_attr(not(feature = "gateway"), allow(dead_code))]
mod overwrites;
pub(crate) mod param;

use std::fmt;
use std::sync::Arc;

use rda_base::rt::{MaybeSend, MaybeSync};
use rda_http::builders::Reply;
use rda_http::client::Http;
use rda_model::gateway::MessageCreate;
use rda_model::id::UserId;
use rda_model::message::Message;
use rda_model::permissions::Permissions;

#[cfg(feature = "gateway")]
pub(crate) use self::dispatch::PrefixDispatch;
pub(crate) use self::dispatch::{PrefixRoute, present};
pub use self::edits::EditTracking;

use super::ctx::{Ctx, States};
use crate::error::{Error, Result};
use crate::ext::UserIdExt as _;
use crate::middleware::{Chain, OutgoingKind, point};
use crate::sync::SharedFn;

/// The prefixes a message may start with, from
/// [`PrefixConfig::prefix`], [`PrefixConfig::prefixes`] or a
/// [dynamic prefix](PrefixConfig::dynamic) function.
///
/// Matching is exact and case-sensitive; when several prefixes match, the
/// longest wins. Empty prefixes are ignored, since they would make every
/// message a command.
///
/// # Examples
///
/// ```
/// use rda::interaction::prefix::Prefixes;
///
/// let prefixes = Prefixes::from(["!", "?"]);
/// assert_eq!(prefixes.as_slice(), ["!", "?"]);
/// assert!(Prefixes::none().as_slice().is_empty());
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Prefixes(Vec<String>);

impl Prefixes {
    /// No prefixes: only the bot mention (if on) triggers commands.
    pub fn none() -> Self {
        Self(Vec::new())
    }

    /// Adds `prefix`.
    #[must_use]
    pub fn with(mut self, prefix: impl Into<String>) -> Self {
        self.0.push(prefix.into());
        self
    }

    /// The prefixes, in the order they were added.
    pub fn as_slice(&self) -> &[String] {
        &self.0
    }
}

impl<S: Into<String>> FromIterator<S> for Prefixes {
    fn from_iter<I: IntoIterator<Item = S>>(prefixes: I) -> Self {
        Self(prefixes.into_iter().map(Into::into).collect())
    }
}

impl<S: Into<String>, const N: usize> From<[S; N]> for Prefixes {
    fn from(prefixes: [S; N]) -> Self {
        prefixes.into_iter().collect()
    }
}

impl From<Vec<String>> for Prefixes {
    fn from(prefixes: Vec<String>) -> Self {
        Self(prefixes)
    }
}

impl From<&str> for Prefixes {
    fn from(prefix: &str) -> Self {
        Self(vec![prefix.to_owned()])
    }
}

impl From<String> for Prefixes {
    fn from(prefix: String) -> Self {
        Self(vec![prefix])
    }
}

/// How a command is invoked from messages: its name, its aliases and the
/// rules the framework enforces itself, since Discord only enforces them
/// for slash commands. Returned by
/// [`Command::prefix`](super::command::Command::prefix); `#[command(prefix)]`
/// fills it from the command's keys.
///
/// # Examples
///
/// ```
/// use rda::interaction::prefix::PrefixSpec;
///
/// let spec = PrefixSpec::new("roll").alias("r").alias("dice").guild_only();
/// assert_eq!(spec.name, "roll");
/// assert_eq!(spec.aliases, ["r", "dice"]);
/// assert!(spec.guild_only);
/// assert!(!spec.dm_only);
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PrefixSpec {
    /// The name typed after the prefix, normally the slash command's name.
    pub name: String,
    /// Other names that invoke the command.
    pub aliases: Vec<String>,
    /// Whether DMs are refused with "This only works in a server."
    /// (`guild_only`, or `contexts` without `BotDm`: a DM with the bot is
    /// the `BotDm` context, not `PrivateChannel`).
    pub guild_only: bool,
    /// Whether server channels are refused with "This only works in DMs."
    /// (`contexts` without `Guild`). With [`guild_only`](Self#structfield.guild_only)
    /// as well, no message can invoke the command and every use is
    /// refused with
    /// [`ErrorKind::NeedsInteraction`](crate::error::ErrorKind::NeedsInteraction).
    pub dm_only: bool,
    /// Whether the command is age-restricted (`nsfw`). Such a command is
    /// refused from messages with
    /// [`ErrorKind::NeedsInteraction`](crate::error::ErrorKind::NeedsInteraction):
    /// only Discord knows reliably whether a channel is age-restricted for
    /// the user.
    pub nsfw: bool,
    /// The command's `default_permissions`. Discord hides a slash command
    /// from members without them; from messages the framework requires
    /// them like `user_permissions` (an empty set, `admins_only`, requires
    /// Administrator).
    pub default_permissions: Option<Permissions>,
    /// The parameters as a user types them, in order, for the usage line
    /// of the built-in help; `#[command(prefix)]` fills them in. `None`
    /// when unknown: the help then shows the slash command's options,
    /// which cannot tell a flag, a `rest` or a `greedy` parameter apart.
    pub args: Option<Vec<PrefixArg>>,
    /// Whether [edit tracking](PrefixConfig::edit_tracking) runs the
    /// command again when the user edits the message after the command
    /// ran. `None` (the default) takes the setting of its group, and is off
    /// without one. See [`rerun_on_edit`](Self::rerun_on_edit).
    pub rerun_on_edit: Option<bool>,
    /// For a group, the name of the subcommand that runs when the message
    /// names none. `None` (the default) answers with the list of
    /// subcommands. See [`default_subcommand`](Self::default_subcommand).
    pub default_subcommand: Option<String>,
}

impl PrefixSpec {
    /// A command invoked as `name`, with no aliases and no restrictions.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            aliases: Vec::new(),
            guild_only: false,
            dm_only: false,
            nsfw: false,
            default_permissions: None,
            args: None,
            rerun_on_edit: None,
            default_subcommand: None,
        }
    }

    /// Sets the [`args`](Self#structfield.args): the parameters in the
    /// order they are typed (none for a command without parameters).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::interaction::prefix::{PrefixArg, PrefixArgKind, PrefixSpec};
    ///
    /// let spec = PrefixSpec::new("ban").args([
    ///     PrefixArg::new("user", PrefixArgKind::One),
    ///     PrefixArg::new("reason", PrefixArgKind::Rest).optional(),
    /// ]);
    /// assert_eq!(spec.usage(), Some("ban <user> [reason...]".to_owned()));
    /// ```
    #[must_use]
    pub fn args(mut self, args: impl IntoIterator<Item = PrefixArg>) -> Self {
        self.args = Some(args.into_iter().collect());
        self
    }

    /// The usage line without the prefix: the name and each of the
    /// [`args`](Self#structfield.args) (`ban <user> [reason...]`); `None`
    /// when the args are unknown.
    pub fn usage(&self) -> Option<String> {
        let args = self.args.as_ref()?;
        Some(
            std::iter::once(self.name.clone())
                .chain(args.iter().map(ToString::to_string))
                .collect::<Vec<_>>()
                .join(" "),
        )
    }

    /// Adds the alias `alias`.
    #[must_use]
    pub fn alias(mut self, alias: impl Into<String>) -> Self {
        self.aliases.push(alias.into());
        self
    }

    /// Adds every alias in `aliases`.
    #[must_use]
    pub fn aliases<S: Into<String>>(mut self, aliases: impl IntoIterator<Item = S>) -> Self {
        self.aliases.extend(aliases.into_iter().map(Into::into));
        self
    }

    /// Refuses uses in DMs.
    #[must_use]
    pub fn guild_only(self) -> Self {
        self.guild_only_if(true)
    }

    /// Refuses uses in DMs if `condition` is true and allows them if it is
    /// false, undoing an earlier [`guild_only`](Self::guild_only).
    #[must_use]
    pub fn guild_only_if(mut self, condition: bool) -> Self {
        self.guild_only = condition;
        self
    }

    /// Refuses uses in servers: only DMs with the bot may invoke the
    /// command.
    #[must_use]
    pub fn dm_only(self) -> Self {
        self.dm_only_if(true)
    }

    /// Refuses uses in servers if `condition` is true and allows them if it
    /// is false, undoing an earlier [`dm_only`](Self::dm_only).
    #[must_use]
    pub fn dm_only_if(mut self, condition: bool) -> Self {
        self.dm_only = condition;
        self
    }

    /// Marks the command as age-restricted; see [`nsfw`](Self#structfield.nsfw).
    #[must_use]
    pub fn nsfw(self) -> Self {
        self.nsfw_if(true)
    }

    /// Marks the command as age-restricted if `condition` is true and
    /// leaves it unrestricted if it is false, undoing an earlier
    /// [`nsfw`](Self::nsfw). Use it when commands are built from data.
    #[must_use]
    pub fn nsfw_if(mut self, condition: bool) -> Self {
        self.nsfw = condition;
        self
    }

    /// Sets the command's default permissions; see
    /// [`default_permissions`](Self#structfield.default_permissions).
    #[must_use]
    pub fn default_permissions(mut self, permissions: Permissions) -> Self {
        self.default_permissions = Some(permissions);
        self
    }

    /// Sets whether an edit of the message runs the command again after it
    /// ran, for a bot with [edit tracking](PrefixConfig::edit_tracking).
    ///
    /// Without this it does not. Turn it on for a command that only shows
    /// something, such as a search or a calculation; the edit then changes
    /// the answer. Leave it off where the effect must not happen twice: `!pay
    /// @Sam 50` corrected to `!pay @Sam 60` would pay both amounts. The
    /// `#[command]` key is `rerun_on_edit`; on a group it covers every
    /// subcommand that does not say `rerun_on_edit = false`.
    ///
    /// Whatever is set, an edit runs a command that did not run before: the
    /// name had a typo, a parameter could not be read, or a check refused the
    /// use. A command can tell the runs apart with [`Ctx::is_rerun`].
    #[must_use]
    pub fn rerun_on_edit(mut self, on: bool) -> Self {
        self.rerun_on_edit = Some(on);
        self
    }

    /// Sets the subcommand of a group that runs when the message names
    /// none of the group's subcommands: with `show` as the default, `!tag`
    /// and `!tag rules` run `!tag show` and `!tag show rules`. The
    /// `#[group]` key is `default = show`.
    ///
    /// The name is the subcommand's registered name. Names win over
    /// parameters: with a subcommand `add`, `!tag add` never shows the tag
    /// called "add". A slash command always names its subcommand, so this
    /// is for messages only. Building the client fails when the group has
    /// no such subcommand.
    #[must_use]
    pub fn default_subcommand(mut self, name: impl Into<String>) -> Self {
        self.default_subcommand = Some(name.into());
        self
    }
}

/// What an ephemeral answer of a prefix command does; see
/// [`PrefixConfig::ephemeral`]. A message cannot be visible to one user
/// only, so the bot has to choose.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum EphemeralFallback {
    /// The answer is not sent; it fails with the user error
    /// [`ErrorKind::NeedsInteraction`](crate::error::ErrorKind::NeedsInteraction)
    /// ("This only works with the slash command."). The default: what is
    /// meant to be private is never posted.
    #[default]
    Error,
    /// The answer is sent to the user in a DM. It fails when the user does
    /// not accept DMs from the bot.
    Dm,
    /// The answer is posted in the channel like any other.
    Public,
}

/// The dynamic prefix function of [`PrefixConfig::dynamic`].
type DynamicPrefixes = Arc<dyn for<'a> SharedFn<&'a MessageCreate, Prefixes>>;

/// The asynchronous prefix lookup of [`PrefixConfig::dynamic_async`] and
/// [`PrefixConfig::guild_config`].
#[cfg(feature = "gateway")]
pub(crate) type AsyncPrefixes = Arc<
    dyn crate::sync::SharedFn2<
            Arc<MessageCreate>,
            crate::event::EventCtx,
            rda_base::rt::BoxFuture<'static, Result<Prefixes>>,
        >,
>;

/// The handler of [`PrefixConfig::on_unknown`].
#[cfg(feature = "gateway")]
pub(crate) type OnUnknown = Arc<
    dyn crate::sync::SharedFn2<
            UnknownCommand,
            crate::event::EventCtx,
            rda_base::rt::BoxFuture<'static, Result>,
        >,
>;

/// A message that starts with a prefix but names no command; see
/// [`PrefixConfig::on_unknown`].
#[cfg(feature = "gateway")]
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct UnknownCommand {
    /// The message.
    pub message: Arc<MessageCreate>,
    /// The prefix as typed (`!`), with a space after a mention.
    pub prefix: String,
    /// The word after the prefix, as typed. Users can write anything here,
    /// a mention too; RDA's answers ping nobody unless you allow it.
    pub name: String,
    /// The text after the name.
    pub arguments: String,
}

/// How long `PrefixConfig::dynamic_async` and
/// `PrefixConfig::guild_config` (feature `gateway`) may take per message unless set with
/// [`PrefixConfig::lookup_timeout`]: two seconds. A lookup that takes
/// longer is given up, and the message is matched against the static
/// prefixes and the mention only.
pub const DEFAULT_PREFIX_LOOKUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// How messages invoke prefix commands: the prefixes, the bot mention and
/// what ephemeral answers do. Set it with
/// [`ClientBuilder::prefix`].
///
/// Without it, a client with prefix commands uses the default: no
/// prefixes, the bot mention as the trigger (`@Bot roll 20`), command names
/// matched case-insensitively and [`EphemeralFallback::Error`].
///
/// # Examples
///
/// ```
/// use rda::interaction::prefix::{EphemeralFallback, PrefixConfig, Prefixes};
///
/// // `!` everywhere, and `?` in one server, besides the mention.
/// let config = PrefixConfig::new()
///     .prefix("!")
///     .dynamic(|message| match message.guild_id.map(|guild| guild.get()) {
///         Some(80351110224678912) => Prefixes::from("?"),
///         _ => Prefixes::none(),
///     })
///     .ephemeral(EphemeralFallback::Dm);
/// # let _ = config;
/// ```
///
#[cfg_attr(
    feature = "gateway",
    doc = "[`ClientBuilder::prefix`]: crate::client::ClientBuilder::prefix"
)]
#[cfg_attr(
    not(feature = "gateway"),
    doc = "[`ClientBuilder::prefix`]: crate#feature-flags"
)]
#[derive(Clone)]
pub struct PrefixConfig {
    pub(crate) prefixes: Prefixes,
    pub(crate) dynamic: Option<DynamicPrefixes>,
    #[cfg(feature = "gateway")]
    pub(crate) lookup: Option<AsyncPrefixes>,
    #[cfg(feature = "gateway")]
    pub(crate) on_unknown: Option<OnUnknown>,
    pub(crate) lookup_timeout: std::time::Duration,
    pub(crate) mention: bool,
    pub(crate) case_insensitive: bool,
    pub(crate) command_permissions: bool,
    pub(crate) ephemeral: EphemeralFallback,
    pub(crate) edit_tracking: Option<EditTracking>,
    pub(crate) allowed_bots: Vec<UserId>,
}

impl Default for PrefixConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for PrefixConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PrefixConfig")
            .field("prefixes", &self.prefixes)
            .field("dynamic", &self.dynamic.is_some())
            .field("lookup", &self.has_lookup())
            .field("lookup_timeout", &self.lookup_timeout)
            .field("mention", &self.mention)
            .field("case_insensitive", &self.case_insensitive)
            .field("command_permissions", &self.command_permissions)
            .field("ephemeral", &self.ephemeral)
            .field("edit_tracking", &self.edit_tracking)
            .field("allowed_bots", &self.allowed_bots)
            .finish()
    }
}

impl PrefixConfig {
    /// The default: no prefixes, the bot mention as the trigger, names
    /// matched case-insensitively, ephemeral answers refused.
    #[must_use]
    pub fn new() -> Self {
        Self {
            prefixes: Prefixes::none(),
            dynamic: None,
            #[cfg(feature = "gateway")]
            lookup: None,
            #[cfg(feature = "gateway")]
            on_unknown: None,
            lookup_timeout: DEFAULT_PREFIX_LOOKUP_TIMEOUT,
            mention: true,
            case_insensitive: true,
            command_permissions: true,
            ephemeral: EphemeralFallback::Error,
            edit_tracking: None,
            allowed_bots: Vec::new(),
        }
    }

    /// Adds a static prefix such as `"!"`. Prefixes may be longer than one
    /// character (`"bot "`); matching is case-sensitive.
    #[must_use]
    pub fn prefix(mut self, prefix: impl Into<String>) -> Self {
        self.prefixes = self.prefixes.with(prefix);
        self
    }

    /// Adds several static prefixes.
    #[must_use]
    pub fn prefixes(mut self, prefixes: impl Into<Prefixes>) -> Self {
        self.prefixes.0.extend(prefixes.into().0);
        self
    }

    /// Sets a function that picks more prefixes for each message, such as
    /// a prefix per server from your own settings. It runs for every
    /// message the bot receives (not from bots), so keep it fast: read
    /// from memory, never from the network. Its prefixes are tried
    /// together with the static ones.
    #[must_use]
    pub fn dynamic(
        mut self,
        prefixes: impl Fn(&MessageCreate) -> Prefixes + MaybeSend + MaybeSync + 'static,
    ) -> Self {
        self.dynamic = Some(Arc::new(prefixes));
        self
    }

    /// Sets an asynchronous function that picks more prefixes for each
    /// message, for prefixes kept where reading takes a request, such as
    /// a database. It gets the message and an [`EventCtx`] (for shared
    /// state) and runs for every message from a user, before the message
    /// is matched; its prefixes are tried together with the static and
    /// [dynamic](Self::dynamic) ones. A later call, or
    /// [`guild_config`](Self::guild_config), replaces it.
    ///
    /// It runs for every message, so keep it cheap: cache what you read
    /// and drop the cached value when the setting changes. Prefixes kept
    /// in the bot's per-server settings need no code of their own; use
    /// [`guild_config`](Self::guild_config).
    ///
    /// A lookup that fails, or takes longer than
    /// [`lookup_timeout`](Self::lookup_timeout) (two seconds by default),
    /// is logged and the message is matched without its prefixes, so a
    /// slow source delays a message by at most that long and the mention
    /// keeps working.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::sync::Arc;
    ///
    /// use rda::interaction::prefix::{PrefixConfig, Prefixes};
    /// use rda::model::gateway::MessageCreate;
    /// use rda::prelude::{EventCtx, GuildId, Result};
    ///
    /// # async fn prefix_of(_db: &Db, _guild: GuildId) -> Result<String> { Ok("?".into()) }
    /// # struct Db;
    /// let config = PrefixConfig::new().prefix("!").dynamic_async(
    ///     |message: Arc<MessageCreate>, ctx: EventCtx| async move {
    ///         let Some(guild) = message.guild_id else {
    ///             return Ok(Prefixes::none());
    ///         };
    ///         let db = ctx.state::<Db>()?;
    ///         Ok(Prefixes::from(prefix_of(&db, guild).await?))
    ///     },
    /// );
    /// # let _ = config;
    /// ```
    ///
    /// [`EventCtx`]: crate::event::EventCtx
    #[cfg(feature = "gateway")]
    #[must_use]
    pub fn dynamic_async<F, Fut>(mut self, prefixes: F) -> Self
    where
        F: Fn(Arc<rda_model::gateway::MessageCreate>, crate::event::EventCtx) -> Fut
            + MaybeSend
            + MaybeSync
            + 'static,
        Fut: std::future::Future<Output = Result<Prefixes>> + MaybeSend + 'static,
    {
        self.lookup = Some(Arc::new(
            move |message: Arc<MessageCreate>, ctx: crate::event::EventCtx| {
                Box::pin(prefixes(message, ctx)) as rda_base::rt::BoxFuture<'static, _>
            },
        ));
        self
    }

    /// Calls `handler` for a message that starts with a prefix but names no
    /// command, to answer "There is no such command." or to run commands
    /// your users define themselves (custom tags). Without it such messages
    /// are ignored. A later call replaces the handler.
    ///
    /// Short prefixes also start ordinary text (`!!!`, `?`), so answer only
    /// names you know something about, or in places meant for commands. A
    /// group with an unknown subcommand is not an unknown command: it lists
    /// its subcommands. An error of the handler is logged.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::interaction::prefix::{PrefixConfig, UnknownCommand};
    /// use rda::prelude::*;
    ///
    /// let config = PrefixConfig::new().prefix("!").on_unknown(
    ///     |unknown: UnknownCommand, ctx: EventCtx| async move {
    ///         if unknown.name == "rules" {
    ///             unknown.message.channel_id.send(&ctx, "Be kind.").await?;
    ///         }
    ///         Ok(())
    ///     },
    /// );
    /// # let _ = config;
    /// ```
    #[cfg(feature = "gateway")]
    #[must_use]
    pub fn on_unknown<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(UnknownCommand, crate::event::EventCtx) -> Fut + MaybeSend + MaybeSync + 'static,
        Fut: std::future::Future<Output = Result> + MaybeSend + 'static,
    {
        self.on_unknown = Some(Arc::new(
            move |unknown: UnknownCommand, ctx: crate::event::EventCtx| {
                Box::pin(handler(unknown, ctx)) as rda_base::rt::BoxFuture<'static, _>
            },
        ));
        self
    }

    /// Reads more prefixes from each server's settings: the
    /// [`GuildConfig<T>`](crate::config::GuildConfig) of the server a
    /// message was sent in, turned into prefixes by `prefixes`. DMs use the
    /// other prefixes only. Replaces a [`dynamic_async`](Self::dynamic_async)
    /// lookup.
    ///
    /// Reads come from the store's cache (see
    /// [`Store::cache_for`](crate::store::Store::cache_for)), so most
    /// messages cost no request; a server whose settings change through
    /// [`GuildConfig::update`](crate::config::GuildConfig::update) in this
    /// process uses its new prefix with the next message, one changed by
    /// another process within the cache time. Like
    /// [`dynamic_async`](Self::dynamic_async), a read that fails or takes
    /// longer than [`lookup_timeout`](Self::lookup_timeout) leaves the
    /// message to the other prefixes. The client needs a store
    /// ([`ClientBuilder::store`](crate::client::ClientBuilder::store)).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::config::{ConfigSection, GuildConfig};
    /// use rda::interaction::prefix::{PrefixConfig, Prefixes};
    /// use rda::prelude::*;
    ///
    /// #[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
    /// struct PrefixSettings {
    ///     prefix: Option<String>,
    /// }
    ///
    /// impl ConfigSection for PrefixSettings {
    ///     const NAME: &'static str = "prefix";
    /// }
    ///
    /// /// Sets this server's prefix
    /// #[command(prefix, guild_only, default_permissions = MANAGE_GUILD)]
    /// async fn setprefix(ctx: Ctx, mut settings: GuildConfig<PrefixSettings>, prefix: String) -> Result {
    ///     settings.update(|settings| settings.prefix = Some(prefix.clone())).await?;
    ///     ctx.reply(format!("The prefix is now `{prefix}`.")).await?;
    ///     Ok(())
    /// }
    ///
    /// // `!` everywhere, or the server's own prefix instead where it set one.
    /// let config = PrefixConfig::new().guild_config(|settings: &PrefixSettings| {
    ///     Prefixes::from(settings.prefix.as_deref().unwrap_or("!"))
    /// });
    /// # let _ = config;
    /// ```
    #[cfg(feature = "gateway")]
    #[must_use]
    pub fn guild_config<T: crate::config::ConfigSection>(
        self,
        prefixes: impl Fn(&T) -> Prefixes + MaybeSend + MaybeSync + 'static,
    ) -> Self {
        let prefixes = Arc::new(prefixes);
        self.dynamic_async(
            move |message: Arc<MessageCreate>, ctx: crate::event::EventCtx| {
                let prefixes = Arc::clone(&prefixes);
                async move {
                    let Some(guild) = message.guild_id else {
                        return Ok(Prefixes::none());
                    };
                    let settings = ctx.guild_config::<T>(guild).await?;
                    Ok(prefixes(&settings))
                }
            },
        )
    }

    /// How long a `dynamic_async` or `guild_config` lookup (feature
    /// `gateway`) may take per message before the message is matched
    /// without its prefixes; default
    /// [`DEFAULT_PREFIX_LOOKUP_TIMEOUT`] (two seconds).
    #[must_use]
    pub fn lookup_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.lookup_timeout = timeout;
        self
    }

    /// Whether an asynchronous prefix lookup is set.
    pub(crate) fn has_lookup(&self) -> bool {
        #[cfg(feature = "gateway")]
        return self.lookup.is_some();
        #[cfg(not(feature = "gateway"))]
        false
    }

    /// Does not take a mention of the bot at the start of a message
    /// (`@Bot roll 20`) as a prefix.
    ///
    /// By default it is one. Discord sends the text of messages that mention the
    /// bot even without the Message Content intent, so this trigger works in
    /// every bot; without it, a bot that lacks the intent sees no prefix command
    /// in servers.
    #[must_use]
    pub fn without_mention(self) -> Self {
        self.without_mention_if(true)
    }

    /// Turns the mention as a prefix off like
    /// [`without_mention`](Self::without_mention) if `condition` is true and
    /// leaves it on (the default) if it is false.
    #[must_use]
    pub fn without_mention_if(mut self, condition: bool) -> Self {
        self.mention = !condition;
        self
    }

    /// Makes command names and aliases match only as they are written: `!Roll`
    /// no longer runs `roll`. By default case does not matter for them; a
    /// prefix is always matched exactly.
    #[must_use]
    pub fn case_sensitive(self) -> Self {
        self.case_sensitive_if(true)
    }

    /// Matches names exactly like [`case_sensitive`](Self::case_sensitive) if
    /// `condition` is true and regardless of case (the default) if it is false.
    #[must_use]
    pub fn case_sensitive_if(mut self, condition: bool) -> Self {
        self.case_insensitive = !condition;
        self
    }

    /// Lets prefix uses pass a server's command permission overwrites (Server
    /// Settings > Integrations).
    ///
    /// Do it only for a bot whose servers do not restrict commands there, or
    /// that restricts its prefix commands by other means (`user_permissions`,
    /// checks): a member a server admin barred from a command can then still run
    /// it as a prefix command.
    ///
    /// Discord applies those overwrites to the slash form only. By default the
    /// framework reads a server's overwrites (one request per server and minute,
    /// fewer when Discord reports changes) and refuses a prefix use, pointing to
    /// the slash command, when any overwrite of the command or of the whole
    /// application denies the user, one of their roles, `@everyone`, the
    /// channel, a thread's parent channel or all channels. Administrators pass.
    /// Allow overwrites grant nothing from messages, so a setup such as
    /// "`@everyone` denied, the moderators allowed" leaves even moderators to
    /// the slash command. When the overwrites cannot be read, uses in that
    /// server are refused as temporarily unavailable. For a command without a
    /// slash form (`prefix_only`) only the overwrites of the whole application
    /// count.
    #[must_use]
    pub fn without_command_permissions(self) -> Self {
        self.without_command_permissions_if(true)
    }

    /// Ignores the overwrites like
    /// [`without_command_permissions`](Self::without_command_permissions) if
    /// `condition` is true and respects them (the default) if it is false.
    #[must_use]
    pub fn without_command_permissions_if(mut self, condition: bool) -> Self {
        self.command_permissions = !condition;
        self
    }

    /// What an ephemeral answer of a prefix command does: `.ephemeral()`
    /// replies and the replies of commands with the `ephemeral` key.
    /// Default [`EphemeralFallback::Error`]. Error messages of the
    /// framework are always posted as a reply to the invocation.
    #[must_use]
    pub fn ephemeral(mut self, fallback: EphemeralFallback) -> Self {
        self.ephemeral = fallback;
        self
    }

    /// Runs a command again when the user edits the message that invoked
    /// it, within [`EditTracking::window`] of sending it, and edits the
    /// bot's first answer to that message instead of posting a new one.
    /// Off by default.
    ///
    /// - Only a change of the text re-runs the command: Discord also
    ///   sends an update when it adds a link preview or the message is
    ///   pinned. The re-run goes through the same checks, cooldowns and
    ///   middleware as the first run.
    /// - Every message that starts with a trigger is remembered, even
    ///   one naming no command, so fixing a typo (`!rol` to `!roll`)
    ///   runs the command. A message edited to start with a trigger
    ///   later was never remembered and runs nothing.
    /// - The re-run's first message replaces the earlier answer (its
    ///   text, embeds, components and files); one with a poll, which
    ///   cannot be added by an edit, is posted as a new message. When
    ///   the earlier answer was deleted meanwhile, a new one is posted.
    ///   Its further messages are posted as usual.
    /// - With [`EditTracking::track_deletion`], deleting the invocation
    ///   within the window deletes the bot's answer too.
    /// - Memory stays bounded: invocations older than the window, and the
    ///   oldest beyond [`EditTracking::capacity`], are forgotten.
    ///
    /// Message edits arrive with the `GUILD_MESSAGES` and
    /// `DIRECT_MESSAGES` intents, as new messages do.
    ///
    /// A command that already ran runs again only with the key
    /// `rerun_on_edit` ([`PrefixSpec::rerun_on_edit`]), and then in full: one
    /// that pays, bans or adds something would do it a second time.
    /// [`Ctx::is_rerun`] tells it.
    #[must_use]
    pub fn edit_tracking(mut self, tracking: EditTracking) -> Self {
        self.edit_tracking = Some(tracking);
        self
    }

    /// Lets messages of the bots and webhooks `ids` invoke commands, for
    /// example a deploy script that posts `!announce` through a webhook, or
    /// a second bot of yours. Add a webhook by its ID:
    /// `webhook_id.cast()`. A later call adds more.
    ///
    /// By default no bot can invoke a command, which keeps two bots from
    /// answering each other for ever. Allow only bots you run, and see to
    /// it that no answer of one is a command of the other. The bot never
    /// reads its own messages as commands, listed or not.
    ///
    /// Checks and permissions apply as for members. A webhook is no member:
    /// it has no permissions, so commands with `user_permissions` or
    /// `default_permissions` refuse it, and nobody reads a DM to it
    /// ([`EphemeralFallback::Dm`]).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::interaction::prefix::PrefixConfig;
    /// use rda::model::id::{UserId, WebhookId};
    ///
    /// let status_bot = UserId::new(80351110224678912).unwrap();
    /// let deploys = WebhookId::new(223704706495545344).unwrap();
    /// let config = PrefixConfig::new()
    ///     .prefix("!")
    ///     .allow_bots([status_bot, deploys.cast()]);
    /// # let _ = config;
    /// ```
    // discord: developers/resources/message.mdx, "Message Object": the
    // author of a webhook's message has the webhook's ID.
    #[must_use]
    pub fn allow_bots(mut self, ids: impl IntoIterator<Item = UserId>) -> Self {
        self.allowed_bots.extend(ids);
        self
    }
}

/// The text after the command name of a prefix command, as typed (`20`
/// for `!roll 20`); `None` when `ctx` answers an interaction. For hand-
/// written [`Command::call_prefix`](super::command::Command::call_prefix)
/// implementations: read it with [`Args`](rda_model::utils::args::Args).
pub fn prefix_arguments(ctx: &Ctx) -> Option<&str> {
    ctx.message_source().map(|source| source.arguments.as_str())
}

/// Records that the command's work starts now: its text was read and its
/// checks passed. Called by `#[command(prefix)]`, for
/// [`PrefixSpec::rerun_on_edit`].
#[doc(hidden)]
pub fn prefix_started(ctx: &Ctx) {
    if let Some(source) = ctx.message_source() {
        source.started();
    }
}

/// The name of the subcommand at `depth` of the path a message invoked
/// (`set` at depth 0 for `!config set lang de`), as registered (not the
/// alias the user typed). For hand-written
/// [`Command::call_prefix_at`](super::command::Command::call_prefix_at)
/// implementations of groups.
///
/// # Errors
///
/// An internal error when `ctx` answers an interaction or the path is
/// shorter: the group's subcommands do not match the code.
pub fn prefix_subcommand_at(ctx: &Ctx, depth: usize) -> Result<String> {
    ctx.message_source()
        .and_then(|source| source.path.get(depth))
        .cloned()
        .ok_or_else(|| {
            Error::internal(format!(
                "a prefix group expected a subcommand at depth {depth}"
            ))
        })
}

/// One prefix invocation: the message, and what answering it needs.
pub(crate) struct MessageSource {
    /// The invoking message.
    pub(crate) message: Arc<MessageCreate>,
    pub(crate) http: Http,
    pub(crate) states: States,
    /// The client's outgoing middleware; `None` when there are none.
    pub(crate) outgoing: Option<Chain<point::Outgoing>>,
    /// The command, for the Views it opens.
    pub(crate) origin: Arc<super::router::RouteOrigin>,
    /// The command's registered name.
    pub(crate) command: String,
    /// The trigger as typed (`!`), with a space after a mention.
    pub(crate) trigger: String,
    /// The subcommand names after a group's name, as registered.
    pub(crate) path: Vec<String>,
    /// The text after the command name (and the subcommand names).
    pub(crate) arguments: String,
    /// What ephemeral answers do.
    pub(crate) ephemeral: EphemeralFallback,
    /// Whether the command answers ephemerally by default (its
    /// `ephemeral` key).
    pub(crate) ephemeral_by_default: bool,
    /// How many of the message's files the parameters took so far.
    pub(crate) files_taken: std::sync::atomic::AtomicUsize,
    /// The remembered invocation, with edit tracking.
    pub(crate) tracked: Option<Arc<edits::Tracked>>,
    /// Which run of the remembered invocation this is.
    pub(crate) run: Option<edits::Run>,
    /// Whether the same command ran for an earlier text of the message.
    pub(crate) rerun: bool,
    /// Whether this run posted its first message.
    pub(crate) answered: std::sync::atomic::AtomicBool,
    /// The bot's application, learned from `READY`, for persistent
    /// Views; `None` before it.
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    pub(crate) application: Option<rda_model::id::ApplicationId>,
    /// What every context of this use shares.
    pub(crate) this_use: Arc<super::one_use::OneUse>,
}

impl MessageSource {
    /// Remembers that the command ran for the message, with edit tracking.
    pub(crate) fn started(&self) {
        if let Some(tracked) = &self.tracked {
            tracked.ran(&self.command, &self.path);
        }
    }

    /// Sends `reply` in the message's channel, as a reply to the message
    /// when `as_reply`; an ephemeral answer goes as [`EphemeralFallback`]
    /// says.
    pub(crate) async fn send(&self, ctx: &Ctx, reply: Reply, as_reply: bool) -> Result<Message> {
        if reply.is_ephemeral() || self.ephemeral_by_default {
            match self.ephemeral {
                EphemeralFallback::Error => return Err(Error::needs_interaction()),
                EphemeralFallback::Dm => return self.message.author.id.send(ctx, reply).await,
                EphemeralFallback::Public => {}
            }
        }
        self.post(reply, as_reply).await
    }

    /// Posts `reply` in the message's channel through the outgoing
    /// middleware, whatever its visibility.
    pub(crate) async fn post(&self, reply: Reply, as_reply: bool) -> Result<Message> {
        let mut reply =
            crate::ext::run_outgoing(self.outgoing.as_ref(), OutgoingKind::ChannelMessage, reply)
                .await?;
        reply.validate_new_for(&self.http)?;
        let files = reply.take_files();
        // discord: developers/resources/message.mdx, "Message Reference
        // Structure": `fail_if_not_exists: false` still sends the message
        // when the invocation was deleted meanwhile.
        let reference = as_reply.then(|| {
            rda_http::api::MessageReferenceRequest::new(self.message.id).fail_if_not_exists(false)
        });
        // With edit tracking, the first message of a run replaces the
        // answer of the run before, if there was one.
        let first = !self
            .answered
            .swap(true, std::sync::atomic::Ordering::Relaxed);
        let tracked = self.tracked.as_ref().filter(|_| first);
        if let Some(tracked) = tracked
            && let Some((channel, previous)) = tracked.answer()
            && !reply.has_poll()
        {
            // discord: developers/resources/message.mdx, "Edit Message":
            // `attachments` lists every attachment kept; an empty list
            // removes the old files, new uploads are added.
            let edit = reply.clone().replace_message().clear_files();
            let body = rda_http::api::UpdateMessageRequest::from(edit);
            match self
                .http
                .api()
                .update_message(channel, previous, body)
                .idempotent()
                .files(&files)
                .await
            {
                Ok(message) => return Ok(message),
                Err(error) => {
                    let error = Error::from(error);
                    if !error.is_not_found() {
                        return Err(error);
                    }
                    // The answer was deleted: post a new one.
                }
            }
        }
        let reply = crate::ext::repeatable(&self.http, reply);
        let safe_to_repeat = reply.has_nonce();
        let body = reply.into_message(reference, false);
        let message = self
            .http
            .api()
            .create_message(self.message.channel_id, body)
            .files(&files)
            .idempotent_if(safe_to_repeat)
            .await?;
        if let Some(tracked) = tracked {
            tracked.set_answer(Some((message.channel_id, message.id)));
        }
        Ok(message)
    }

    /// Shows the typing indicator in the message's channel; a failure is
    /// logged, since it is only a hint.
    // discord: developers/resources/channel.mdx, "Trigger Typing
    // Indicator": expires after 10 seconds, meant for a command that takes
    // a few seconds.
    pub(crate) async fn typing(&self) {
        if let Err(error) = self
            .http
            .api()
            .trigger_typing_indicator(self.message.channel_id)
            .await
        {
            tracing::debug!(%error, "the typing indicator could not be shown");
        }
    }
}

#[cfg(test)]
mod flag_tests {
    use super::*;

    #[test]
    fn flag_setters_with_a_condition_match_the_plain_ones() {
        let spec = || PrefixSpec::new("info");
        assert_eq!(
            spec().guild_only_if(true).dm_only_if(true).nsfw_if(true),
            spec().guild_only().dm_only().nsfw()
        );
        assert_eq!(
            spec()
                .guild_only()
                .dm_only()
                .nsfw()
                .guild_only_if(false)
                .dm_only_if(false)
                .nsfw_if(false),
            spec()
        );
    }
}
