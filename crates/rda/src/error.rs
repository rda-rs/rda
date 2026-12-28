//! The error type of handlers: [`Error`], with two kinds the user sees.
//!
//! - A **user error** is meant for the person who used the bot: a refusal
//!   or a correction such as "You can't ban yourself." Create one with
//!   [`bail!`](crate::bail), [`ensure!`](crate::ensure),
//!   [`OrUser::or_user`] or [`Error::user`]. Its text is shown to them as
//!   is, so it must not contain internal details.
//! - An **internal error** is everything else, typically arriving through
//!   `?` from any `std::error::Error`. The person sees only a generic
//!   message with a short reference ([`Error::reference`]) that also
//!   appears in the log, so a report can be matched to its log line.
//!
//! [`Error::kind`] tells finer cases apart (missing permissions, an expired
//! interaction, a rate limit) for code that wants to react to them.
//!
//! Text converts too: `Err("the cache file is corrupt")?` (a `&str`,
//! `String` or `Box<dyn std::error::Error + Send + Sync>`) is an internal
//! error. Text for the user always goes through `bail!` or
//! [`Error::user`].
//!
//! # Functions with another error type
//!
//! `?` turns other errors into an [`Error`], but not the other way round:
//! [`Error`] is no `std::error::Error`. In a function that returns
//! `Box<dyn std::error::Error + Send + Sync>`, or an error enum of yours,
//! convert RDA's errors with [`Error::into_boxed`]:
//!
//! ```
//! type BoxError = Box<dyn std::error::Error + Send + Sync>;
//!
//! fn limit(text: &str) -> rda::Result<u32> {
//!     rda::ensure!(text.len() < 3, "At most two digits.");
//!     Ok(text.parse()?)
//! }
//!
//! // A helper that other code of yours uses too.
//! fn load(text: &str) -> Result<u32, BoxError> {
//!     Ok(limit(text).map_err(rda::Error::into_boxed)?)
//! }
//!
//! // Back in a handler, it is still the user error that `limit` made.
//! let error = rda::Error::from(load("1000").unwrap_err());
//! assert!(error.is_user());
//! ```
//!
//! # Working with `anyhow`
//!
//! An `anyhow::Error` converts with `?` like any other error: it becomes an
//! internal error whose causes are its context chain, so helpers written
//! with `anyhow` can be called from handlers as they are. The `anyhow`
//! feature adds two things:
//!
//! - [`Error::downcast_ref`] sees through it to the error it was made
//!   from (`err.downcast_ref::<std::io::Error>()`);
//! - on native targets, `From<rda::Error> for anyhow::Error`, so a function
//!   returning `anyhow::Result` can use `?` on RDA's results. An RDA error
//!   that goes through `anyhow` and back keeps its kind: a user error made
//!   in a helper is still shown to the user.
//!
//! [`bail!`](crate::bail) and `anyhow::bail!` mean different things:
//! RDA's makes a user error, shown to the user as is; anyhow's makes an
//! `anyhow::Error`, which is an internal error once it reaches a handler
//! (and only compiles in a function returning `anyhow::Result`). When both
//! are used in one file, write `anyhow::bail!` with its path.

/// The two classification axes of every error (from `rda-base`): see
/// [`Error::retry_class`] and [`Error::culprit`].
pub use rda_base::error::{Culprit, RetryClass};

use crate::texts::Value;
use std::error::Error as StdError;
use std::fmt;
use std::time::Duration;

#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
use rda_gateway::shard::close::FatalReason;
use rda_http::commands::SyncError;
use rda_http::error::{HttpError, InvalidBodySource};

/// A handler's result. `Result` alone means `Result<(), rda::Error>`.
pub type Result<T = (), E = Error> = core::result::Result<T, E>;

use rda_http::error::codes::{
    CANNOT_FORWARD_UNREADABLE, MISSING_ACCESS, MISSING_PERMISSIONS, UNKNOWN_INTERACTION,
};

/// What the user sees when the bot was asked to forward a message whose
/// content it cannot read.
const CANNOT_FORWARD_TEXT: &str =
    "I can't forward that message because I'm not allowed to read its content.";

/// What the user sees when a permission question cannot be answered from
/// the cache yet.
const PERMISSIONS_UNKNOWN_TEXT: &str = "The server is not loaded yet; try again in a moment.";

/// Who lacks the permissions of a
/// [`MissingPermissions`](ErrorKind::MissingPermissions) error.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PermissionHolder {
    /// The user who used the command (its `user_permissions`).
    User,
    /// The bot: a command's `bot_permissions`, a permission preflight, or
    /// Discord's error 50013.
    Bot,
}

/// Why something cannot work in a server until its staff change something
/// there; see [`Error::server_problem`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ServerProblem {
    /// The channel or role does not exist any more. Forget it, and ask the
    /// staff to choose another one.
    Gone,
    /// The bot may not do it: it lacks a permission, does not see the
    /// channel, or its highest role is not above the role or member it
    /// should change. It works again once the staff allow it.
    Forbidden,
}

rda_base::__error_codes! {
    /// What kind of error an [`Error`] is.
    ///
    /// Every kind has a stable [code](Self::code) and a page that says what to
    /// do about it ([`docs_url`](Self::docs_url)); [`Error::code`] and
    /// [`Error::docs_url`] give the most specific ones for an error, and the
    /// log line of a failed handler carries both.
    #[derive(Clone, Debug, PartialEq, Eq)]
    #[non_exhaustive]
    pub enum ErrorKind {
        /// A message for the user (see the [module docs](self)).
        User => "user",
        /// An internal error with no finer kind.
        Internal => "internal",
        /// A REST request failed.
        Http => "http",
        /// A REST request would have waited too long for a rate limit.
        #[non_exhaustive]
        RateLimited {
            /// When it could go.
            retry_after: Duration,
        } => "rate-limited",
        /// The bot lacks a permission for what it tried: Discord refused with
        /// error 50013, or a permission preflight found the request certain
        /// to fail and did not send it. A preflight error is a
        /// [user error](Error::is_user) whose message says what is missing
        /// (see [`Error::missing_permissions`]).
        #[non_exhaustive]
        MissingPermissions {
            /// What is missing; empty when Discord refused (error 50013),
            /// which does not say.
            missing: rda_model::permissions::Permissions,
            /// Who lacks them.
            holder: PermissionHolder,
        } => "missing-permissions",
        /// The bot cannot see the resource (Discord error 50001).
        MissingAccess => "missing-access",
        /// A permission or role hierarchy question, such as whether the bot
        /// may ban a member, could not be answered reliably because the
        /// cache lacks the data: the guild is not loaded yet, the bot's
        /// membership or one of the roles involved is not cached.
        ///
        /// A [user error](Error::is_user): the cache usually fills within
        /// moments, so the user is asked to try again ("The server is not
        /// loaded yet; try again in a moment.", translatable under
        /// `rda-permissions-unknown`, see [`texts`](crate::texts)). The
        /// reason is kept in the kind and in the log line.
        #[non_exhaustive]
        PermissionsUnknown {
            /// What is missing.
            reason: rda_model::permissions::UnknownReason,
        } => "permissions-unknown",
        /// The interaction expired: nothing can be sent for it, or a
        /// `ReplyHandle` (with the `framework` feature) was used after its
        /// token expired and its message cannot be reached otherwise.
        InteractionExpired => "interaction-expired",
        /// An interaction handler ran longer than its time limit and was
        /// cancelled. An internal error: the user sees the generic message
        /// unless an error handler answers differently. Not to be confused
        /// with [`WaitTimedOut`](Self::WaitTimedOut), where the user did not
        /// answer in time.
        #[non_exhaustive]
        HandlerTimeout {
            /// The time limit it ran past.
            limit: Duration,
        } => "handler-timeout",
        /// A modal was requested after the interaction was already answered.
        #[non_exhaustive]
        ModalTooLate {
            /// How long after receipt.
            elapsed: Duration,
        } => "modal-too-late",
        /// A message or modal broke one of Discord's limits; it was not sent.
        InvalidMessage => "invalid-message",
        /// Too many collectors, menus or modals are open.
        CapacityExceeded => "capacity-exceeded",
        /// Waiting for the user timed out, for example for a modal they closed
        /// without sending. Nothing is shown to them. Not to be confused with
        /// [`HandlerTimeout`](Self::HandlerTimeout), where the bot's own
        /// handler ran too long.
        WaitTimedOut => "wait-timed-out",
        /// A command was used again before its cooldown ran out. A user
        /// error: the user is told how long to wait.
        #[non_exhaustive]
        Cooldown {
            /// How long until it can be used.
            remaining: Duration,
        } => "cooldown",
        /// The user (or their server) has no entitlement to a SKU a command
        /// requires (`requires_sku`). A user error: the answer carries a
        /// premium button for the SKU.
        #[non_exhaustive]
        MissingSku {
            /// The SKU that is required.
            sku: rda_model::id::SkuId,
        } => "missing-sku",
        /// Something only an interaction can do was asked of a prefix command
        /// (a message): opening a modal or an Activity, an ephemeral answer
        /// under [`EphemeralFallback::Error`], a confirmation shown in place
        /// or a check that needs interaction data (`requires_sku`, `nsfw`). A
        /// user error asking to use the slash command instead.
        ///
        #[cfg_attr(
            feature = "gateway",
            doc = "[`EphemeralFallback::Error`]: crate::interaction::prefix::EphemeralFallback::Error"
        )]
        #[cfg_attr(
            not(feature = "gateway"),
            doc = "[`EphemeralFallback::Error`]: crate#feature-flags"
        )]
        NeedsInteraction => "needs-interaction",
        /// The bot's setup is wrong, so it cannot run: what the client's
        /// `build` refuses (its message lists every problem), an invalid
        /// configuration value, a shard setup Discord would refuse, a
        /// command sync that would remove many commands, or a dev guild the
        /// bot is not in. Its [`Culprit`] is the configuration: starting
        /// again without a change gives the same error.
        Setup => "setup",
    }
}

