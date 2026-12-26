//! Interactions that do not come from Discord: using the bot's own handlers
//! from a website, a command line or a test.
//!
//! A website on which staff change the same settings as in Discord needs no
//! second copy of that code. It hands the running client the click or the form
//! that Discord would have sent, and gets back what the handler answers:
//!
//! ```no_run
//! use rda::interaction::local::{Interactor, LocalAnswerKind, LocalInteraction, LocalUser};
//! use rda::prelude::*;
//!
//! /// Called by the web server after it checked who the visitor is.
//! async fn turn_on(bot: &Interactor, staff: LocalUser) -> Result<Option<String>> {
//!     let click = LocalInteraction::button(staff, "settings:welcome:on");
//!     let mut answers = bot.interact(click)?;
//!     while let Some(answer) = answers.next().await {
//!         if answer.kind == LocalAnswerKind::Message {
//!             return Ok(answer.content().map(str::to_owned));
//!         }
//!     }
//!     Ok(None)
//! }
//! ```
//!
//! The interaction goes the way of every other one: middleware, checks,
//! cooldowns, plugins that are off, error handlers, Views and waiting
//! collectors all work. Only the answers do not go to Discord. Everything sent
//! with the interaction's token, also later (follow-ups, edits, deletions),
//! arrives in [`LocalAnswers`]. Other requests, such as banning a member or
//! sending to a channel, are real.
//!
//! # Who is it?
//!
//! Discord vouches for the user, the roles and the permissions of its
//! interactions. For a local one **your code does**: sign the visitor in
//! (with OAuth2, for example), and read their roles and permissions from the
//! cache or Discord for every use, not from the browser. Handlers check the
//! permissions you give.
//!
//! A command is refused as in Discord when its definition does not allow the
//! use: when the member lacks its `default_permissions`, or when it is only
//! for servers or only for DMs. What a server changed in its own settings for
//! the command is not known here, and an age restriction (`nsfw`) is not
//! checked, since the program does not say how old the user is.
//!
//! # What do they send?
//!
//! In Discord, people can only use the buttons, menus and forms the bot sent
//! them. A web server gets whatever a browser sends. So choose the custom ID on
//! the server from those you offer instead of taking it from the browser,
//! compare the chosen values of a menu with its options, and check the length
//! of texts: nothing here does it for you, and handlers may rely on Discord
//! having done it.
//!
//! # Getting an `Interactor`
//!
//! [`Client::interactor`](crate::client::Client::interactor), or in any
//! handler `ctx.state::<Interactor>()`. It is cheap to clone and works while the
//! client runs.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use rda_base::time::Clock;
use rda_http::builders::upload::Upload;
use rda_http::local::{LocalRequest, LocalResponse};
use rda_http::route::Method;
use rda_model::command::CommandSpec;
use rda_model::id::{ApplicationId, ChannelId, GuildId, InteractionId, MessageId, RoleId, UserId};
use rda_model::image_hash::ImageHash;
use rda_model::json::FromJson as _;
use rda_model::permissions::Permissions;
use rda_model::raw::RawValue;
use rda_model::user::Locale;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::ctx::{DM_ONLY, GUILD_ONLY};
use super::worker::{InteractionWorker, WeakWorker};
use crate::error::{Error, Result};
use crate::texts;

/// Who uses a [`LocalInteraction`].
///
/// # Examples
///
/// ```
/// use rda::interaction::local::LocalUser;
/// use rda::model::id::{GuildId, UserId};
/// use rda::prelude::*;
///
/// let staff = LocalUser::new(UserId::new(42).unwrap(), "mia")
///     .in_guild(GuildId::new(7).unwrap(), Permissions::MANAGE_GUILD)
///     .roles([]);
/// # let _ = staff;
/// ```
#[derive(Clone, Debug)]
#[must_use]
pub struct LocalUser {
    id: UserId,
    name: String,
    display_name: Option<String>,
    nick: Option<String>,
    avatar: Option<ImageHash>,
    guild: Option<(GuildId, Permissions)>,
    roles: Vec<RoleId>,
}

impl LocalUser {
    /// The user `id` with the username `name`, outside a server.
    pub fn new(id: UserId, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            display_name: None,
            nick: None,
            avatar: None,
            guild: None,
            roles: Vec::new(),
        }
    }

    /// The user as a member of `guild`, with `permissions`. Handlers check
    /// these, so read them from the cache or Discord, never from the visitor's
    /// browser.
    pub fn in_guild(mut self, guild: GuildId, permissions: Permissions) -> Self {
        self.guild = Some((guild, permissions));
        self
    }

    /// The name the user shows to others instead of the username, which
    /// handlers greet them with.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::interaction::local::LocalUser;
    /// use rda::model::id::UserId;
    ///
    /// let visitor = LocalUser::new(UserId::new(42).unwrap(), "mia_1998").display_name("Mia");
    /// # let _ = visitor;
    /// ```
    pub fn display_name(mut self, name: impl Into<String>) -> Self {
        self.display_name = Some(name.into());
        self
    }

    /// The member's nickname in the server, which comes before the
    /// [`display_name`](Self::display_name) there. It needs
    /// [`in_guild`](Self::in_guild).
    pub fn nick(mut self, nick: impl Into<String>) -> Self {
        self.nick = Some(nick.into());
        self
    }

    /// The hash of the user's avatar, for handlers that show the picture;
    /// without it they see the default one.
    pub fn avatar(mut self, avatar: ImageHash) -> Self {
        self.avatar = Some(avatar);
        self
    }

    /// The member's roles.
    pub fn roles(mut self, roles: impl IntoIterator<Item = RoleId>) -> Self {
        self.roles = roles.into_iter().collect();
        self
    }
}

/// An interaction made by the program instead of Discord; see the
/// [module docs](self).
#[derive(Clone, Debug)]
#[must_use = "hand it to `Interactor::interact`"]
pub struct LocalInteraction {
    user: LocalUser,
    kind: u8,
    data: Value,
    channel: Option<ChannelId>,
    message: Option<MessageId>,
    app_permissions: Option<Permissions>,
    locale: Locale,
}

// discord: developers/interactions/receiving-and-responding.mdx, "Interaction
// Type": 2 is a command, 3 a component, 5 a submitted modal.
const COMMAND: u8 = 2;
const COMPONENT: u8 = 3;
const MODAL: u8 = 5;

impl LocalInteraction {
    fn new(user: LocalUser, kind: u8, data: Value) -> Self {
        Self {
            user,
            kind,
            data,
            channel: None,
            message: None,
            app_permissions: None,
            locale: Locale::EnUs,
        }
    }

    /// The use of the slash command `name`; add options with
    /// [`option`](Self::option).
    ///
    /// It is refused when the command's definition does not allow it to the
    /// user: see [Who is it?](self#who-is-it).
    pub fn command(user: LocalUser, name: impl Into<String>) -> Self {
        let data = json!({"id": "1", "name": name.into(), "type": 1, "options": []});
        Self::new(user, COMMAND, data)
    }

    /// An option of the command: a text, a whole number, a number or a
    /// `bool`. For users, roles, channels, files and subcommands give the
    /// whole [`data`](Self::data), since they come with more than their ID.
    ///
    /// # Panics
    ///
    /// When the interaction is not a [`command`](Self::command), or its
    /// [`data`](Self::data) is not an object with a list of options.
    #[track_caller]
    pub fn option(mut self, name: impl Into<String>, value: impl Into<Value>) -> Self {
        let value = value.into();
        // discord: developers/interactions/application-commands.mdx,
        // "Application Command Option Type".
        let kind = match &value {
            Value::Bool(_) => 5,
            Value::Number(number) if number.is_f64() => 10,
            Value::Number(_) => 4,
            _ => 3,
        };
        assert!(self.kind == COMMAND, "`option` is for a slash command");
        self.list("options")
            .push(json!({"name": name.into(), "type": kind, "value": value}));
        self
    }

    /// A click on the button with `custom_id`. Do not take the ID from a
    /// browser: see [What do they send?](self#what-do-they-send).
    pub fn button(user: LocalUser, custom_id: impl Into<String>) -> Self {
        let data = json!({"custom_id": custom_id.into(), "component_type": 2});
        Self::new(user, COMPONENT, data)
    }