/// The underlying error an [`Error`] can carry: any
/// `std::error::Error + Send + Sync` on native targets, and any
/// `std::error::Error` on wasm32, where values need not cross threads (so
/// JavaScript errors, which are not `Send`, convert too).
#[cfg(not(target_arch = "wasm32"))]
pub type ErrorSource = dyn StdError + Send + Sync + 'static;

/// The underlying error an [`Error`] can carry: any
/// `std::error::Error + Send + Sync` on native targets, and any
/// `std::error::Error` on wasm32, where values need not cross threads (so
/// JavaScript errors, which are not `Send`, convert too).
#[cfg(target_arch = "wasm32")]
pub type ErrorSource = dyn StdError + 'static;

/// A handler error. See the [module docs](self).
///
/// Any `std::error::Error + Send + Sync + 'static` converts into it with
/// `?` (on wasm32 any `std::error::Error + 'static`; see
/// [`ErrorSource`]), and so does anything else that converts into a
/// boxed [`ErrorSource`]: `anyhow::Error`, `Box<dyn Error + Send + Sync>`,
/// `String` and `&str`, all as internal errors. It deliberately does not
/// implement `std::error::Error` itself (that would conflict with the
/// conversion); use [`source`](Self::source) or
/// [`downcast_ref`](Self::downcast_ref) to look inside, and
/// [`into_boxed`](Self::into_boxed) where such an error is asked for.
pub struct Error {
    inner: Box<Inner>,
}

struct Inner {
    kind: ErrorKind,
    message: Option<String>,
    source: Option<Box<ErrorSource>>,
    context: Vec<String>,
    /// For a framework text, its translation key and variables; the
    /// message is then the built-in English.
    text: Option<crate::texts::Text>,
    /// The user has been told already, by whoever returned the error.
    shown: bool,
    /// The error says that the bot was not given what was asked for, such
    /// as shared state, a store or the cache.
    #[cfg_attr(not(feature = "framework"), allow(dead_code))]
    not_provided: bool,
    /// Whether a command came that the running code defines differently.
    #[cfg_attr(not(feature = "framework"), allow(dead_code))]
    outdated_command: bool,
}