    /// A choice of `values` in the string select menu with `custom_id`.
    /// Whether the menu offers them is not checked: see
    /// [What do they send?](self#what-do-they-send).
    pub fn select<V: Into<String>>(
        user: LocalUser,
        custom_id: impl Into<String>,
        values: impl IntoIterator<Item = V>,
    ) -> Self {
        let values: Vec<String> = values.into_iter().map(Into::into).collect();
        let data = json!({"custom_id": custom_id.into(), "component_type": 3, "values": values});
        Self::new(user, COMPONENT, data)
    }

    /// The submission of the modal with `custom_id`; add what was typed with
    /// [`field`](Self::field).
    pub fn modal(user: LocalUser, custom_id: impl Into<String>) -> Self {
        let data = json!({"custom_id": custom_id.into(), "components": []});
        Self::new(user, MODAL, data)
    }

    /// The text typed into the modal's input `custom_id`. Its length is not
    /// checked. For menus in a modal give the whole [`data`](Self::data).
    ///
    /// # Panics
    ///
    /// When the interaction is not a [`modal`](Self::modal), or its
    /// [`data`](Self::data) is not an object with a list of components.
    #[track_caller]
    pub fn field(mut self, custom_id: impl Into<String>, value: impl Into<String>) -> Self {
        assert!(
            self.kind == MODAL,
            "`field` is for the submission of a modal"
        );
        // discord: developers/components/reference.mdx, "Label": a label
        // (18) holds one input, here a text input (4).
        self.list("components")
            .push(json!({"type": 18, "component": {
                "type": 4, "custom_id": custom_id.into(), "value": value.into(),
            }}));
        self
    }

    /// The list `key` of the data, made if there is none.
    #[track_caller]
    fn list(&mut self, key: &str) -> &mut Vec<Value> {
        self.data
            .as_object_mut()
            .and_then(|data| data.entry(key).or_insert_with(|| json!([])).as_array_mut())
            .unwrap_or_else(|| panic!("`data` must be an object, and its `{key}` a list"))
    }

    /// The interaction's whole `data`, as Discord documents it, for what the
    /// other methods do not cover.
    pub fn data(mut self, data: Value) -> Self {
        self.data = data;
        self
    }

    /// The channel it happens in. Without it handlers see an ID that no
    /// channel has.
    pub fn channel(mut self, channel: ChannelId) -> Self {
        self.channel = Some(channel);
        self
    }

    /// The message a component is on. Without one a component is on a message
    /// that exists only for this interaction.
    pub fn message(mut self, message: MessageId) -> Self {
        self.message = Some(message);
        self
    }

    /// What the bot may do where it happens (`app_permissions`), for
    /// handlers that check the bot's own permissions.
    pub fn app_permissions(mut self, permissions: Permissions) -> Self {
        self.app_permissions = Some(permissions);
        self
    }

    /// The user's language, such as `"de"` or [`Locale::De`]; `en-US` without
    /// it.
    pub fn locale(mut self, locale: impl Into<Locale>) -> Self {
        self.locale = locale.into();
        self
    }

    /// The payload as Discord would send it.
    fn payload(&self, id: InteractionId, application: ApplicationId, token: &str) -> Value {
        // discord: developers/interactions/receiving-and-responding.mdx,
        // "Interaction Structure".
        let user = json!({
            "id": self.user.id.to_string(), "username": self.user.name, "discriminator": "0",
            "global_name": self.user.display_name,
            "avatar": self.user.avatar.as_ref().map(|avatar| avatar.to_string()),
        });
        let mut payload = json!({
            "id": id.to_string(), "application_id": application.to_string(), "type": self.kind,
            "token": token, "version": 1, "data": self.data, "locale": self.locale,
            "entitlements": [], "authorizing_integration_owners": {},
        });
        match self.user.guild {
            Some((guild, permissions)) => {
                let roles: Vec<String> = self.user.roles.iter().map(ToString::to_string).collect();
                payload["guild_id"] = guild.to_string().into();
                payload["context"] = 0.into();
                payload["member"] = json!({
                    "user": user, "roles": roles, "nick": self.user.nick,
                    "permissions": permissions.bits().to_string(),
                    "joined_at": "2015-01-01T00:00:00Z", "deaf": false, "mute": false,
                    "flags": 0, "pending": false,
                });
            }
            None => {
                payload["context"] = 1.into();
                payload["user"] = user;
            }
        }
        // Buttons and forms always have one.
        let channel = self.channel.map_or(id.get(), |channel| channel.get());
        payload["channel_id"] = channel.to_string().into();
        if let Some(permissions) = self.app_permissions {
            payload["app_permissions"] = permissions.bits().to_string().into();
        }
        if let Some(message) = self.source(id) {
            payload["message"] = json!({"id": message.to_string()});
        }
        payload
    }

    /// The message its component is on.
    fn source(&self, id: InteractionId) -> Option<MessageId> {
        let own = (self.kind == COMPONENT).then(|| MessageId::new(id.get()))?;
        self.message.or(own)
    }
}

/// Whom a command's definition is for. Discord applies it before it sends an
/// interaction; for a [`LocalInteraction`] the router does.
#[derive(Clone, Copy, Debug)]
pub(super) struct Audience {
    in_guild: bool,
    outside: bool,
    permissions: Permissions,
}

impl Audience {
    pub(super) fn of(spec: &CommandSpec) -> Self {
        let definition = spec.normalized();
        let contexts = definition.as_value().get("contexts");
        let contexts = contexts.and_then(Value::as_array);
        // discord: developers/interactions/receiving-and-responding.mdx,
        // "Interaction Context Types": 0 is a server, the others are DMs.
        // Without the list a command is for all of them.
        let any = |wanted: fn(u64) -> bool| {
            contexts.is_none_or(|contexts| contexts.iter().filter_map(Value::as_u64).any(wanted))
        };
        Self {
            in_guild: any(|context| context == 0),
            outside: any(|context| context != 0),
            permissions: super::commands::default_permissions(spec),
        }
    }

    pub(super) fn check(self, payload: &RawValue) -> Result {
        let Some(member) = payload.get("member") else {
            return match self.outside {
                true => Ok(()),
                false => Err(Error::user_text(texts::GUILD_ONLY, GUILD_ONLY)),
            };
        };
        if !self.in_guild {
            return Err(Error::user_text(texts::DM_ONLY, DM_ONLY));
        }
        let granted = member.get("permissions").and_then(RawValue::as_str);
        let granted = granted.and_then(|bits| bits.parse().ok()).unwrap_or(0);
        let granted = Permissions::from_bits_retain(granted);
        let lacking = self.permissions.difference(granted);
        if lacking.is_empty() || granted.contains(Permissions::ADMINISTRATOR) {
            return Ok(());
        }
        Err(Error::missing_user_permissions(lacking))
    }
}

/// What a handler did with a [`LocalInteraction`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LocalAnswerKind {
    /// A new message for the user. An answer after a
    /// [`Defer`](Self::Defer) is one too.
    Message,
    /// The message the component is on looks like this now. The body has only
    /// what changes.
    Update,
    /// One of the earlier answers looks like this now. The body has only what
    /// changes.
    Edit,
    /// One of the earlier answers, or the component's message, is gone.
    Delete,
    /// The handler is still working, and a message follows.
    Defer,
    /// The handler is still working, or needs to show nothing.
    DeferUpdate,
    /// A form to fill in; its submission is another interaction.
    Modal,
    /// Something else, such as the app's Activity; the body has the
    /// callback's data.
    Other,
}

/// One answer to a [`LocalInteraction`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct LocalAnswer {
    /// What was done.
    pub kind: LocalAnswerKind,
    /// The message it is about; `None` for a modal, a defer and the like.
    pub message: Option<MessageId>,
    /// The message or the modal as sent to Discord (`content`, `embeds`,
    /// `components`, ...); `null` when there is none.
    pub body: Value,
    /// The files sent with it.
    pub files: Vec<Upload>,
}

impl LocalAnswer {
    /// The message's text.
    #[must_use]
    pub fn content(&self) -> Option<&str> {
        self.body.get("content")?.as_str()
    }

    /// Whether only the user would see the message.
    #[must_use]
    pub fn is_ephemeral(&self) -> bool {
        is_ephemeral(&self.body)
    }
}

// discord: developers/resources/message.mdx, "Message Flags".
const EPHEMERAL: u64 = 1 << 6;

/// Whether the message data `body` has the EPHEMERAL flag.
fn is_ephemeral(body: &Value) -> bool {
    body["flags"].as_u64().unwrap_or(0) & EPHEMERAL != 0
}