impl Error {
    /// A user error with `message`, shown to the user as is.
    pub fn user(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::User, Some(message.into()), None)
    }

    /// A user error with one of your typed messages (see
    /// [`i18n!`](crate::i18n!)), shown in the user's language: the message
    /// in the interaction's locale, else in the client's default locale.
    /// [`bail!`](crate::bail!) and [`ensure!`](crate::ensure!) accept a
    /// typed message too: `bail!(msg::NotInVoice)`.
    ///
    /// Outside an interaction (or without `ClientBuilder::locales`),
    /// [`user_message`](Self::user_message) is the message's key.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// rda::i18n!("locales"); // queue-full = The queue already has { $count } songs.
    ///
    /// return Err(Error::user_t(msg::QueueFull { count: 50 }));
    /// ```
    #[cfg(feature = "i18n")]
    pub fn user_t<M: crate::i18n::Message>(message: M) -> Self {
        let text = crate::texts::Text::from_message(&message);
        let mut error = Self::new(ErrorKind::User, Some(text.key.to_owned()), None);
        error.inner.text = Some(text);
        error
    }

    /// The user error for a use rejected by a cooldown with `remaining`
    /// time left.
    pub fn cooldown(remaining: Duration) -> Self {
        // Whole seconds, rounded up: "0 s" would read as "now".
        let seconds = remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0);
        let message = if seconds <= 1 {
            "Slow down! You can use this again in a second.".to_owned()
        } else if seconds < 120 {
            format!("Slow down! You can use this again in {seconds} seconds.")
        } else {
            format!(
                "Slow down! You can use this again in {} minutes.",
                seconds.div_ceil(60)
            )
        };
        Self::new(ErrorKind::Cooldown { remaining }, Some(message), None).with_text(
            crate::texts::COOLDOWN,
            vec![
                ("seconds", Value::Number(seconds)),
                ("minutes", Value::Number(seconds.div_ceil(60))),
            ],
        )
    }

    /// The [`PermissionsUnknown`](ErrorKind::PermissionsUnknown) error for
    /// a permission question the cache cannot answer for `reason`.
    ///
    /// It is a [user error](Self::is_user) asking the user to try again in
    /// a moment, in their language (key `rda-permissions-unknown`). Its
    /// [`Display`](fmt::Display), which the log shows, names `reason` as
    /// well.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::Error;
    /// use rda::model::permissions::UnknownReason;
    ///
    /// let error = Error::permissions_unknown(UnknownReason::GuildNotReady);
    /// assert!(error.is_user());
    /// assert_eq!(
    ///     error.user_message(),
    ///     Some("The server is not loaded yet; try again in a moment.")
    /// );
    /// ```
    pub fn permissions_unknown(reason: rda_model::permissions::UnknownReason) -> Self {
        Self::new(
            ErrorKind::PermissionsUnknown { reason },
            Some(PERMISSIONS_UNKNOWN_TEXT.to_owned()),
            None,
        )
        .with_text(crate::texts::PERMISSIONS_UNKNOWN, Vec::new())
        .context(format!("permissions could not be checked ({reason})"))
    }

    /// The [`MissingPermissions`](ErrorKind::MissingPermissions) error for
    /// a request a permission preflight found certain to fail, such as
    /// "Ban Members missing; target member's highest role 'Mod' is above
    /// the bot's highest role 'Bot'".
    ///
    /// It is a [user error](Self::is_user): the denial's text is shown to
    /// the person who asked the bot to act, since it tells them (or the
    /// server's admins) what to fix. Discord's own 50013 errors stay
    /// internal errors of the same kind.
    pub fn missing_permissions(denial: &rda_model::permissions::preflight::Denial) -> Self {
        Self::new(
            ErrorKind::MissingPermissions {
                missing: denial.missing(),
                holder: PermissionHolder::Bot,
            },
            Some(denial.to_string()),
            None,
        )
    }

    /// The [`MissingPermissions`](ErrorKind::MissingPermissions) error for
    /// a command used by someone who lacks its `user_permissions`, such as
    /// "You need the Manage Messages permission to use this command."
    ///
    /// It is a [user error](Self::is_user). `missing` should not be empty;
    /// the names come from
    /// [`Permissions::names`](rda_model::permissions::Permissions::names).
    pub fn missing_user_permissions(missing: rda_model::permissions::Permissions) -> Self {
        let noun = permission_noun(missing);
        Self::new(
            ErrorKind::MissingPermissions {
                missing,
                holder: PermissionHolder::User,
            },
            Some(format!(
                "You need the {} {noun} to use this command.",
                missing.names()
            )),
            None,
        )
        .with_text(
            crate::texts::MISSING_USER_PERMISSIONS,
            permission_args(missing),
        )
    }

    /// The [`MissingPermissions`](ErrorKind::MissingPermissions) error for
    /// a command the bot cannot carry out because it lacks the command's
    /// `bot_permissions` where it was used, such as "I need the Manage
    /// Roles, Pin Messages permissions here to do that."
    ///
    /// It is a [user error](Self::is_user): it tells the user (or the
    /// server's admins) what to grant the bot. `missing` should not be
    /// empty.
    pub fn missing_bot_permissions(missing: rda_model::permissions::Permissions) -> Self {
        let noun = permission_noun(missing);
        Self::new(
            ErrorKind::MissingPermissions {
                missing,
                holder: PermissionHolder::Bot,
            },
            Some(format!(
                "I need the {} {noun} here to do that.",
                missing.names()
            )),
            None,
        )
        .with_text(
            crate::texts::MISSING_BOT_PERMISSIONS,
            permission_args(missing),
        )
    }

    /// A [`WaitTimedOut`](ErrorKind::WaitTimedOut) error described by `message`
    /// (for the log only).
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn timed_out(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::WaitTimedOut, Some(message.into()), None)
    }

    /// The [`HandlerTimeout`](ErrorKind::HandlerTimeout) error for a handler cancelled
    /// after `limit`.
    #[cfg_attr(not(feature = "framework"), allow(dead_code))]
    pub(crate) fn timeout(limit: Duration) -> Self {
        let message = format!("the handler ran longer than {limit:?} and was cancelled");
        Self::new(ErrorKind::HandlerTimeout { limit }, Some(message), None)
    }

    /// A [`CapacityExceeded`](ErrorKind::CapacityExceeded) error described
    /// by `message`.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn capacity_exceeded(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::CapacityExceeded, Some(message.into()), None)
    }

    /// A user error with a framework text that has no variables: shown
    /// as `english`, or translated under `key`.
    pub(crate) fn user_text(key: &'static str, english: &str) -> Self {
        Self::user(english).with_text(key, Vec::new())
    }

    /// A user error with the framework text `key` and its variables
    /// `args`, shown as `english` when no translation applies.
    #[cfg_attr(not(feature = "framework"), allow(dead_code))]
    pub(crate) fn user_text_with(
        key: &'static str,
        english: &str,
        args: Vec<(&'static str, Value)>,
    ) -> Self {
        Self::user(english).with_text(key, args)
    }

    /// The user error for an `owners_only` command used by someone who
    /// does not own the application.
    pub fn owners_only() -> Self {
        Self::user_text(
            crate::texts::OWNERS_ONLY,
            "Only the bot's owners can use this.",
        )
    }

    /// The user error for a `requires_sku` command used without an
    /// entitlement to `sku`; the framework's answer adds a premium button
    /// for it.
    pub fn missing_sku(sku: rda_model::id::SkuId) -> Self {
        Self::new(
            ErrorKind::MissingSku { sku },
            Some("This is a premium feature.".to_owned()),
            None,
        )
        .with_text(crate::texts::PREMIUM_REQUIRED, Vec::new())
    }

    /// The user error for something only an interaction can do, asked of
    /// a prefix command (see [`ErrorKind::NeedsInteraction`]).
    pub fn needs_interaction() -> Self {
        Self::new(
            ErrorKind::NeedsInteraction,
            Some("This only works with the slash command.".to_owned()),
            None,
        )
        .with_text(crate::texts::NEEDS_INTERACTION, Vec::new())
    }

    /// The user error for a command or click of a plugin that is turned
    /// off in the guild ([`App::toggleable`]).
    ///
    #[cfg_attr(
        feature = "gateway",
        doc = "[`App::toggleable`]: crate::plugin::App::toggleable"
    )]
    #[cfg_attr(
        not(feature = "gateway"),
        doc = "[`App::toggleable`]: crate#feature-flags"
    )]
    pub fn plugin_disabled() -> Self {
        Self::user_text(
            crate::texts::PLUGIN_DISABLED,
            "This feature is turned off in this server.",
        )
    }

    /// The user error for a plugin that is turned off for the whole bot.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn plugin_unavailable() -> Self {
        Self::user_text(
            crate::texts::NOT_AVAILABLE,
            "This isn't available right now.",
        )
    }

    /// An internal error described by `message` (for the log only).
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Internal, Some(message.into()), None)
    }

    /// A [`Setup`](ErrorKind::Setup) error described by `message`.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn setup(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Setup, Some(message.into()), None)
    }

    /// The same error as a [`Setup`](ErrorKind::Setup) error.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn into_setup(mut self) -> Self {
        self.inner.kind = ErrorKind::Setup;
        self
    }

    /// An internal error for something the bot was built without: shared
    /// state, a store, the cache.
    #[cfg(feature = "framework")]
    pub(crate) fn not_provided(message: impl Into<String>) -> Self {
        let mut error = Self::internal(message);
        error.inner.not_provided = true;
        error
    }

    /// Whether the error means "there is none here", which an optional
    /// handler parameter turns into `None`, and not "it could not be found
    /// out".
    #[cfg(feature = "framework")]
    pub(crate) fn is_absence(&self) -> bool {
        match self.inner.kind {
            // The cache may know a moment later.
            ErrorKind::PermissionsUnknown { .. } => false,
            ErrorKind::MissingAccess => true,
            _ => self.inner.not_provided || self.is_user() || self.is_not_found(),
        }
    }

    /// The value of an optional handler parameter that failed with `self`:
    /// `None` for an [absence](Self::is_absence).
    #[cfg(feature = "framework")]
    pub(crate) fn absent<T>(self) -> Result<Option<T>> {
        if self.is_absence() {
            Ok(None)
        } else {
            Err(self)
        }
    }

    fn new(kind: ErrorKind, message: Option<String>, source: Option<Box<ErrorSource>>) -> Self {
        Self {
            inner: Box::new(Inner {
                kind,
                message,
                source,
                context: Vec::new(),
                text: None,
                shown: false,
                not_provided: false,
                outdated_command: false,
            }),
        }
    }

    fn with_text(mut self, key: &'static str, args: Vec<(&'static str, Value)>) -> Self {
        self.inner.text = Some(crate::texts::Text { key, args });
        self
    }

    /// This error, marked as one the user has been told of: returned from a
    /// handler it is logged and passed to the error handlers, but not shown
    /// a second time.
    #[cfg_attr(not(all(feature = "framework", feature = "gateway")), allow(dead_code))]
    pub(crate) fn shown(mut self) -> Self {
        self.inner.shown = true;
        self
    }

    /// Whether the user has been told of the error.
    #[cfg_attr(not(feature = "framework"), allow(dead_code))]
    pub(crate) fn is_shown(&self) -> bool {
        self.inner.shown
    }

    /// The user message as `translator` shows it: translated for a
    /// framework text the client's translations have.
    #[cfg_attr(not(feature = "framework"), allow(dead_code))]
    pub(crate) fn user_message_in(&self, translator: &crate::texts::Translator) -> Option<String> {
        let message = self.user_message()?;
        Some(match &self.inner.text {
            // The app's own messages have no built-in English text.
            Some(text) if !text.key.starts_with("rda-") => translator.show_app(text),
            Some(text) => translator.show(text, || message.to_owned()),
            None => message.to_owned(),
        })
    }

    /// What the user is told of an error that is not theirs: that something
    /// went wrong, with [`reference`](Self::reference), or what fits better
    /// for a kind of failure they can do something about.
    #[cfg(feature = "framework")]
    pub(crate) fn failure_text(&self, translator: &crate::texts::Translator) -> String {
        if self.inner.outdated_command {
            return translator.show_key(
                crate::texts::COMMAND_CHANGED,
                "This command was changed. Please try again in a moment.",
            );
        }
        let reference = self.reference();
        let text = crate::texts::Text {
            key: crate::texts::SOMETHING_WENT_WRONG,
            args: vec![("reference", Value::Text(reference.clone()))],
        };
        translator.show(&text, || {
            format!("Something went wrong (ref `{reference}`).")
        })
    }

    /// The same internal error, marked as caused by a command whose
    /// registered definition is not the one of the running code: during a
    /// rolling deploy, or after going back to an older build.
    #[cfg(feature = "framework")]
    pub(crate) fn outdated_command(mut self) -> Self {
        self.inner.outdated_command = true;
        self
    }

    /// Whether the error is meant for the user: [`Error::user`],
    /// [`Error::cooldown`], [`Error::missing_permissions`],
    /// [`Error::missing_user_permissions`],
    /// [`Error::missing_bot_permissions`] and
    /// [`Error::permissions_unknown`] errors, among others.
    pub fn is_user(&self) -> bool {
        match self.inner.kind {
            ErrorKind::User
            | ErrorKind::Cooldown { .. }
            | ErrorKind::MissingSku { .. }
            | ErrorKind::NeedsInteraction
            | ErrorKind::PermissionsUnknown { .. } => true,
            // A preflight denial carries its message; Discord's 50013
            // arrives as a source with no message and stays internal.
            ErrorKind::MissingPermissions { .. } => {
                self.inner.message.is_some() && self.inner.source.is_none()
            }
            _ => false,
        }
    }

    /// The error's kind.
    pub fn kind(&self) -> &ErrorKind {
        &self.inner.kind
    }

    /// The most specific stable error code of the error, such as
    /// `rate-limited` or `token-invalid`.
    ///
    /// A known cause wins over the [kind](Self::kind): the error
    /// `Client::run` returns after a shard stopped for good has the code
    /// of its reason (the gateway's `FatalReason`, for example
    /// `token-invalid`). The same mistakes found before connecting have
    /// the same codes (with the `gateway` feature): a bot token that is
    /// missing from the environment, malformed there or rejected by the
    /// REST API is `token-invalid`, and missing privileged intents are
    /// `disallowed-intents`. Every other error has its
    /// kind's code ([`ErrorKind::code`]).
    ///
    /// Codes never change once released; use them in log filters, metrics
    /// and alert rules. The log line of a failed handler carries the code
    /// in its `error_code` field.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::Error;
    ///
    /// assert_eq!(Error::user("No such tag.").code(), "user");
    /// assert_eq!(Error::internal("broken").code(), "internal");
    /// ```
    pub fn code(&self) -> &'static str {
        #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
        if let Some(reason) = self.fatal_reason() {
            return reason.code();
        }
        self.inner.kind.code()
    }

    /// The page that explains the error's [code](Self::code) and what to
    /// do about it, on rda.rs, for the release line in use (for example
    /// `https://rda.rs/v/0.1/e/rate-limited`). The link holds nothing but
    /// the version and the code. The log line of a handler that failed with
    /// an internal error carries it in its `docs` field; the line of a
    /// [user error](Self::is_user) has only the code.
    pub fn docs_url(&self) -> String {
        #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
        if let Some(reason) = self.fatal_reason() {
            return reason.docs_url();
        }
        self.inner.kind.docs_url()
    }

    /// The gateway reason behind a start-up error, if there is one: the
    /// reason a shard stopped for good, or the close code missing
    /// privileged intents would have caused.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    fn fatal_reason(&self) -> Option<FatalReason> {
        if let Some(stopped) = self.downcast_ref::<crate::client::ShardStopped>() {
            return Some(stopped.reason);
        }
        // A bad token usually fails the first REST request or is never
        // found at all, so no shard gets to report close code 4004.
        let rejected = matches!(
            self.downcast_ref(),
            Some(rda_http::error::HttpError::Unauthorized { .. })
        );
        if rejected
            || self
                .downcast_ref::<rda_model::secret::TokenFromEnvError>()
                .is_some()
        {
            return Some(FatalReason::TokenInvalid);
        }
        self.downcast_ref::<crate::client::MissingIntents>()
            .map(|_| FatalReason::DisallowedIntents)
    }

    /// Whether, and when, what failed may be tried again: the
    /// [`RetryClass`] of the REST or store error it came from, or else one
    /// read from its [kind](Self::kind):
    /// [`After`](RetryClass::After) for a rate limit or a cooldown,
    /// [`Backoff`](RetryClass::Backoff) when too many waits were open, and
    /// [`Never`](RetryClass::Never) for everything else (user errors,
    /// missing permissions, expired interactions, invalid messages, and
    /// errors of unknown origin).
    ///
    /// Use it in code that retries on its own, such as a job that decides
    /// whether to fail at once.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use rda::Error;
    /// use rda::error::{Culprit, RetryClass};
    ///
    /// let cooldown = Error::cooldown(Duration::from_secs(5));
    /// assert_eq!(cooldown.retry_class(), RetryClass::After(Duration::from_secs(5)));
    /// assert_eq!(cooldown.culprit(), Culprit::User);
    /// assert_eq!(Error::internal("broken").culprit(), Culprit::Developer);
    /// ```
    pub fn retry_class(&self) -> RetryClass {
        if let Some(error) = self.http_error() {
            return error.retry_class();
        }
        if let Some(error) = self.downcast_ref::<rda_store::StoreError>() {
            return error.retry_class();
        }
        #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
        if let Some(stopped) = self.downcast_ref::<crate::client::ShardStopped>() {
            return match stopped.reason {
                FatalReason::SessionStartsExhausted { reset_after, .. } => {
                    RetryClass::After(reset_after)
                }
                _ if stopped.restart_helps => RetryClass::Backoff,
                _ => RetryClass::Never,
            };
        }
        match self.inner.kind {
            ErrorKind::RateLimited { retry_after } => RetryClass::After(retry_after),
            ErrorKind::Cooldown { remaining } => RetryClass::After(remaining),
            ErrorKind::CapacityExceeded | ErrorKind::PermissionsUnknown { .. } => {
                RetryClass::Backoff
            }
            _ => RetryClass::Never,
        }
    }

    /// Who is responsible for the error: the [`Culprit`] of the REST or
    /// store error it came from ([`Config`](Culprit::Config) for a shard
    /// that stopped for good, such as on an invalid token or a privileged
    /// intent the application may not use, for privileged intents the
    /// startup check finds disabled before any shard connects, for a
    /// token missing from the environment, and for a
    /// [`Setup`](ErrorKind::Setup) error), or else one
    /// read from its
    /// [kind](Self::kind): [`User`](Culprit::User) for
    /// [user errors](Self::is_user) and a wait the user let time out,
    /// [`Permissions`](Culprit::Permissions) for missing permissions or
    /// access, [`Infra`](Culprit::Infra) when too many waits were open, and
    /// [`Developer`](Culprit::Developer) for the rest (internal errors,
    /// handler timeouts, a modal opened too late, an invalid message).
    ///
    /// A shard that stopped because Discord requires more shards is
    /// [`Infra`](Culprit::Infra) for a client without a configured shard
    /// range: its next start asks Discord for the count again.
    pub fn culprit(&self) -> Culprit {
        // A user error stays the user's, whatever request it came from.
        if self.inner.kind == ErrorKind::User {
            return Culprit::User;
        }
        if self.inner.kind == ErrorKind::Setup {
            return Culprit::Config;
        }
        if let Some(error) = self.http_error() {
            return error.culprit();
        }
        if let Some(error) = self.downcast_ref::<rda_store::StoreError>() {
            return error.culprit();
        }
        if self
            .downcast_ref::<rda_model::secret::TokenFromEnvError>()
            .is_some()
        {
            return Culprit::Config;
        }
        #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
        if self
            .downcast_ref::<crate::client::MissingIntents>()
            .is_some()
        {
            return Culprit::Config;
        }
        #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
        if let Some(stopped) = self.downcast_ref::<crate::client::ShardStopped>() {
            return match stopped.reason {
                FatalReason::SessionStartsExhausted { .. } => Culprit::Infra,
                _ if stopped.restart_helps => Culprit::Infra,
                _ => Culprit::Config,
            };
        }
        match self.inner.kind {
            ErrorKind::MissingPermissions { .. } | ErrorKind::MissingAccess => Culprit::Permissions,
            ErrorKind::CapacityExceeded | ErrorKind::PermissionsUnknown { .. } => Culprit::Infra,
            ErrorKind::WaitTimedOut => Culprit::User,
            _ if self.is_user() => Culprit::User,
            _ => Culprit::Developer,
        }
    }

    /// The message for the user, for a user error.
    pub fn user_message(&self) -> Option<&str> {
        if self.is_user() {
            self.inner.message.as_deref()
        } else {
            None
        }
    }

    /// The underlying error, if the error came from one.
    pub fn source(&self) -> Option<&ErrorSource> {
        self.inner.source.as_deref()
    }

    /// The underlying error as a `T`, if it is one.
    pub fn downcast_ref<T: StdError + 'static>(&self) -> Option<&T> {
        self.inner.source.as_deref()?.downcast_ref()
    }

    /// Discord's JSON error code, when the error is a REST request Discord
    /// answered with one (for example 50007 when a user does not accept
    /// direct messages from the bot); `None` for every other error.
    ///
    /// Compare it with the named constants of
    /// [`rda::http::error::codes`](rda_http::error::codes) rather than with
    /// bare numbers.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, user: rda::model::id::UserId) -> rda::Result {
    /// use rda::http::error::codes;
    /// use rda::prelude::*;
    ///
    /// match user.send(&ctx, "Your report was received.").await {
    ///     Ok(_) => {}
    ///     Err(error) if error.discord_code() == Some(codes::BLOCKED_BY_AUTOMOD) => {
    ///         ctx.reply("AutoMod blocked that message.").ephemeral().await?;
    ///     }
    ///     Err(error) => return Err(error),
    /// }
    /// # Ok(()) }
    /// ```
    pub fn discord_code(&self) -> Option<u32> {
        self.http_error()?.code()
    }

    /// Whether a direct message failed because the user cannot get one from
    /// the bot: they do not accept its messages or blocked it (Discord's
    /// error 50007), or share no server with it any more (50278).
    ///
    /// Both are common and not the bot's fault, so tell the user or go on
    /// without the message.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// match ctx.user_id().send(&ctx, "Your report was received.").await {
    ///     Err(error) if error.is_dm_closed() => {
    ///         ctx.reply("I could not DM you; please open your DMs.").ephemeral().await?;
    ///     }
    ///     sent => {
    ///         sent?;
    ///     }
    /// }
    /// # Ok(()) }
    /// ```
    pub fn is_dm_closed(&self) -> bool {
        use rda_http::error::codes;
        matches!(
            self.discord_code(),
            Some(codes::CANNOT_SEND_TO_USER | codes::NO_MUTUAL_GUILDS)
        )
    }

    /// Whether Discord answered the REST request with `404 Not Found`: the
    /// channel, message, member, role or other object the request named
    /// does not exist (any more), or the bot cannot see it. Discord then
    /// usually sends one of the `UNKNOWN_*`
    /// [codes](rda_http::error::codes) as well, which
    /// [`discord_code`](Self::discord_code) returns.
    ///
    /// `false` for every error that is not a Discord answer, such as a
    /// user error or a network failure.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(http: rda::prelude::Http, channel: rda::model::id::ChannelId, message: rda::model::id::MessageId) -> rda::Result {
    /// // Deleting a message someone else already deleted is fine.
    /// match http.api().delete_message(channel, message).await.map_err(rda::Error::from) {
    ///     Err(error) if !error.is_not_found() => return Err(error),
    ///     _ => {}
    /// }
    /// # Ok(()) }
    /// ```
    pub fn is_not_found(&self) -> bool {
        // discord: developers/topics/opcodes-and-status-codes.mdx, "HTTP
        // Response Codes": 404 NOT FOUND, the resource does not exist.
        self.http_error()
            .is_some_and(|error| error.status() == Some(404))
    }

    /// What the staff of the server have to repair before this can work, if
    /// it is up to them: a deleted channel or role, or a permission the bot
    /// lacks.
    ///
    /// Trying again does not help with these, and they are no fault in the
    /// bot. A bot that posts to a channel somebody chose months ago, such as
    /// a log or a welcome message, can tell the staff once and stop, instead
    /// of failing with every event.
    ///
    /// `None` for everything else: an outage or a rate limit, a user who
    /// takes no direct messages (see [`is_dm_closed`](Self::is_dm_closed)),
    /// a permission that the *user* of a command lacks, and an OAuth2 token
    /// without a scope. It reads the original error, so
    /// [`into_user`](Self::into_user) and [`context`](Self::context) do not
    /// change the answer.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::error::ServerProblem;
    /// use rda::prelude::*;
    ///
    /// # async fn run(http: Http, log: ChannelId) -> Result {
    /// if let Err(error) = log.send(&http, "A member joined.").await {
    ///     match error.server_problem() {
    ///         Some(ServerProblem::Gone) => println!("forget the channel {log}"),
    ///         Some(_) => println!("tell the staff that I cannot write in {log}"),
    ///         None => return Err(error),
    ///     }
    /// }
    /// # Ok(()) }
    /// ```
    pub fn server_problem(&self) -> Option<ServerProblem> {
        use rda_http::error::codes;

        let Some(error) = self.http_error() else {
            // Found out by RDA itself, without a request.
            return match self.inner.kind {
                ErrorKind::MissingPermissions {
                    holder: PermissionHolder::Bot,
                    ..
                }
                | ErrorKind::MissingAccess => Some(ServerProblem::Forbidden),
                _ => None,
            };
        };
        if matches!(error, HttpError::GuildForbidden { .. }) {
            return Some(ServerProblem::Forbidden);
        }
        // discord: developers/topics/opcodes-and-status-codes.mdx, "JSON
        // Error Codes": 10003, 10011, 50001 and 50013; 0 is the general
        // error, which says no more than the status.
        match error.code() {
            Some(codes::UNKNOWN_CHANNEL | codes::UNKNOWN_ROLE) => Some(ServerProblem::Gone),
            Some(codes::MISSING_ACCESS | codes::MISSING_PERMISSIONS) => {
                Some(ServerProblem::Forbidden)
            }
            None | Some(0) if error.status() == Some(403) => Some(ServerProblem::Forbidden),
            _ => None,
        }
    }

    /// The HTTP status of the REST error this error came from, if any.
    #[cfg(feature = "cache")]
    #[cfg_attr(not(feature = "framework"), allow(dead_code))]
    pub(crate) fn http_status(&self) -> Option<u16> {
        self.http_error()?.status()
    }

    /// The REST error this error came from, directly or through a failed
    /// interaction response; `None` for every other error.
    ///
    /// Use it to read more than [`discord_code`](Self::discord_code) and
    /// [`is_not_found`](Self::is_not_found) tell, such as the HTTP status or
    /// the fields Discord refused. Unlike
    /// [`downcast_ref`](Self::downcast_ref), it also finds the REST error
    /// inside a `ResponseError`.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::Error;
    ///
    /// assert!(Error::user("Pick a song first.").http_error().is_none());
    /// ```
    pub fn http_error(&self) -> Option<&HttpError> {
        let source = self.inner.source.as_deref()?;
        if let Some(error) = source.downcast_ref::<HttpError>() {
            return Some(error);
        }
        if let Some(SyncError::Http(error)) = source.downcast_ref::<SyncError>() {
            return Some(error);
        }
        #[cfg(all(feature = "oauth", not(target_arch = "wasm32")))]
        if let Some(crate::oauth::OAuthError::Http(error)) =
            source.downcast_ref::<crate::oauth::OAuthError>()
        {
            return Some(error);
        }
        #[cfg(feature = "framework")]
        if let Some(crate::interaction::ResponseError::Http(error)) =
            source.downcast_ref::<crate::interaction::ResponseError>()
        {
            return Some(error);
        }
        None
    }

    /// Turns the error into a user error that shows `message`, keeping what
    /// went wrong for the log: the source stays reachable (see
    /// [`downcast_ref`](Self::downcast_ref)), and an earlier message becomes
    /// [context](Self::context).
    ///
    /// Unlike [`or_user`](OrUser::or_user), which drops the error it
    /// replaces. [`ResultExt::user_context`] does the same on a `Result`.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::Error;
    ///
    /// let error = Error::from("x".parse::<u8>().unwrap_err()).into_user("That is not a number.");
    /// assert!(error.is_user());
    /// assert_eq!(error.user_message(), Some("That is not a number."));
    /// assert!(error.downcast_ref::<std::num::ParseIntError>().is_some());
    /// ```
    #[must_use]
    pub fn into_user(mut self, message: impl Into<String>) -> Self {
        self.inner.kind = ErrorKind::User;
        self.inner.text = None;
        if let Some(earlier) = self.inner.message.replace(message.into()) {
            self.inner.context.push(earlier);
        }
        self
    }

    /// Adds `context` (what was being done) to the error, for the log.
    #[must_use]
    pub fn context(mut self, context: impl Into<String>) -> Self {
        self.inner.context.push(context.into());
        self
    }

    /// The underlying causes that [`Display`](fmt::Display) does not
    /// show, outermost first: the source chain below the part the error's
    /// own text already names.
    pub(crate) fn causes(&self) -> impl Iterator<Item = &(dyn StdError + 'static)> {
        let source = self
            .inner
            .source
            .as_deref()
            .map(|source| source as &(dyn StdError + 'static));
        // Without a message, Display shows the source itself.
        let first = match self.inner.message {
            Some(_) => source,
            None => source.and_then(StdError::source),
        };
        std::iter::successors(first, |cause: &&(dyn StdError + 'static)| (*cause).source())
    }

    /// This error as a boxed `std::error::Error`, for a function that
    /// returns `Box<dyn std::error::Error + Send + Sync>` or keeps the cause
    /// of its own error type in one:
    /// `.map_err(rda::Error::into_boxed)?`.
    ///
    /// The box shows the same text and the same causes. Converted back into
    /// an [`Error`] (with `?` in a handler), it is this error again: a user
    /// error is still shown to the user as is, and
    /// [`kind`](Self::kind) and [`downcast_ref`](Self::downcast_ref) answer
    /// as before. That holds for the box itself, not for one that is the
    /// source of another error.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::Error;
    ///
    /// #[derive(Debug)]
    /// struct ImportError {
    ///     line: usize,
    ///     cause: Box<dyn std::error::Error + Send + Sync>,
    /// }
    ///
    /// fn read(line: usize) -> rda::Result {
    ///     Err(Error::internal("no such role"))
    /// }
    ///
    /// fn import() -> Result<(), ImportError> {
    ///     read(3).map_err(|error| ImportError { line: 3, cause: error.into_boxed() })
    /// }
    ///
    /// let error = import().unwrap_err();
    /// assert_eq!(error.line, 3);
    /// assert_eq!(error.cause.to_string(), "no such role");
    /// ```
    pub fn into_boxed(self) -> Box<ErrorSource> {
        Box::new(Carried(self))
    }

    /// A short reference for this error, six hex digits, shown to the user
    /// with an internal error and written to the log with it, so the two
    /// can be matched.
    ///
    /// Inside the handling of an event or interaction it is the trace's
    /// correlation ID ([`TraceContext::correlation_id`]): the first six hex
    /// digits of the trace ID, which the handler's span also carries as
    /// `trace_id` in the logs and in exported traces, so the reference
    /// finds every log line and span of the failed work. Outside any trace
    /// it is derived from the error itself.
    ///
    /// [`TraceContext::correlation_id`]: rda_base::trace::TraceContext::correlation_id
    pub fn reference(&self) -> String {
        if let Some(trace) = rda_base::trace::current() {
            return trace.correlation_id();
        }
        // The error's heap address is unique among live errors; mixing it
        // spreads nearby addresses over the six digits.
        let address = std::ptr::from_ref::<Inner>(&self.inner) as usize as u64;
        let mixed = address.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40;
        format!("{mixed:06x}")
    }
}

impl<E> From<E> for Error
where
    E: Into<Box<ErrorSource>> + 'static,
{
    fn from(error: E) -> Self {
        #[cfg(feature = "anyhow")]
        let error = {
            let mut slot = Some(error);
            if let Some(error) = (&mut slot as &mut dyn std::any::Any)
                .downcast_mut::<Option<anyhow::Error>>()
                .and_then(Option::take)
            {
                return Self::from_source(anyhow_source(error));
            }
            // The slot is only emptied above, for an `anyhow::Error`.
            let Some(error) = slot else {
                return Self::internal("unknown error");
            };
            error
        };
        Self::from_source(error.into())
    }
}

impl Error {
    /// The error for a boxed underlying error, classified by its type.
    fn from_source(source: Box<ErrorSource>) -> Self {
        // A reply an outgoing middleware stopped carries the middleware's
        // own error: give that back as is, so a user error stays one.
        #[cfg(feature = "framework")]
        let source = match source.downcast::<crate::interaction::ResponseError>() {
            Ok(response) => match *response {
                crate::interaction::ResponseError::Rejected(inner) => return *inner,
                other => Box::new(other) as Box<ErrorSource>,
            },
            Err(source) => source,
        };
        // An error that was boxed, or went through `anyhow`, comes back as
        // it was.
        let source = match source.downcast::<Carried>() {
            Ok(carried) => return carried.0,
            Err(source) => source,
        };
        // A forward of a message the bot cannot read: tell the user why,
        // and keep Discord's error as the source for the log.
        if let Some(http) = source.downcast_ref::<HttpError>()
            && http.code() == Some(CANNOT_FORWARD_UNREADABLE)
        {
            return Self::new(
                ErrorKind::User,
                Some(CANNOT_FORWARD_TEXT.to_owned()),
                Some(source),
            );
        }
        // A name a user chose for their server's command.
        #[cfg(feature = "framework")]
        if let Some(rda_http::commands::SyncError::Reserved { name, .. }) = source.downcast_ref() {
            return Self::user_text_with(
                crate::texts::COMMAND_RESERVED,
                &format!("`{name}` is a command of the bot; choose another name."),
                vec![("command", Value::Text(name.clone()))],
            );
        }
        let kind = classify(&*source);
        Self::new(kind, None, Some(source))
    }
}

/// An [`Error`] as a `std::error::Error`, which [`Error`] itself cannot be.
/// Converted again it comes back unchanged (a user error stays one).
struct Carried(Error);

impl fmt::Display for Carried {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl fmt::Debug for Carried {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

impl StdError for Carried {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.0.causes().next()
    }
}

/// `error` as an underlying error that downcasts to the type it was made
/// from, with its context chain as the source chain.
#[cfg(feature = "anyhow")]
fn anyhow_source(error: anyhow::Error) -> Box<ErrorSource> {
    error.reallocate_into_boxed_dyn_error_without_backtrace()
}

/// Puts an RDA error into an `anyhow::Error` (feature `anyhow`, native
/// targets), so a helper that returns `anyhow::Result` can use `?` on
/// RDA's own results. The error keeps its kind: converted back into an
/// [`Error`] with `?`, a user error is still shown to the user as is.
#[cfg(all(feature = "anyhow", not(target_arch = "wasm32")))]
impl From<Error> for anyhow::Error {
    fn from(error: Error) -> Self {
        anyhow::Error::new(Carried(error))
    }
}

/// "permission" or "permissions", by how many names `missing` has.
fn permission_args(missing: rda_model::permissions::Permissions) -> Vec<(&'static str, Value)> {
    vec![
        ("permissions", Value::Text(missing.names().to_string())),
        (
            "count",
            Value::Number(u64::from(missing.bits().count_ones())),
        ),
    ]
}

fn permission_noun(missing: rda_model::permissions::Permissions) -> &'static str {
    if missing.bits().count_ones() == 1 {
        "permission"
    } else {
        "permissions"
    }
}

/// The kind of a converted error, read from the known error types.
fn classify(error: &(dyn StdError + 'static)) -> ErrorKind {
    if let Some(error) = error.downcast_ref::<HttpError>() {
        return match error {
            HttpError::RateLimited { retry_after, .. } => ErrorKind::RateLimited {
                retry_after: *retry_after,
            },
            HttpError::InvalidBody {
                source: Some(InvalidBodySource::Message(_)),
                ..
            } => ErrorKind::InvalidMessage,
            _ => match error.code() {
                Some(MISSING_PERMISSIONS) => ErrorKind::MissingPermissions {
                    missing: rda_model::permissions::Permissions::empty(),
                    holder: PermissionHolder::Bot,
                },
                Some(MISSING_ACCESS) => ErrorKind::MissingAccess,
                Some(UNKNOWN_INTERACTION) => ErrorKind::InteractionExpired,
                _ => ErrorKind::Http,
            },
        };
    }
    if let Some(SyncError::Http(error)) = error.downcast_ref::<SyncError>() {
        return classify(error);
    }
    #[cfg(all(feature = "oauth", not(target_arch = "wasm32")))]
    if let Some(crate::oauth::OAuthError::Http(error)) =
        error.downcast_ref::<crate::oauth::OAuthError>()
    {
        return classify(error);
    }
    if error.is::<rda_http::builders::ValidationError>() {
        return ErrorKind::InvalidMessage;
    }
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    if error.is::<crate::config::ConfigError>() {
        return ErrorKind::Setup;
    }
    #[cfg(feature = "framework")]
    if error.is::<crate::setup::BuildError>() {
        return ErrorKind::Setup;
    }
    #[cfg(feature = "framework")]
    {
        use crate::interaction::ResponseError;
        #[cfg(feature = "gateway")]
        if error.is::<rda_gateway::waiter::CapacityExceeded>() {
            return ErrorKind::CapacityExceeded;
        }
        if let Some(error) = error.downcast_ref::<ResponseError>() {
            return match error {
                ResponseError::Expired | ResponseError::TokenExpired => {
                    ErrorKind::InteractionExpired
                }
                ResponseError::ModalTooLate { elapsed } => {
                    ErrorKind::ModalTooLate { elapsed: *elapsed }
                }
                ResponseError::Invalid(_) => ErrorKind::InvalidMessage,
                ResponseError::Http(error) => classify(error),
                ResponseError::Rejected(error) => error.kind().clone(),
                _ => ErrorKind::Internal,
            };
        }
    }
    ErrorKind::Internal
}

impl fmt::Display for Error {
    /// A user error shows its message; an internal one its context chain
    /// and cause, for the log.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for context in self.inner.context.iter().rev() {
            write!(f, "{context}: ")?;
        }
        match (&self.inner.message, &self.inner.source) {
            (Some(message), _) => f.write_str(message),
            (None, Some(source)) => write!(f, "{source}"),
            (None, None) => f.write_str("unknown error"),
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Error")
            .field("kind", &self.inner.kind)
            .field("message", &self.inner.message)
            .field("context", &self.inner.context)
            .field("source", &self.inner.source)
            .finish()
    }
}

/// Turns a missing value into a user error.
///
/// Only RDA implements this trait.
pub trait OrUser<T>: crate::sealed::Sealed {
    /// The value, or a user error with `message`. The error of a `Result`
    /// is dropped; keep it for the log with [`ResultExt::user_context`].
    ///
    /// # Errors
    ///
    /// A user error with `message` when there is no value.
    fn or_user(self, message: impl Into<String>) -> Result<T>;
}

impl<T> OrUser<T> for Option<T> {
    fn or_user(self, message: impl Into<String>) -> Result<T> {
        self.ok_or_else(|| Error::user(message))
    }
}

impl<T, E> OrUser<T> for core::result::Result<T, E> {
    fn or_user(self, message: impl Into<String>) -> Result<T> {
        self.map_err(|_| Error::user(message))
    }
}

/// Adds context to the error of a `Result`.
///
/// Only RDA implements this trait.
pub trait ResultExt<T>: crate::sealed::Sealed {
    /// Converts the error and adds `context` (what was being done).
    ///
    /// # Errors
    ///
    /// The converted error, with `context`, when there was one.
    fn context(self, context: impl Into<String>) -> Result<T>;

    /// Converts the error into a user error that shows `message` and keeps
    /// the error as its source, for the log; see [`Error::into_user`].
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::error::ResultExt;
    ///
    /// let error = "x".parse::<u8>().user_context("That is not a number.").unwrap_err();
    /// assert_eq!(error.user_message(), Some("That is not a number."));
    /// ```
    ///
    /// # Errors
    ///
    /// The user error, when there was an error.
    fn user_context(self, message: impl Into<String>) -> Result<T>
    where
        Self: Sized,
    {
        let message = message.into();
        self.context(message.clone())
            .map_err(|error| error.into_user(message))
    }

    /// The value, or `None` when Discord does not know the message, channel,
    /// member or other object any more
    /// ([`Error::is_not_found`]). Every other error stays one.
    ///
    /// For what may be gone without that being a mistake: a message somebody
    /// else deleted, a member who left.
    ///
    /// # Errors
    ///
    /// The converted error, when it is any other one.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// # async fn run(http: Http, guild: GuildId, user: UserId) -> Result {
    /// let member = http.api().get_guild_member(guild, user).await.none_if_not_found()?;
    /// match member {
    ///     Some(member) => println!("still here since {:?}", member.joined_at),
    ///     None => println!("left the server"),
    /// }
    /// # Ok(()) }
    /// ```
    fn none_if_not_found(self) -> Result<Option<T>>;
}

impl<T, E: Into<Error>> ResultExt<T> for core::result::Result<T, E> {
    fn none_if_not_found(self) -> Result<Option<T>> {
        match self.map_err(Into::into) {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.is_not_found() => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn context(self, context: impl Into<String>) -> Result<T> {
        self.map_err(|error| error.into().context(context))
    }

    fn user_context(self, message: impl Into<String>) -> Result<T> {
        self.map_err(|error| error.into().into_user(message))
    }
}

/// Returns early with a user error: `bail!("Unknown song `{q}`")`.
///
/// The text is shown to the user as is; do not put internal details in it.
/// With the `i18n` feature, a typed message from [`i18n!`]
/// works too and is shown in the user's language (see
/// [`Error::user_t`]): `bail!(msg::QueueFull { count: 50 })`.
///
#[cfg_attr(feature = "i18n", doc = "[`i18n!`]: crate::i18n!")]
#[cfg_attr(not(feature = "i18n"), doc = "[`i18n!`]: crate#feature-flags")]
#[cfg_attr(not(feature = "i18n"), doc = "[`Error::user_t`]: crate#feature-flags")]
#[macro_export]
macro_rules! bail {
    ($message:literal $(,)?) => {
        return ::core::result::Result::Err($crate::Error::user(::std::format!($message)))
    };
    ($format:literal, $($argument:tt)+) => {
        return ::core::result::Result::Err($crate::Error::user(::std::format!($format, $($argument)+)))
    };
    ($message:expr $(,)?) => {{
        #[allow(unused_imports)]
        use $crate::__private::{UserErrorFromMessage as _, UserErrorFromText as _};
        return ::core::result::Result::Err(
            (&&$crate::__private::UserError::new($message)).to_user_error(),
        );
    }};
}

/// The value conversion behind `bail!`, reached by the macro through
/// `__private` only.
#[cfg(feature = "framework")]
pub(crate) mod bail {
    use super::Error;

    /// Picks `Error::user_t` for a typed message and `Error::user` for
    /// anything else in `bail!(expr)`, by method resolution order: the
    /// message impl is on `&UserError`, so it is found first.
    pub struct UserError<T>(core::cell::Cell<Option<T>>);

    impl<T> UserError<T> {
        /// Wraps the value given to `bail!`.
        pub fn new(value: T) -> Self {
            Self(core::cell::Cell::new(Some(value)))
        }

        fn take(&self) -> T {
            self.0.take().expect("a `bail!` value is converted once")
        }
    }

    /// The text conversion of `bail!`.
    pub trait UserErrorFromText {
        /// The user error for the text.
        fn to_user_error(&self) -> Error;
    }

    impl<T: Into<String>> UserErrorFromText for UserError<T> {
        fn to_user_error(&self) -> Error {
            Error::user(self.take())
        }
    }

    /// The typed message conversion of `bail!`.
    pub trait UserErrorFromMessage {
        /// The user error for the message.
        fn to_user_error(&self) -> Error;
    }

    #[cfg(feature = "i18n")]
    impl<M: crate::i18n::Message> UserErrorFromMessage for &UserError<M> {
        fn to_user_error(&self) -> Error {
            Error::user_t(self.take())
        }
    }
}

/// Returns early with a user error unless `condition` holds:
/// `ensure!(!target.bot, "I don't ban bots.")`.
#[macro_export]
macro_rules! ensure {
    ($condition:expr, $($message:tt)+) => {
        if !$condition {
            $crate::bail!($($message)+);
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_has_its_released_code() {
        let kinds = [
            ErrorKind::User,
            ErrorKind::Internal,
            ErrorKind::Http,
            ErrorKind::RateLimited {
                retry_after: Duration::ZERO,
            },
            ErrorKind::MissingPermissions {
                missing: rda_model::permissions::Permissions::empty(),
                holder: PermissionHolder::Bot,
            },
            ErrorKind::MissingAccess,
            ErrorKind::PermissionsUnknown {
                reason: rda_model::permissions::UnknownReason::ChannelMissing,
            },
            ErrorKind::InteractionExpired,
            ErrorKind::HandlerTimeout {
                limit: Duration::ZERO,
            },
            ErrorKind::ModalTooLate {
                elapsed: Duration::ZERO,
            },
            ErrorKind::InvalidMessage,
            ErrorKind::CapacityExceeded,
            ErrorKind::WaitTimedOut,
            ErrorKind::Cooldown {
                remaining: Duration::ZERO,
            },
            ErrorKind::MissingSku {
                sku: rda_model::id::SkuId::new(1).unwrap(),
            },
            ErrorKind::NeedsInteraction,
            ErrorKind::Setup,
        ];
        let codes: Vec<_> = kinds.iter().map(ErrorKind::code).collect();
        assert_eq!(codes, ErrorKind::ERROR_CODES);
    }

    fn refused(status: u16, body: &str) -> Error {
        let error = rda_http::error::DiscordError::parse(body.as_bytes());
        HttpError::__status("POST /x", status, error, bytes_body()).into()
    }

    #[test]
    fn problems_of_the_server_are_told_from_all_others() {
        use rda_http::error::codes;

        let problem = |status, code: u32| {
            refused(status, &format!(r#"{{"code":{code},"message":"No"}}"#)).server_problem()
        };
        for code in [codes::UNKNOWN_CHANNEL, codes::UNKNOWN_ROLE] {
            assert_eq!(problem(404, code), Some(ServerProblem::Gone));
        }
        for code in [codes::MISSING_ACCESS, codes::MISSING_PERMISSIONS, 0] {
            assert_eq!(problem(403, code), Some(ServerProblem::Forbidden));
        }
        assert_eq!(
            refused(403, "").server_problem(),
            Some(ServerProblem::Forbidden)
        );
        // Closed direct messages, a message that is gone, an outage.
        assert_eq!(problem(403, codes::CANNOT_SEND_TO_USER), None);
        assert_eq!(problem(404, codes::UNKNOWN_MESSAGE), None);
        assert_eq!(refused(500, "").server_problem(), None);

        let ban = rda_model::permissions::Permissions::BAN_MEMBERS;
        assert_eq!(
            Error::missing_bot_permissions(ban).server_problem(),
            Some(ServerProblem::Forbidden)
        );
        assert_eq!(Error::missing_user_permissions(ban).server_problem(), None);
        assert_eq!(Error::user("No").server_problem(), None);

        let told = refused(403, "").into_user("I may not write there.");
        assert_eq!(told.server_problem(), Some(ServerProblem::Forbidden));
    }

    #[test]
    fn only_what_is_not_found_becomes_none() {
        let answer = |status| Err::<u8, _>(refused(status, "")).none_if_not_found();
        assert_eq!(Ok::<_, Error>(1).none_if_not_found().unwrap(), Some(1));
        assert_eq!(answer(404).unwrap(), None);
        assert!(answer(403).is_err());
    }

    #[test]
    fn an_error_links_to_the_page_of_its_code_and_nothing_else() {
        let error = Error::cooldown(Duration::from_secs(3));
        assert_eq!(error.code(), "cooldown");
        assert_eq!(
            error.docs_url(),
            format!(
                "https://rda.rs/v/{}.{}/e/cooldown",
                env!("CARGO_PKG_VERSION_MAJOR"),
                env!("CARGO_PKG_VERSION_MINOR")
            )
        );
    }

    #[test]
    #[cfg(feature = "gateway")]
    fn a_start_up_error_reports_its_gateway_code() {
        let stopped = Error::from(crate::client::ShardStopped::new(FatalReason::TokenInvalid));
        assert_eq!(stopped.code(), "token-invalid");
        assert_eq!(stopped.docs_url(), FatalReason::TokenInvalid.docs_url());
        let intents = Error::from(crate::client::MissingIntents(vec![
            "GUILD_MEMBERS".to_owned(),
        ]));
        assert_eq!(intents.code(), "disallowed-intents");
        assert!(intents.to_string().ends_with(&format!(
            "(see {})",
            FatalReason::DisallowedIntents.docs_url()
        )));
    }

    #[test]
    #[cfg(feature = "gateway")]
    fn a_bad_token_has_one_code_wherever_it_is_found() {
        let missing =
            rda_model::secret::Token::from_env_var("RDA_TEST_TOKEN_THAT_IS_NEVER_SET").unwrap_err();
        for error in [
            Error::from(HttpError::__unauthorized("GET /gateway/bot")),
            Error::from(HttpError::__unauthorized("GET /gateway/bot"))
                .context("reading the application"),
            Error::from(missing),
        ] {
            assert_eq!(error.code(), "token-invalid", "{error}");
            assert_eq!(error.docs_url(), FatalReason::TokenInvalid.docs_url());
        }
    }

    #[test]
    fn a_failed_command_sync_is_the_request_that_failed() {
        let outage = HttpError::__status("PUT /x", 503, None, Default::default());
        let error = Error::from(SyncError::Http(outage)).context("syncing the commands");
        assert_eq!(error.code(), "http");
        assert_eq!(error.http_error().and_then(HttpError::status), Some(503));
        // Discord may have done it; a sync can be repeated.
        assert_eq!(error.retry_class(), RetryClass::OnlyIfIdempotent);
        let limited = HttpError::__rate_limited("PUT /x", Duration::from_secs(9));
        let error = Error::from(SyncError::Http(limited));
        assert_eq!(
            error.retry_class(),
            RetryClass::After(Duration::from_secs(9))
        );
    }

    #[test]
    #[cfg(feature = "framework")]
    fn a_wrong_setup_has_its_own_code_and_is_the_configurations_fault() {
        let error = Error::from(crate::setup::BuildError::new(vec!["two of them".into()]));
        assert_eq!(error.code(), "setup");
        assert_eq!(error.culprit(), Culprit::Config);
        assert_eq!(error.retry_class(), RetryClass::Never);
    }

    #[test]
    fn text_and_boxed_errors_convert_into_internal_errors() {
        fn text() -> Result {
            Err("the cache file is corrupt")?;
            Ok(())
        }
        fn boxed() -> Result {
            let error: Box<dyn StdError + Send + Sync> = Box::new(std::io::Error::other("gone"));
            Err(error)?;
            Ok(())
        }
        let error = text().unwrap_err();
        assert!(
            !error.is_user(),
            "only `bail!` and friends make user errors"
        );
        assert_eq!(error.to_string(), "the cache file is corrupt");
        let error = boxed().unwrap_err();
        assert_eq!(*error.kind(), ErrorKind::Internal);
        assert!(error.downcast_ref::<std::io::Error>().is_some());
    }

    #[test]
    fn anyhow_errors_convert_with_question_mark() {
        fn load() -> anyhow::Result<u32> {
            let value: u32 = "x".parse()?;
            Ok(value)
        }
        fn handler() -> Result {
            load()
                .map(drop)
                .map_err(|error| error.context("reading the limit"))?;
            Ok(())
        }
        let error = handler().unwrap_err();
        assert!(!error.is_user());
        assert_eq!(*error.kind(), ErrorKind::Internal);
        assert_eq!(error.to_string(), "reading the limit");
        let causes: Vec<String> = error.causes().map(ToString::to_string).collect();
        assert_eq!(causes, ["invalid digit found in string"]);
    }

    #[test]
    #[cfg(feature = "anyhow")]
    fn errors_from_anyhow_downcast_to_their_original_type() {
        let error = Error::from(anyhow::Error::new(std::io::Error::other("refused")));
        assert_eq!(
            error
                .downcast_ref::<std::io::Error>()
                .map(ToString::to_string)
                .as_deref(),
            Some("refused")
        );
    }

    #[test]
    #[cfg(all(feature = "anyhow", not(target_arch = "wasm32")))]
    fn rda_errors_keep_their_kind_through_anyhow() {
        fn check(amount: u32) -> Result {
            if amount > 10 {
                return Err(Error::user("At most 10."));
            }
            Ok(())
        }
        fn helper(amount: u32) -> anyhow::Result<()> {
            check(amount)?;
            Ok(())
        }
        fn handler() -> Result {
            helper(11)?;
            Ok(())
        }
        let through_anyhow = helper(11).unwrap_err();
        assert_eq!(through_anyhow.to_string(), "At most 10.");
        let error = handler().unwrap_err();
        assert!(error.is_user(), "still shown to the user");
        assert_eq!(error.user_message(), Some("At most 10."));
    }

    #[test]
    fn boxed_errors_come_back_as_they_were() {
        type BoxError = Box<ErrorSource>;

        fn helper(error: Error) -> Result<(), BoxError> {
            Err(error.into_boxed())
        }
        fn handler(error: Error) -> Result {
            helper(error)?;
            Ok(())
        }
        let error = handler(Error::user("At most 10.")).unwrap_err();
        assert!(error.is_user(), "still shown to the user");
        assert_eq!(error.user_message(), Some("At most 10."));

        let refused = std::io::Error::other("refused");
        let boxed = Error::from(refused).into_user("Not saved.").into_boxed();
        let cause = boxed.source().map(ToString::to_string);
        assert_eq!(cause.as_deref(), Some("refused"));
        let error = Error::from(boxed);
        assert_eq!(error.user_message(), Some("Not saved."));
        assert!(error.downcast_ref::<std::io::Error>().is_some());
    }

    #[test]
    fn errors_classify_by_their_source_first_then_by_kind() {
        let from_http = Error::from(HttpError::__unauthorized("GET /gateway/bot"));
        assert_eq!(from_http.retry_class(), RetryClass::Never);
        assert_eq!(from_http.culprit(), Culprit::Config);
        let rate_limited = Error::from(HttpError::__rate_limited(
            "GET /users/@me",
            Duration::from_secs(3),
        ));
        assert_eq!(
            rate_limited.retry_class(),
            RetryClass::After(Duration::from_secs(3))
        );
        let store = Error::from(rda_store::StoreError::new(
            rda_store::StoreErrorKind::Unavailable,
            "connection refused",
        ));
        assert_eq!(store.retry_class(), RetryClass::Backoff);
        assert_eq!(store.culprit(), Culprit::Infra);
        let user = Error::user("Pick a smaller number.");
        assert_eq!(user.retry_class(), RetryClass::Never);
        assert_eq!(user.culprit(), Culprit::User);
        let parse = Error::from("x".parse::<u32>().unwrap_err());
        assert_eq!(parse.culprit(), Culprit::Developer);
    }

    fn check(age: u32) -> Result<u32> {
        ensure!(age >= 13, "You must be at least 13, not {age}.");
        if age > 150 {
            bail!("That's not an age.");
        }
        Ok(age)
    }

    #[test]
    fn user_errors_carry_their_message_and_internal_ones_their_cause() {
        let error = check(9).unwrap_err();
        assert!(error.is_user());
        assert_eq!(
            error.user_message(),
            Some("You must be at least 13, not 9.")
        );
        assert_eq!(check(200).unwrap_err().to_string(), "That's not an age.");

        let parsed: Result<u32> = "x".parse::<u32>().context("reading the age");
        let error = parsed.unwrap_err();
        assert_eq!(*error.kind(), ErrorKind::Internal);
        assert!(error.user_message().is_none());
        assert!(error.downcast_ref::<std::num::ParseIntError>().is_some());
        assert!(error.to_string().starts_with("reading the age: "));
        assert_eq!(error.reference().len(), 6);
        // Inside a trace, the reference is the trace's correlation ID.
        let trace = rda_base::trace::TraceContext::from_traceparent(
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        )
        .unwrap();
        let traced = rda_base::trace::with_current(trace, || error.reference());
        assert_eq!(traced, "4bf92f");

        let missing: Option<u8> = None;
        assert_eq!(
            missing
                .or_user("Set a channel first.")
                .unwrap_err()
                .user_message(),
            Some("Set a channel first.")
        );
    }

    #[test]
    fn discord_codes_and_not_found_are_read_from_rest_errors() {
        use rda_http::error::codes;

        let answer = |status: u16, code: u32| {
            HttpError::__status(
                "GET /x",
                status,
                rda_http::error::DiscordError::parse(
                    format!(r#"{{"code": {code}, "message": "m"}}"#).as_bytes(),
                ),
                bytes_body(),
            )
        };
        let gone = Error::from(answer(404, codes::UNKNOWN_MESSAGE));
        assert_eq!(gone.discord_code(), Some(10008));
        assert!(gone.is_not_found());
        let closed = Error::from(answer(403, codes::CANNOT_SEND_TO_USER));
        assert_eq!(closed.discord_code(), Some(50007));
        assert!(closed.is_dm_closed());
        assert!(Error::from(answer(403, codes::NO_MUTUAL_GUILDS)).is_dm_closed());
        assert!(!Error::from(answer(403, codes::MISSING_ACCESS)).is_dm_closed());
        assert!(!closed.is_not_found());
        assert_eq!(Error::user("No.").discord_code(), None);
        assert!(!Error::user("No.").is_not_found());
        assert_eq!(
            Error::from(HttpError::__unauthorized("GET /gateway/bot")).discord_code(),
            None
        );
        #[cfg(feature = "framework")]
        {
            let response = crate::interaction::ResponseError::Http(answer(404, 10062));
            let error = Error::from(response);
            assert_eq!(error.discord_code(), Some(codes::UNKNOWN_INTERACTION));
            assert!(error.is_not_found());
        }
    }

    #[test]
    fn discord_codes_become_kinds() {
        let status = |code: u32| {
            HttpError::__status(
                "POST /x",
                403,
                rda_http::error::DiscordError::parse(
                    format!(r#"{{"code": {code}, "message": "m"}}"#).as_bytes(),
                ),
                bytes_body(),
            )
        };
        let lacking = rda_model::permissions::Permissions::BAN_MEMBERS;
        assert_eq!(
            *Error::missing_user_permissions(lacking).kind(),
            ErrorKind::MissingPermissions {
                missing: lacking,
                holder: PermissionHolder::User,
            }
        );
        assert!(matches!(
            *Error::from(status(50013)).kind(),
            ErrorKind::MissingPermissions {
                holder: PermissionHolder::Bot,
                ..
            }
        ));
        assert!(
            !Error::from(status(50013)).is_user(),
            "Discord's refusal stays internal"
        );
        assert_eq!(*Error::from(status(50001)).kind(), ErrorKind::MissingAccess);
        assert_eq!(
            *Error::from(status(10062)).kind(),
            ErrorKind::InteractionExpired
        );
        assert_eq!(*Error::from(status(10003)).kind(), ErrorKind::Http);

        let unreadable = Error::from(status(160014));
        assert!(unreadable.is_user());
        assert_eq!(unreadable.user_message(), Some(CANNOT_FORWARD_TEXT));
        assert_eq!(
            unreadable
                .downcast_ref::<HttpError>()
                .and_then(HttpError::code),
            Some(160014),
            "Discord's error stays the source"
        );
    }

    #[test]
    fn unknown_permissions_ask_the_user_to_try_again() {
        use rda_model::permissions::UnknownReason;

        let error = Error::permissions_unknown(UnknownReason::RolesMissing);

        assert!(error.is_user());
        assert_eq!(error.user_message(), Some(PERMISSIONS_UNKNOWN_TEXT));
        assert_eq!(
            error.user_message_in(&crate::texts::Translator::default()),
            Some(PERMISSIONS_UNKNOWN_TEXT.to_owned())
        );
        assert_eq!(
            *error.kind(),
            ErrorKind::PermissionsUnknown {
                reason: UnknownReason::RolesMissing
            }
        );
        // The log line names the reason; the user's text does not.
        let logged = error.to_string();
        assert!(
            logged.starts_with("permissions could not be checked ("),
            "{logged}"
        );
        assert!(logged.ends_with(PERMISSIONS_UNKNOWN_TEXT), "{logged}");
        assert_eq!(error.culprit(), Culprit::Infra);
        assert_eq!(error.retry_class(), RetryClass::Backoff);
    }

    fn bytes_body() -> bytes::Bytes {
        bytes::Bytes::new()
    }
}