/// The answers to a [`LocalInteraction`], as they come.
#[derive(Debug)]
pub struct LocalAnswers(mpsc::UnboundedReceiver<LocalAnswer>);

impl LocalAnswers {
    /// The next answer. `None` once nothing can answer any more: the handler
    /// and everything it started for the interaction are done.
    ///
    /// Something that keeps the interaction, such as an open
    /// [View](super::view), keeps the answers open too. A web server should
    /// send the page after the first answer it can show, or stop after a
    /// time of its choice.
    pub async fn next(&mut self) -> Option<LocalAnswer> {
        self.0.recv().await
    }

    /// Every answer, once nothing can answer any more; see
    /// [`next`](Self::next).
    pub async fn all(mut self) -> Vec<LocalAnswer> {
        let mut answers = Vec::new();
        while let Some(answer) = self.next().await {
            answers.push(answer);
        }
        answers
    }
}

/// Hands [`LocalInteraction`]s to a running client; see the
/// [module docs](self). [`Client::interactor`](crate::client::Client::interactor)
/// gives it.
#[derive(Clone)]
pub struct Interactor(Arc<Shared>);

#[derive(Default)]
struct Shared {
    running: Mutex<Option<Running>>,
    /// Makes the IDs of interactions and messages differ.
    count: AtomicU64,
}

/// The client that runs now. The worker holds the shared values, and with
/// them this, so it is held weakly.
struct Running {
    worker: WeakWorker,
    application: ApplicationId,
    clock: Arc<dyn Clock>,
}

fn not_running() -> Error {
    Error::internal("an `Interactor` needs a running client; start it with `Client::run` first")
}

impl fmt::Debug for Interactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Interactor").finish_non_exhaustive()
    }
}

impl Interactor {
    /// One without a client yet; see [`attach`](Self::attach).
    pub(crate) fn new() -> Self {
        Self(Arc::default())
    }

    /// Points it at the worker of a client that starts.
    pub(crate) fn attach(
        &self,
        worker: &InteractionWorker,
        application: ApplicationId,
        clock: Arc<dyn Clock>,
    ) {
        *self
            .0
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Running {
            worker: worker.downgrade(),
            application,
            clock,
        });
    }

    /// The member `user` of the server `guild` with their names, avatar, roles
    /// and permissions, as someone who uses the bot; `None` when they are not a
    /// member. Look them up for every use: their permissions may have changed.
    ///
    /// The member comes from the client's cache when its
    /// [policy](rda_cache::MemberPolicy) keeps members, else from Discord.
    ///
    /// # Errors
    ///
    /// The REST error when Discord cannot say, and an internal [`Error`] when
    /// the client is not running.
    #[cfg(feature = "cache")]
    pub async fn member(&self, guild: GuildId, user: UserId) -> Result<Option<LocalUser>> {
        let worker = {
            let running = self
                .0
                .running
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            running
                .as_ref()
                .and_then(|running| running.worker.upgrade())
        };
        let worker = worker.ok_or_else(not_running)?;
        let resolver =
            crate::resolve::Resolver::from_states(worker.http().clone(), worker.states());
        let Some(member) = resolver.members(guild, [user]).await?.pop() else {
            return Ok(None);
        };
        let permissions = resolver.permissions(guild, &member).await?;
        let (name, display_name, avatar) = match &member {
            crate::resolve::AnyMember::Cached(member) => {
                let user = member.user();
                (
                    user.username.to_string(),
                    user.global_name.as_ref().map(ToString::to_string),
                    user.avatar.clone(),
                )
            }
            crate::resolve::AnyMember::Fetched(member) => {
                let user = &member.user;
                (
                    user.username.to_string(),
                    user.global_name.as_ref().map(ToString::to_string),
                    user.avatar.clone(),
                )
            }
        };
        let mut found = LocalUser::new(user, name)
            .in_guild(guild, permissions)
            .roles(member.roles().iter().copied());
        found.display_name = display_name;
        found.nick = member.nick().map(str::to_owned);
        found.avatar = avatar;
        Ok(Some(found))
    }

    /// Runs the handler for `interaction` as if Discord had sent it, and
    /// returns its answers as they come. Dropping them does not stop the
    /// handler.
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when the client is not running.
    pub fn interact(&self, interaction: LocalInteraction) -> Result<LocalAnswers> {
        let (worker, application, clock) = {
            let running = self
                .0
                .running
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let running = running.as_ref().ok_or_else(not_running)?;
            let worker = running.worker.upgrade().ok_or_else(not_running)?;
            (worker, running.application, Arc::clone(&running.clock))
        };
        let id = InteractionId::new(self.next_id(&*clock)).ok_or_else(not_running)?;
        let token = format!("local-{id}");
        let payload = interaction.payload(id, application, &token).to_string();
        let payload = RawValue::from_json(&mut payload.into_bytes())
            .map_err(|error| Error::internal(format!("a local interaction: {error}")))?;
        let (sender, receiver) = mpsc::unbounded_channel();
        let recorder = Recorder {
            sender,
            interactor: self.clone(),
            clock: Arc::clone(&clock),
            application,
            channel: interaction.channel,
            source: interaction.source(id),
            sent: Mutex::default(),
        };
        let token = worker
            .http()
            .answer_locally(token, move |request| recorder.answer(request));
        worker.accept_local(payload, clock.mono(), token);
        Ok(LocalAnswers(receiver))
    }

    /// An ID as Discord would give it now.
    fn next_id(&self, clock: &dyn Clock) -> u64 {
        // discord: developers/reference.mdx, "Snowflakes": the lower 22 bits
        // make the IDs of one millisecond differ.
        let base = InteractionId::from_created_at(clock.wall()).map_or(0, |id| id.get());
        let count = self.0.count.fetch_add(1, Ordering::Relaxed) + 1;
        base | (count & 0x3f_ffff)
    }
}

/// Answers the requests of one interaction in Discord's place.
struct Recorder {
    sender: mpsc::UnboundedSender<LocalAnswer>,
    interactor: Interactor,
    clock: Arc<dyn Clock>,
    application: ApplicationId,
    channel: Option<ChannelId>,
    /// The message the component is on.
    source: Option<MessageId>,
    sent: Mutex<Sent>,
}

/// What was sent already.
#[derive(Default)]
struct Sent {
    /// The messages that exist, as Discord returns them.
    messages: HashMap<MessageId, Value>,
    /// The message `@original` names: the initial response.
    original: Option<MessageId>,
    /// A defer promised a message that was not sent yet.
    promised: bool,
    /// The promised message is for the user only.
    private: bool,
}

impl Recorder {
    fn answer(&self, request: LocalRequest) -> LocalResponse {
        let mut sent = self.sent.lock().unwrap_or_else(PoisonError::into_inner);
        if request.template.ends_with("/callback") {
            return self.callback(&mut sent, request);
        }
        let Some(named) = request.message() else {
            // discord: "Create Followup Message".
            let message = self.create(&mut sent, None, request.body, request.files);
            return LocalResponse::json(200, &message);
        };
        let id = match named {
            "@original" => sent.original.or(self.source),
            id => id.parse().ok(),
        };
        let known = id.filter(|id| sent.messages.contains_key(id) || self.source == Some(*id));
        let Some(id) = known else {
            // discord: developers/topics/opcodes-and-status-codes.mdx, "JSON".
            let unknown = json!({"code": 10008, "message": "Unknown Message"});
            return LocalResponse::json(404, &unknown);
        };
        match request.method {
            Method::Get => LocalResponse::json(200, &self.stored(&sent, id)),
            Method::Delete => {
                sent.messages.remove(&id);
                sent.promised &= sent.original != Some(id);
                self.report(LocalAnswerKind::Delete, Some(id), Value::Null, Vec::new());
                LocalResponse::no_content()
            }
            _ if sent.promised && sent.original == Some(id) => {
                let message = self.create(&mut sent, Some(id), request.body, request.files);
                LocalResponse::json(200, &message)
            }
            _ => {
                let mut message = self.stored(&sent, id);
                change(&mut message, &request.body);
                sent.messages.insert(id, message.clone());
                let kind = match self.source == Some(id) {
                    true => LocalAnswerKind::Update,
                    false => LocalAnswerKind::Edit,
                };
                self.report(kind, Some(id), request.body, request.files);
                LocalResponse::json(200, &message)
            }
        }
    }

    /// The initial response.
    fn callback(&self, sent: &mut Sent, request: LocalRequest) -> LocalResponse {
        // discord: developers/interactions/receiving-and-responding.mdx,
        // "Interaction Callback Type".
        let kind = request.body["type"].as_u64().unwrap_or(0);
        let data = request.body.get("data").cloned().unwrap_or(Value::Null);
        let message = match kind {
            4 => {
                let message = self.create(sent, None, data, request.files);
                sent.original = message["id"].as_str().and_then(|id| id.parse().ok());
                Some(message)
            }
            5 => {
                // The placeholder: the answer is its first edit.
                let id = MessageId::new(self.interactor.next_id(&*self.clock));
                if let Some(id) = id {
                    sent.messages.insert(id, self.message(id));
                }
                sent.original = id;
                sent.promised = true;
                sent.private = is_ephemeral(&data);
                self.report(LocalAnswerKind::Defer, None, data, Vec::new());
                None
            }
            6 => {
                self.report(LocalAnswerKind::DeferUpdate, None, data, Vec::new());
                None
            }
            7 => self.source.map(|id| {
                let mut message = self.stored(sent, id);
                change(&mut message, &data);
                sent.messages.insert(id, message.clone());
                self.report(LocalAnswerKind::Update, Some(id), data, request.files);
                message
            }),
            9 => {
                self.report(LocalAnswerKind::Modal, None, data, Vec::new());
                None
            }
            _ => {
                self.report(LocalAnswerKind::Other, None, data, Vec::new());
                None
            }
        };
        // discord: the same page, "Interaction Callback Response Object".
        let mut resource = json!({"type": kind});
        if let Some(message) = message {
            resource["message"] = message;
        }
        let interaction = json!({"id": self.application.to_string(), "type": 3});
        LocalResponse::json(
            200,
            &json!({"interaction": interaction, "resource": resource}),
        )
    }

    /// Adds the message `body` and returns it as Discord would. With `id` it
    /// fills the placeholder.
    fn create(
        &self,
        sent: &mut Sent,
        id: Option<MessageId>,
        mut body: Value,
        files: Vec<Upload>,
    ) -> Value {
        sent.promised &= id.is_none();
        if id.is_some() && sent.private {
            // The edit that fills the placeholder does not repeat what the
            // defer said.
            let flags = body["flags"].as_u64().unwrap_or(0) | EPHEMERAL;
            body["flags"] = flags.into();
        }
        let id = id.or_else(|| MessageId::new(self.interactor.next_id(&*self.clock)));
        let Some(id) = id else {
            return Value::Null;
        };
        let mut message = self.message(id);
        change(&mut message, &body);
        sent.messages.insert(id, message.clone());
        self.report(LocalAnswerKind::Message, Some(id), body, files);
        message
    }

    fn stored(&self, sent: &Sent, id: MessageId) -> Value {
        let known = sent.messages.get(&id);
        known.cloned().unwrap_or_else(|| self.message(id))
    }

    /// An empty message of the bot.
    fn message(&self, id: MessageId) -> Value {
        // discord: developers/resources/message.mdx, "Message Object".
        let channel = self.channel.map_or(id.get(), |channel| channel.get());
        let now = crate::context::timestamp_now(&*self.clock).to_string();
        json!({
            "id": id.to_string(), "channel_id": channel.to_string(), "type": 0,
            "application_id": self.application.to_string(),
            "webhook_id": self.application.to_string(),
            "author": {
                "id": self.application.to_string(), "username": "bot", "discriminator": "0",
                "global_name": null, "avatar": null, "bot": true,
            },
            "content": "", "timestamp": now,
            "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
            "mention_roles": [], "attachments": [], "embeds": [], "components": [],
            "pinned": false, "flags": 0,
        })
    }

    fn report(
        &self,
        kind: LocalAnswerKind,
        message: Option<MessageId>,
        body: Value,
        files: Vec<Upload>,
    ) {
        // Nobody may be waiting any more.
        let _ = self.sender.send(LocalAnswer {
            kind,
            message,
            body,
            files,
        });
    }
}

/// Puts what `body` sets into `message`.
fn change(message: &mut Value, body: &Value) {
    for field in ["content", "embeds", "components", "flags"] {
        if let Some(value) = body.get(field) {
            message[field] = match value {
                Value::Null if field == "content" => "".into(),
                Value::Null if field == "flags" => 0.into(),
                Value::Null => json!([]),
                value => value.clone(),
            };
        }
    }
}
