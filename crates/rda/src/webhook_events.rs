//! Receiving Discord's webhook events over HTTP: app authorizations,
//! entitlements, lobby and game messages, delivered to a public URL
//! instead of over the gateway.
//!
//! Set the URL as the *Webhook Events URL* on the app's **Webhooks** page in
//! the Developer Portal (or with `PATCH /applications/@me`), enable events
//! there and choose the types to receive. Then serve [`WebhookEvents`] on
//! that URL:
//!
//! ```no_run
//! use rda::webhook_events::{ApplicationAuthorized, ApplicationDeauthorized, WebhookEvents};
//! use rda::crypto::PublicKey;
//!
//! # async fn run() -> rda::Result {
//! let key: PublicKey = std::env::var("DISCORD_PUBLIC_KEY")?.parse()?;
//! WebhookEvents::new(key)
//!     .on(|event: ApplicationAuthorized| async move {
//!         tracing::info!(user = event.user.id.get(), "installed");
//!         Ok(())
//!     })
//!     .on(|event: ApplicationDeauthorized| async move {
//!         // Forget what is stored about the user.
//!         let _ = event.user.id;
//!         Ok(())
//!     })
//!     .serve(([0, 0, 0, 0], 8080), rda::shutdown_signal())
//!     .await
//! # }
//! ```
//!
//! To receive them in an HTTP server you have already, use
//! [`WebhookEvents::into_handler`].
//!
//! # What happens to a request
//!
//! 1. The Ed25519 signature over `X-Signature-Timestamp` and the raw body is
//!    checked with the app's public key, and the timestamp must be within
//!    15 seconds of the local clock. Any failure is answered `401` without
//!    parsing the body: Discord sends deliberately invalid signatures to
//!    check this and removes the URL if one is accepted.
//! 2. A body that is not JSON gets `400`.
//! 3. A `PING` (type 0), sent when the URL is saved, gets `204`.
//! 4. An event is checked against the events of the last 15 minutes: Discord
//!    retries an event it thinks was not delivered, for up to 10 minutes,
//!    and events carry no ID, so a repeat is recognized by its type,
//!    timestamp and main entity (the entitlement, the authorizing user and
//!    guild, the message). A repeat gets `204` and reaches no handler.
//! 5. The event's handlers start in tasks of their own and the request gets
//!    `204` at once: handlers never count against Discord's three seconds.
//!
//! Handlers therefore run after the answer, each on its own: two events about
//! the same entitlement that come close together are handled side by side, and
//! the older one may finish last. Compare a time or a state before you
//! overwrite something newer. An event whose handler is still
//! running when the process stops is lost, and the duplicate check lives in
//! this process only: with several replicas, or after a restart, an event
//! can reach a handler twice. Make handlers idempotent.
//!
//! With the `http-mode` feature, [`HttpBotBuilder::webhook_events`] serves
//! webhook events next to interactions on one port.
//!
//! # Run it behind a reverse proxy
//!
//! The built-in server is made to sit behind an HTTPS reverse proxy or load
//! balancer, not to face the internet on its own: Discord only calls
//! `https://` URLs, and the server speaks plain HTTP. It also serves at
//! most 256 connections at once and closes any further one at once. A
//! client that opens many connections and sends nothing holds those slots
//! for up to 5 seconds each, and by reopening them can hold them for as
//! long as it likes. Discord's own requests are then refused: interactions
//! fail for their users, and Discord stops sending webhook events to an
//! endpoint that fails to respond too often.
// discord: developers/events/webhook-events.mdx, "Responding to Events"
//! Configure the proxy to limit
//! connections and requests per client address, to time out slow clients,
//! and to keep a few connections to RDA open for reuse (each for at most two
//! minutes without a request: RDA closes one that served a signed request
//! after 130 seconds), and do not expose RDA's port to anyone but the proxy.
//! For its health check, set [`WebhookEvents::health_path`].
//!
//! [`HttpBotBuilder::webhook_events`]: crate::http_mode::HttpBotBuilder::webhook_events

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Mono};
use rda_model::application::{
    ApplicationIntegrationType, ApplicationWebhookEventType, OAuth2Scope,
};
use rda_model::guild::Guild;
use rda_model::id::{ApplicationId, ChannelId, GuildId, LobbyId, MessageId, UserId};
use rda_model::json::FromJson;
use rda_model::message::{MessageFlags, MessageType};
use rda_model::monetization::Entitlement;
use rda_model::raw::{RawError, RawValue};
use rda_model::str::Str;
use rda_model::timestamp::Timestamp;
use rda_model::user::User;
use rda_rt::crypto::{PublicKey, RequestVerifier, SIGNATURE_HEADER, TIMESTAMP_HEADER};
use rda_rt::tokio::{RealClock, TaskTracker};

use crate::endpoint::{
    Endpoint, MAX_BODY, Refusals, Request, Response, Routes, SHUTDOWN_ALLOWANCE, path_problem,
};
use crate::error::{Error, Result};
use crate::unwind::CatchPanic;

/// The widest timestamp window accepted: five minutes, as for
/// interactions.
const MAX_TIMESTAMP_WINDOW: Duration = Duration::from_secs(300);

/// How long an event is remembered to recognize Discord's retries of it:
/// longer than the 10 minutes Discord retries for.
pub const DEDUP_WINDOW: Duration = Duration::from_secs(15 * 60);

/// One webhook event as Discord sent it: the `event` object of the
/// envelope. Every event can be handled in this form; the typed events
/// ([`ApplicationAuthorized`], [`EntitlementCreate`] and the others) are
/// read from it.
///
/// A handler that takes `WebhookEvent` receives every event, including
/// types RDA has no typed form for (`QUEST_USER_ENROLLMENT`, and types
/// Discord adds later); read their [`data`](Self::data) yourself.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct WebhookEvent {
    /// The app the event is for.
    pub application_id: ApplicationId,
    /// The event type, such as
    /// [`ApplicationAuthorized`](ApplicationWebhookEventType::ApplicationAuthorized).
    pub kind: ApplicationWebhookEventType,
    /// When the event happened. `None` when Discord sent no time, or text
    /// that is none.
    ///
    /// Discord writes this time without a time zone; it is read as UTC, like
    /// all of Discord's times.
    pub timestamp: Option<Timestamp>,
    /// The event's data, whose shape depends on [`kind`](Self::kind);
    /// `None` for events without data.
    pub data: Option<RawValue>,
    /// The time as Discord wrote it, which a retry repeats to the last digit.
    sent_at: String,
}

impl WebhookEvent {
    // discord: developers/events/webhook-events.mdx, "Payload Structure"
    // and "Event Body Object": {version, application_id, type, event?} with
    // event = {type, timestamp, data?}.
    /// Reads the event from a parsed request body (the envelope): its
    /// `application_id` and its `event` object. `None` when a required
    /// field is missing, which is also the case for a `PING` (it has no
    /// event).
    ///
    /// Useful to handle events in a server of your own; verify the
    /// request's signature before parsing its body.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::webhook_events::{ApplicationDeauthorized, FromWebhookEvent, WebhookEvent};
    /// use rda_model::json::FromJson;
    /// use rda_model::raw::RawValue;
    ///
    /// let mut body = br#"{"version": 1, "application_id": "1234560123453231555", "type": 1,
    ///     "event": {"type": "APPLICATION_DEAUTHORIZED", "timestamp": "2024-10-18T14:42:53",
    ///     "data": {"user": {"id": "80351110224678912", "username": "Nelly",
    ///     "discriminator": "0"}}}}"#.to_vec();
    /// let envelope = RawValue::from_json(&mut body).expect("JSON");
    /// let event = WebhookEvent::from_envelope(&envelope).expect("an event");
    /// assert_eq!(event.kind.value(), "APPLICATION_DEAUTHORIZED");
    /// let time = event.timestamp.expect("a time");
    /// assert_eq!(time.to_string(), "2024-10-18T14:42:53.000+00:00");
    /// let typed = ApplicationDeauthorized::from_webhook_event(&event)
    ///     .expect("a deauthorization")
    ///     .expect("its expected shape");
    /// assert_eq!(typed.user.id.get(), 80351110224678912);
    /// ```
    #[must_use]
    pub fn from_envelope(envelope: &RawValue) -> Option<Self> {
        let event = envelope.get("event")?;
        let sent_at = event
            .get("timestamp")
            .and_then(RawValue::as_str)
            .unwrap_or_default();
        Some(Self {
            application_id: envelope.get("application_id")?.as_str()?.parse().ok()?,
            kind: ApplicationWebhookEventType::from_value(event.get("type")?.as_str()?),
            timestamp: event_time(sent_at),
            data: event.get("data").filter(|data| !data.is_null()).cloned(),
            sent_at: sent_at.to_owned(),
        })
    }

    /// The key that recognizes a retry of this event: its type, timestamp
    /// and main entity.
    fn dedup_key(&self) -> String {
        let field = |path: &[&str]| -> String {
            let mut value = self.data.as_ref();
            for key in path {
                value = value.and_then(|value| value.get(key));
            }
            match value {
                Some(RawValue::String(text)) => text.to_string(),
                Some(RawValue::Int(number)) => number.to_string(),
                _ => String::new(),
            }
        };
        // Entitlements and messages have an ID; an authorization is told
        // apart by who authorized, where and how.
        let entity = match field(&["id"]) {
            id if !id.is_empty() => id,
            _ => format!(
                "{}/{}/{}",
                field(&["user", "id"]),
                field(&["guild", "id"]),
                field(&["integration_type"])
            ),
        };
        format!("{}|{}|{}", self.kind.value(), self.sent_at, entity)
    }

    /// The data, or `null` when there is none.
    fn data_or_null(&self) -> RawValue {
        self.data.clone().unwrap_or_default()
    }

    /// The field `key` of the data, or `null` when it is missing.
    fn field(&self, key: &str) -> RawValue {
        self.data
            .as_ref()
            .and_then(|data| data.get(key))
            .cloned()
            .unwrap_or_default()
    }

    /// `read`, the data (or its field `key`) read as a model type, with an
    /// error that names the event and the field.
    fn shaped<T>(&self, key: Option<&str>, read: std::result::Result<T, RawError>) -> Result<T> {
        read.map_err(|error| {
            let what = key.map_or_else(String::new, |key| format!("the `{key}` field of "));
            Error::internal(format!(
                "{what}the {} webhook event does not have the expected shape: {error}",
                self.kind.value()
            ))
        })
    }
}

/// An event type a [`WebhookEvents`] handler can take as its parameter.
///
/// Implemented for [`WebhookEvent`] (every event) and the typed events of
/// this module.
pub trait FromWebhookEvent: Sized + Send + 'static {
    /// Reads the typed event: `None` when `event` is of another type,
    /// `Some(Err(..))` when it is of this type but its data has an
    /// unexpected shape.
    fn from_webhook_event(event: &WebhookEvent) -> Option<Result<Self>>;
}

impl FromWebhookEvent for WebhookEvent {
    fn from_webhook_event(event: &WebhookEvent) -> Option<Result<Self>> {
        Some(Ok(event.clone()))
    }
}

/// The app was authorized by a user, to a server or to their account
/// (`APPLICATION_AUTHORIZED`).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ApplicationAuthorized {
    /// The user who authorized the app.
    pub user: User,
    /// The OAuth2 scopes the user granted, such as
    /// [`ApplicationsCommands`](OAuth2Scope::ApplicationsCommands).
    pub scopes: Vec<OAuth2Scope>,
    /// Where the app was installed: to a server (guild install) or to the
    /// user's account (user install); `None` if Discord did not say.
    pub integration_type: Option<ApplicationIntegrationType>,
    /// The server the app was added to, for a guild install.
    pub guild_id: Option<GuildId>,
    /// The server the app was added to, for a guild install. `None` also when
    /// RDA could not read what Discord sent: the server's ID is in
    /// [`guild_id`](Self::guild_id) and the object in the
    /// [`WebhookEvent`]'s [`data`](WebhookEvent::data).
    pub guild: Option<Guild>,
    /// When it happened (see [`WebhookEvent::timestamp`]).
    pub timestamp: Option<Timestamp>,
}

// discord: developers/events/webhook-events.mdx, "Application Authorized
// Structure": integration_type?, user, scopes, guild? (for guild installs).
impl FromWebhookEvent for ApplicationAuthorized {
    fn from_webhook_event(event: &WebhookEvent) -> Option<Result<Self>> {
        (event.kind == ApplicationWebhookEventType::ApplicationAuthorized).then(|| {
            let guild = event
                .data
                .as_ref()
                .and_then(|data| data.get("guild"))
                .filter(|guild| !guild.is_null());
            Ok(Self {
                user: event.shaped(Some("user"), event.field("user").into_typed())?,
                scopes: event
                    .shaped::<Option<Vec<OAuth2Scope>>>(
                        Some("scopes"),
                        event.field("scopes").into_typed(),
                    )?
                    .unwrap_or_default(),
                integration_type: event.shaped(
                    Some("integration_type"),
                    event.field("integration_type").into_typed(),
                )?,
                guild_id: guild.and_then(|guild| guild.get("id")?.as_str()?.parse().ok()),
                // An extra: one RDA cannot read does not cost the event.
                guild: guild.and_then(|guild| guild.to_typed().ok()),
                timestamp: event.timestamp,
            })
        })
    }
}

/// The app was deauthorized by a user (`APPLICATION_DEAUTHORIZED`): the
/// user removed it, or its OAuth2 tokens for the user were revoked.
///
/// A good place to delete what the app stores about the user.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ApplicationDeauthorized {
    /// The user who deauthorized the app.
    pub user: User,
    /// When it happened (see [`WebhookEvent::timestamp`]).
    pub timestamp: Option<Timestamp>,
}

// discord: developers/events/webhook-events.mdx, "Application
// Deauthorized Structure": user.
impl FromWebhookEvent for ApplicationDeauthorized {
    fn from_webhook_event(event: &WebhookEvent) -> Option<Result<Self>> {
        (event.kind == ApplicationWebhookEventType::ApplicationDeauthorized).then(|| {
            Ok(Self {
                user: event.shaped(Some("user"), event.field("user").into_typed())?,
                timestamp: event.timestamp,
            })
        })
    }
}

macro_rules! entitlement_events {
    ($($(#[$doc:meta])* $name:ident;)*) => {$(
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq)]
        #[non_exhaustive]
        pub struct $name {
            /// The entitlement.
            pub entitlement: Entitlement,
            /// When it happened (see [`WebhookEvent::timestamp`]).
            pub timestamp: Option<Timestamp>,
        }

        // discord: developers/events/webhook-events.mdx, "Entitlement
        // Create/Update/Delete Structure": the data is an entitlement.
        impl FromWebhookEvent for $name {
            fn from_webhook_event(event: &WebhookEvent) -> Option<Result<Self>> {
                (event.kind == ApplicationWebhookEventType::$name).then(|| {
                    Ok(Self {
                        entitlement: event.shaped(None, event.data_or_null().into_typed())?,
                        timestamp: event.timestamp,
                    })
                })
            }
        }
    )*};
}

entitlement_events! {
    /// A user or guild was granted one of the app's SKUs, by buying it or
    /// otherwise (`ENTITLEMENT_CREATE`).
    EntitlementCreate;
    /// An entitlement changed (`ENTITLEMENT_UPDATE`). For a subscription,
    /// that happens when it ends, not when it renews.
    EntitlementUpdate;
    /// An entitlement was deleted (`ENTITLEMENT_DELETE`).
    EntitlementDelete;
}

/// A message of a game that uses the Discord Social SDK: one of a lobby, or
/// a direct message while a player has the game open.
///
/// Holds what all of them share. The other fields of a direct message,
/// such as its attachments, are in the [`WebhookEvent`]'s
/// [`data`](WebhookEvent::data); take that event next to the typed one.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct GameMessage {
    /// The message's ID.
    pub id: MessageId,
    /// Who wrote it.
    pub author: User,
    /// The text.
    pub content: String,
    /// The channel it was sent in: a lobby's linked channel or the DM.
    /// `None` when Discord does not name it, as in a direct message
    /// between two provisional accounts, which exists only in the game.
    pub channel_id: Option<ChannelId>,
    /// The lobby, for a lobby message.
    pub lobby_id: Option<LobbyId>,
    /// The application the message was sent with, if Discord names it.
    pub application_id: Option<ApplicationId>,
    /// The message flags; empty when Discord left them out.
    pub flags: MessageFlags,
    /// The key-value pairs the game attached to a lobby message.
    pub metadata: Option<BTreeMap<Str, Str>>,
    /// The kind of message; `None` when Discord left it out, as its own
    /// examples of direct messages do.
    pub kind: Option<MessageType>,
    /// The user a direct message was sent to, if Discord names them.
    pub recipient_id: Option<UserId>,
    /// The users of the direct message channel, as Discord sends them with
    /// the message; empty for a lobby message and when it sends none.
    pub recipients: Vec<User>,
    /// When the message was sent, if Discord says so (direct messages); not
    /// when the event happened, which is the event's own time.
    pub sent_at: Option<Timestamp>,
    /// When the message was last edited; `None` when it never was, or
    /// Discord does not say.
    pub edited_at: Option<Timestamp>,
}

impl GameMessage {
    // discord: developers/events/webhook-events.mdx, "Social SDK Message
    // Objects". The examples leave out fields the tables call required
    // (`type`, `flags`), so only what a message cannot be without is.
    fn read(event: &WebhookEvent) -> Result<Self> {
        fn field<T: rda_model::json::DeserializeOwned>(
            event: &WebhookEvent,
            key: &str,
        ) -> Result<T> {
            event.shaped(Some(key), event.field(key).into_typed())
        }
        // discord: developers/events/webhook-events.mdx, "Message Object" and
        // "SDK DM Message Object": `channel` is a "Channel object with
        // recipient information".
        fn recipients(event: &WebhookEvent) -> Vec<User> {
            let channel = event.data.as_ref().and_then(|data| data.get("channel"));
            match channel.and_then(|channel| channel.get("recipients")) {
                Some(RawValue::Array(users)) => users
                    .iter()
                    .filter_map(|user| user.clone().into_typed().ok())
                    .collect(),
                _ => Vec::new(),
            }
        }
        fn message_time(event: &WebhookEvent, key: &str) -> Option<Timestamp> {
            event.data.as_ref()?.get(key)?.as_str().and_then(event_time)
        }
        Ok(Self {
            id: field(event, "id")?,
            author: field(event, "author")?,
            content: field::<Option<String>>(event, "content")?.unwrap_or_default(),
            channel_id: field(event, "channel_id")?,
            lobby_id: field(event, "lobby_id")?,
            application_id: field(event, "application_id")?,
            flags: field::<Option<MessageFlags>>(event, "flags")?.unwrap_or_default(),
            // Only extras: one in an unexpected shape does not cost the
            // message.
            metadata: event.field("metadata").into_typed().ok().flatten(),
            kind: event.field("type").into_typed().ok(),
            recipient_id: event.field("recipient_id").into_typed().ok(),
            recipients: recipients(event),
            sent_at: message_time(event, "timestamp"),
            edited_at: message_time(event, "edited_timestamp"),
        })
    }
}

macro_rules! game_message_events {
    ($($(#[$doc:meta])* $name:ident;)*) => {$(
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq)]
        #[non_exhaustive]
        pub struct $name {
            /// The message.
            pub message: GameMessage,
            /// When it happened (see [`WebhookEvent::timestamp`]).
            pub timestamp: Option<Timestamp>,
        }

        impl FromWebhookEvent for $name {
            fn from_webhook_event(event: &WebhookEvent) -> Option<Result<Self>> {
                (event.kind == ApplicationWebhookEventType::$name).then(|| {
                    Ok(Self {
                        message: GameMessage::read(event)?,
                        timestamp: event.timestamp,
                    })
                })
            }
        }
    )*};
}

game_message_events! {
    /// A message was sent in a lobby of the app (`LOBBY_MESSAGE_CREATE`).
    LobbyMessageCreate;
    /// A message in a lobby of the app was edited (`LOBBY_MESSAGE_UPDATE`).
    LobbyMessageUpdate;
    /// A direct message was sent while a player had the game open
    /// (`GAME_DIRECT_MESSAGE_CREATE`).
    GameDirectMessageCreate;
    /// Such a direct message was edited (`GAME_DIRECT_MESSAGE_UPDATE`).
    GameDirectMessageUpdate;
    /// Such a direct message was deleted (`GAME_DIRECT_MESSAGE_DELETE`);
    /// Discord sends the message as it was.
    GameDirectMessageDelete;
}

/// A message in a lobby of the app was deleted (`LOBBY_MESSAGE_DELETE`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LobbyMessageDelete {
    /// The deleted message's ID.
    pub id: MessageId,
    /// The lobby it was in.
    pub lobby_id: LobbyId,
    /// When it happened (see [`WebhookEvent::timestamp`]).
    pub timestamp: Option<Timestamp>,
}

// discord: developers/events/webhook-events.mdx, "Lobby Message Delete
// Structure": id, lobby_id.
impl FromWebhookEvent for LobbyMessageDelete {
    fn from_webhook_event(event: &WebhookEvent) -> Option<Result<Self>> {
        (event.kind == ApplicationWebhookEventType::LobbyMessageDelete).then(|| {
            Ok(Self {
                id: event.shaped(Some("id"), event.field("id").into_typed())?,
                lobby_id: event.shaped(Some("lobby_id"), event.field("lobby_id").into_typed())?,
                timestamp: event.timestamp,
            })
        })
    }
}

/// The time of an event as Discord writes it: without an offset, meaning UTC.
// discord: developers/events/webhook-events.mdx, "Event Body Object" (the
// examples have no offset; developers/reference.mdx, "ISO8601 Date/Time", has
// one everywhere else).
fn event_time(text: &str) -> Option<Timestamp> {
    Timestamp::parse(text)
        .or_else(|_| Timestamp::parse(&format!("{text}Z")))
        .ok()
}

/// A registered handler, taking every event and running only for its type.
type Handler = Arc<dyn Fn(&WebhookEvent) -> Option<BoxFuture<'static, Result>> + Send + Sync>;

/// What happens to an error a handler returns (or a panic).
type ErrorHandler = Arc<dyn Fn(WebhookEventErrorCtx) -> BoxFuture<'static, Result> + Send + Sync>;

/// An error of a webhook event handler, for [`WebhookEvents::on_error`].
#[derive(Debug)]
pub struct WebhookEventErrorCtx {
    error: Error,
    event: ApplicationWebhookEventType,
}

impl WebhookEventErrorCtx {
    /// The error.
    pub fn error(&self) -> &Error {
        &self.error
    }

    /// The type of the event; its `value()` is Discord's name for it.
    pub fn event(&self) -> &ApplicationWebhookEventType {
        &self.event
    }

    /// Hands the error on: it is logged, as without a handler.
    ///
    /// # Errors
    ///
    /// Always: the error itself.
    pub fn propagate(self) -> Result {
        Err(self.error)
    }

    /// The error, to keep or to hand on with more context.
    pub fn into_error(self) -> Error {
        self.error
    }
}

/// Receives webhook events and runs their handlers. See the
/// [module docs](self) for the setup and what happens to each request.
#[must_use]
pub struct WebhookEvents {
    key: PublicKey,
    path: String,
    health_path: Option<String>,
    clock: Option<Arc<dyn Clock>>,
    window: Option<Duration>,
    handlers: Vec<Handler>,
    on_error: Option<ErrorHandler>,
    /// The entitlement streams fed by these events, which an `HttpBot`
    /// gives its REST client.
    #[cfg(feature = "framework")]
    entitlement_streams: Vec<crate::monetization::EntitlementEvents>,
}

impl fmt::Debug for WebhookEvents {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebhookEvents")
            .field("handlers", &self.handlers.len())
            .finish_non_exhaustive()
    }
}

impl WebhookEvents {
    /// A receiver for events signed with `key`, the app's public key from
    /// the Developer Portal's *General Information* page.
    pub fn new(key: PublicKey) -> Self {
        Self {
            key,
            path: "/".to_owned(),
            health_path: None,
            clock: None,
            window: None,
            handlers: Vec::new(),
            on_error: None,
            #[cfg(feature = "framework")]
            entitlement_streams: Vec::new(),
        }
    }

    /// Runs `handler` for every event of the type it takes: a typed event
    /// such as [`ApplicationAuthorized`], or [`WebhookEvent`] for every
    /// event. Several handlers may take the same type; each runs in a task
    /// of its own.
    ///
    /// An event of the handler's type whose data has an unexpected shape
    /// goes to the [error handler](Self::on_error) instead.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::webhook_events::{EntitlementCreate, WebhookEvent, WebhookEvents};
    ///
    /// # fn setup(key: rda::crypto::PublicKey) -> WebhookEvents {
    /// WebhookEvents::new(key)
    ///     .on(|event: EntitlementCreate| async move {
    ///         tracing::info!(sku = event.entitlement.sku_id.get(), "granted");
    ///         Ok(())
    ///     })
    ///     .on(|event: WebhookEvent| async move {
    ///         tracing::debug!(kind = event.kind.value(), "webhook event");
    ///         Ok(())
    ///     })
    /// # }
    /// ```
    pub fn on<E, F, Fut>(mut self, handler: F) -> Self
    where
        E: FromWebhookEvent,
        F: Fn(E) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result> + Send + 'static,
    {
        let handler = Arc::new(handler);
        self.handlers.push(Arc::new(move |event: &WebhookEvent| {
            let typed = E::from_webhook_event(event)?;
            let handler = Arc::clone(&handler);
            Some(Box::pin(async move { handler(typed?).await }))
        }));
        self
    }

    /// Feeds `events` with the `ENTITLEMENT_CREATE`, `_UPDATE` and
    /// `_DELETE` webhook events. Give the same stream (a clone) to the
    /// gateway client with `ClientBuilder::entitlement_events` so a change
    /// reported both ways reaches its handlers once.
    ///
    /// The stream needs a REST client for the events it delivers. Served
    /// by an `HttpBot` (`HttpBotBuilder::webhook_events`), or next to a
    /// gateway client sharing the stream, it gets the bot's client by
    /// itself; served alone, give it one with
    /// [`EntitlementEvents::http`](crate::monetization::EntitlementEvents::http).
    /// Errors of the stream's handlers go to the [error handler](Self::on_error).
    #[cfg(feature = "framework")]
    pub fn entitlement_events(mut self, events: crate::monetization::EntitlementEvents) -> Self {
        use crate::monetization::{EntitlementChange, EntitlementSource};
        self.entitlement_streams.push(events.clone());
        let deliver = move |change: EntitlementChange, entitlement: Entitlement| {
            let events = events.clone();
            async move {
                events
                    .deliver(change, entitlement, EntitlementSource::Webhook)
                    .await
                    .map(drop)
            }
        };
        let (update, delete) = (deliver.clone(), deliver.clone());
        self.on(move |event: EntitlementCreate| {
            deliver(EntitlementChange::Created, event.entitlement)
        })
        .on(move |event: EntitlementUpdate| update(EntitlementChange::Updated, event.entitlement))
        .on(move |event: EntitlementDelete| delete(EntitlementChange::Deleted, event.entitlement))
    }

    /// Handles the errors handlers return, the panics of handlers, and
    /// events whose data has an unexpected shape. An error is dealt with when
    /// `handler` returns `Ok`; one that it returns, such as with
    /// [`propagate`](WebhookEventErrorCtx::propagate), is logged at the error
    /// level, as every error is without a handler. A second call replaces the
    /// handler.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::webhook_events::{WebhookEventErrorCtx, WebhookEvents};
    ///
    /// # fn setup(key: rda::crypto::PublicKey) -> WebhookEvents {
    /// WebhookEvents::new(key).on_error(async |failed: WebhookEventErrorCtx| {
    ///     eprintln!("{} failed: {}", failed.event().value(), failed.error());
    ///     Ok(())
    /// })
    /// # }
    /// ```
    pub fn on_error<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(WebhookEventErrorCtx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result> + Send + 'static,
    {
        self.on_error = Some(Arc::new(move |failed| Box::pin(handler(failed))));
        self
    }

    /// Judges timestamps and timeouts by `clock` instead of the system
    /// clock; for tests.
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = Some(clock);
        self
    }

    /// Sets how far the signed timestamp may be from the local clock, in
    /// either direction. Default 15 seconds; a wider window tolerates a
    /// badly synchronised clock but lets captured requests be replayed for
    /// longer. Event keys are remembered for at least twice this window
    /// (and at least [`DEDUP_WINDOW`]), so a replayed request that still
    /// verifies is never delivered twice. A window over five minutes is
    /// cut to five minutes.
    pub fn timestamp_window(mut self, window: Duration) -> Self {
        self.window = Some(window.min(MAX_TIMESTAMP_WINDOW));
        self
    }

    /// Sets the path [`serve`](Self::serve) answers on, such as
    /// `/discord/events`: the path of the Webhook Events URL set in the
    /// Developer Portal. Default `/`. Requests to other paths get `404`.
    ///
    /// It must start with `/`: serving anything else is an error.
    pub fn path(mut self, path: impl Into<String>) -> Self {
        self.path = path.into();
        self
    }

    /// Answers `GET` (and `HEAD`) requests to `path`, such as `/healthz`,
    /// with `200`, for a load balancer or a container platform that asks
    /// whether the server is there. Default: none, and every `GET` is
    /// refused.
    ///
    /// The answer says that the server accepts requests, nothing about
    /// Discord. It is given without a signature, so let only the checker
    /// reach the path. It may be the same as the
    /// [events path](Self::path), whose requests are
    /// `POST`.
    ///
    /// It must start with `/`: serving anything else is an error.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn setup(key: rda::crypto::PublicKey) {
    /// use rda::webhook_events::WebhookEvents;
    ///
    /// let events = WebhookEvents::new(key)
    ///     .path("/discord/events")
    ///     .health_path("/healthz");
    /// # let _ = events;
    /// # }
    /// ```
    pub fn health_path(mut self, path: impl Into<String>) -> Self {
        self.health_path = Some(path.into());
        self
    }

    /// Serves the events on `address`, at the [path](Self::path), until
    /// `shutdown` resolves. Then it stops accepting connections, closes
    /// the idle ones, lets requests in flight get their answer (for up to
    /// five seconds) and waits up to ten seconds for running handlers.
    ///
    /// Pass [`rda::shutdown_signal()`](crate::shutdown_signal) to stop on
    /// Ctrl-C and `SIGTERM`. Under `rda dev`, which sets
    /// `RDA_STOP_ON_STDIN_EOF`, it also stops when the tool restarts it.
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when `address` cannot be bound, or when the
    /// [path](Self::path) or the [health path](Self::health_path) does not
    /// start with `/`.
    pub async fn serve(
        self,
        address: impl Into<SocketAddr>,
        shutdown: impl Future<Output = ()>,
    ) -> Result {
        let address = address.into();
        let listener = std::net::TcpListener::bind(address).map_err(|error| {
            Error::internal(format!(
                "the webhook event server could not listen on {address}: {error}; choose a \
                 free port or another address"
            ))
        })?;
        self.serve_listener(listener, shutdown).await
    }

    /// [`serve`](Self::serve) on a listener bound already, for example to
    /// port 0 to let the system choose one.
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when the listener cannot be used, or when the
    /// [path](Self::path) or the [health path](Self::health_path) does not
    /// start with `/`.
    pub async fn serve_listener(
        self,
        listener: std::net::TcpListener,
        shutdown: impl Future<Output = ()>,
    ) -> Result {
        let problems = self.path_problems();
        if !problems.is_empty() {
            return Err(Error::internal(problems.join("; ")));
        }
        let clock = self.clock_or_default();
        let tracker = TaskTracker::new();
        let mut routes = Routes::default();
        self.add_to(&mut routes, tracker.clone());
        crate::server::serve_until(listener, routes, clock, tracker, shutdown)
            .await
            .map_err(|error| Error::internal(format!("serving webhook events failed: {error}")))
    }

    /// Turns the receiver into a [`WebhookEventHandler`] that answers
    /// requests from an HTTP server of your choice instead of the built-in
    /// one, such as the web framework your application uses already.
    ///
    /// The [path](Self::path) and the [health path](Self::health_path) are
    /// not used: route only the requests of the Webhook Events URL to it.
    /// Call it inside the tokio runtime, where the event handlers run.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::webhook_events::{ApplicationAuthorized, WebhookEvents};
    ///
    /// # fn setup(key: rda::crypto::PublicKey) {
    /// let handler = WebhookEvents::new(key)
    ///     .on(|event: ApplicationAuthorized| async move {
    ///         tracing::info!(user = event.user.id.get(), "installed");
    ///         Ok(())
    ///     })
    ///     .into_handler();
    /// # let _ = handler;
    /// # }
    /// ```
    #[must_use]
    pub fn into_handler(self) -> WebhookEventHandler {
        let clock = self.clock_or_default();
        let tracker = TaskTracker::new();
        WebhookEventHandler {
            receiver: Arc::new(self.into_receiver(tracker.clone())),
            clock,
            tracker,
        }
    }

    fn clock_or_default(&self) -> Arc<dyn Clock> {
        self.clock
            .clone()
            .unwrap_or_else(|| Arc::new(RealClock::new()))
    }

    /// Gives `http` to the entitlement streams these events feed that have
    /// no REST client yet; one given with
    /// [`EntitlementEvents::http`](crate::monetization::EntitlementEvents::http)
    /// is kept.
    #[cfg(feature = "http-mode")]
    pub(crate) fn provide_http(&self, http: &rda_http::client::Http) {
        for stream in &self.entitlement_streams {
            stream.attach_if_absent(http);
        }
    }

    /// The path set with [`path`](Self::path).
    #[cfg_attr(not(feature = "http-mode"), allow(dead_code))]
    pub(crate) fn configured_path(&self) -> &str {
        &self.path
    }

    /// What is wrong with the paths, one sentence each.
    pub(crate) fn path_problems(&self) -> Vec<String> {
        let health = self
            .health_path
            .as_ref()
            .and_then(|path| path_problem("the health path of the webhook events", path));
        path_problem("the webhook events path", &self.path)
            .into_iter()
            .chain(health)
            .collect()
    }

    /// Adds the endpoint and the health path to what the server answers;
    /// handlers run in tasks of `tracker`.
    pub(crate) fn add_to(mut self, routes: &mut Routes, tracker: TaskTracker) {
        routes.health.extend(self.health_path.take());
        let path = std::mem::take(&mut self.path);
        let endpoint: Arc<dyn Endpoint> = Arc::new(self.into_receiver(tracker));
        routes.endpoints.push((path, endpoint));
    }

    /// The endpoint that answers webhook event requests; handlers run in
    /// tasks of `tracker`.
    fn into_receiver(self, tracker: TaskTracker) -> Receiver {
        let clock = self.clock_or_default();
        let mut verifier = RequestVerifier::new(self.key, Arc::clone(&clock));
        let mut signature_window = Duration::ZERO;
        if let Some(window) = self.window {
            verifier = verifier.timestamp_window(window);
            signature_window = window;
        }
        Receiver {
            verifier,
            refusals: Refusals::default(),
            handlers: self.handlers.into(),
            on_error: self.on_error,
            seen: Mutex::new(Seen::new(signature_window)),
            clock,
            tracker,
        }
    }
}

/// [`WebhookEvents`] that answer requests handed to them by any HTTP
/// server; made by [`WebhookEvents::into_handler`].
///
/// It is cheap to clone: clones share the handlers and the events
/// remembered to recognize repeats. Keep one for the life of the process,
/// not one per request.
///
/// # Examples
///
/// ```no_run
/// use rda::webhook_events::WebhookEventHandler;
///
/// # async fn run(handler: WebhookEventHandler, body: Vec<u8>,
/// #              signature: String, timestamp: String) {
/// // In the HTTP server's request handler, for a `POST`: the headers
/// // `X-Signature-Ed25519` and `X-Signature-Timestamp`, and the raw body.
/// let status: u16 = handler.handle(&signature, &timestamp, &body);
/// // ...answer with this status and an empty body.
///
/// // Before the process exits:
/// handler.shutdown().await;
/// # let _ = status;
/// # }
/// ```
#[derive(Clone)]
pub struct WebhookEventHandler {
    receiver: Arc<Receiver>,
    clock: Arc<dyn Clock>,
    tracker: TaskTracker,
}

impl fmt::Debug for WebhookEventHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebhookEventHandler")
            .field("running", &self.tracker.len())
            .finish_non_exhaustive()
    }
}

impl WebhookEventHandler {
    /// Answers one `POST` request: checks it as the built-in server does,
    /// starts the event's handlers in tasks of their own, and returns the
    /// HTTP status to send back, with an empty body.
    ///
    /// `signature` and `timestamp` are the values of the headers
    /// [`SIGNATURE_HEADER`] and [`TIMESTAMP_HEADER`]; give an empty string
    /// for a header the request does not have. `body` is the body exactly
    /// as received: the signature covers the raw bytes, so a body parsed
    /// and serialized again no longer verifies.
    ///
    /// The status is `204` for a `PING`, an event and a repeated event,
    /// `401` for a wrong signature or timestamp, `400` for a body that is
    /// no webhook event, and `413` for a body over 1 MiB (set that limit in
    /// your server too, before it reads the body). Send it as it is:
    /// Discord checks that wrong signatures are refused, and sends an event
    /// again that was not accepted.
    ///
    /// # Panics
    ///
    /// When an event has a handler and this is called outside a tokio
    /// runtime.
    #[must_use = "the status is the answer to Discord"]
    pub fn handle(&self, signature: &str, timestamp: &str, body: &[u8]) -> u16 {
        if body.len() > MAX_BODY {
            return 413;
        }
        self.receiver
            .receive(signature, timestamp, body)
            .status_code()
    }

    /// The number of event handlers still running.
    #[must_use]
    pub fn running(&self) -> usize {
        self.tracker.len()
    }

    /// Waits up to ten seconds for the running event handlers to finish,
    /// like the built-in server does when it shuts down; call it before the
    /// process exits, once your server takes no more requests. Handlers are
    /// not interrupted: one that is still running afterwards goes on until
    /// the tokio runtime ends, and an event received afterwards still starts
    /// its handlers.
    pub async fn shutdown(&self) {
        if self
            .tracker
            .shutdown(&*self.clock, SHUTDOWN_ALLOWANCE)
            .await
            .is_err()
        {
            tracing::warn!(
                "webhook event handlers were still running {SHUTDOWN_ALLOWANCE:?} after the \
                 shutdown began"
            );
        }
    }
}

/// The events of the last replay window, by key.
struct Seen {
    /// How long a key is remembered: at least [`DEDUP_WINDOW`], and at
    /// least twice the signature window, since a signed timestamp verifies
    /// for the window on either side of it.
    window: Duration,
    expiry: HashMap<String, Mono>,
}

impl Seen {
    /// Remembers keys for `max(DEDUP_WINDOW, 2 × signature_window)`.
    fn new(signature_window: Duration) -> Self {
        Self {
            window: DEDUP_WINDOW.max(signature_window.saturating_mul(2)),
            expiry: HashMap::new(),
        }
    }

    /// Records `key` at `now`; `false` if it was seen within the window.
    fn insert(&mut self, key: String, now: Mono) -> bool {
        // Pruned when the map has grown: cheap, and bounded by the events
        // of one window.
        if self.expiry.len() >= 1024 && self.expiry.len().is_power_of_two() {
            self.expiry.retain(|_, expiry| *expiry > now);
        }
        match self.expiry.get(&key) {
            Some(expiry) if *expiry > now => false,
            _ => {
                self.expiry.insert(key, now.saturating_add(self.window));
                true
            }
        }
    }
}

/// The endpoint behind [`WebhookEvents`].
struct Receiver {
    verifier: RequestVerifier,
    refusals: Refusals,
    handlers: Arc<[Handler]>,
    on_error: Option<ErrorHandler>,
    seen: Mutex<Seen>,
    clock: Arc<dyn Clock>,
    tracker: TaskTracker,
}

impl Receiver {
    /// Answers the request with `body` and these values of the signature
    /// headers.
    fn receive(&self, signature: &str, timestamp: &str, body: &[u8]) -> Response {
        if let Err(error) = self.verifier.verify(signature, timestamp, body) {
            self.refusals
                .refused("webhook event", &error, self.clock.mono());
            return Response::text("401 Unauthorized", "invalid request signature");
        }
        self.refusals.verified();
        let Ok(envelope) = RawValue::from_json(&mut body.to_vec()) else {
            return Response::text("400 Bad Request", "the body is not JSON");
        };
        // discord: developers/events/webhook-events.mdx, "Webhook Types":
        // 0 PING, 1 Event; both are acknowledged with 204 and no body.
        match envelope.get("type").and_then(RawValue::as_i64) {
            Some(0) => return Response::empty("204 No Content"),
            Some(1) => {}
            other => {
                tracing::debug!(kind = ?other, "ignored a webhook of an unknown type");
                return Response::empty("204 No Content");
            }
        }
        let Some(event) = WebhookEvent::from_envelope(&envelope) else {
            return Response::text("400 Bad Request", "the event is malformed");
        };
        let fresh = self
            .seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(event.dedup_key(), self.clock.mono());
        if fresh {
            self.dispatch(&event);
        } else {
            tracing::debug!(
                event = event.kind.value(),
                "ignored a repeated webhook event"
            );
        }
        Response::empty("204 No Content")
    }

    /// Starts each matching handler in a task of its own.
    fn dispatch(&self, event: &WebhookEvent) {
        for handler in self.handlers.iter() {
            let Some(work) = handler(event) else {
                continue;
            };
            let (on_error, kind) = (self.on_error.clone(), event.kind.clone());
            drop(self.tracker.spawn(async move {
                let error = match CatchPanic(work).await {
                    Ok(Ok(())) => return,
                    Ok(Err(error)) => error,
                    Err(panic) => {
                        Error::internal(format!("the handler for {} panicked{panic}", kind.value()))
                    }
                };
                report(on_error, error, kind).await;
            }));
        }
    }
}

/// Gives `error` of a handler of `event` to `on_error`; what it does not deal
/// with is logged.
async fn report(
    on_error: Option<ErrorHandler>,
    mut error: Error,
    event: ApplicationWebhookEventType,
) {
    if let Some(on_error) = on_error {
        let text = error.to_string();
        let failed = WebhookEventErrorCtx {
            error,
            event: event.clone(),
        };
        error = match CatchPanic::call(|| on_error(failed)).await {
            Ok(Ok(())) => return,
            Ok(Err(error)) => error,
            Err(panic) => Error::internal(format!(
                "the `on_error` handler panicked{panic} while it dealt with: {text}"
            )),
        };
    }
    tracing::error!(event = event.value(), %error, "a webhook event handler failed");
}

impl Endpoint for Receiver {
    fn handle(&self, request: Request) -> BoxFuture<'static, Response> {
        let signature = request.header(SIGNATURE_HEADER).unwrap_or_default();
        let timestamp = request.header(TIMESTAMP_HEADER).unwrap_or_default();
        let response = self.receive(signature, timestamp, &request.body);
        Box::pin(std::future::ready(response))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(json: &str) -> WebhookEvent {
        let envelope = RawValue::from_json(&mut json.as_bytes().to_vec()).unwrap();
        WebhookEvent::from_envelope(&envelope).unwrap()
    }

    // discord: developers/events/webhook-events.mdx, the examples of each
    // event type.
    const AUTHORIZED: &str = r#"{"version":1,"application_id":"1234560123453231555","type":1,
        "event":{"type":"APPLICATION_AUTHORIZED","timestamp":"2024-10-18T14:42:53.064834",
        "data":{"integration_type":0,"scopes":["applications.commands","bot"],
        "user":{"id":"80351110224678912","username":"Nelly","discriminator":"0"},
        "guild":{"id":"41771983423143937","name":"Test"}}}}"#;

    const ENTITLEMENT: &str = r#"{"version":1,"application_id":"1234560123453231555","type":1,
        "event":{"type":"ENTITLEMENT_CREATE","timestamp":"2024-10-18T18:41:21.109604",
        "data":{"application_id":"1234560123453231555","consumed":false,"deleted":false,
        "gift_code_flags":0,"id":"1234505980407808808","promotion_id":null,
        "sku_id":"123489045643835123","type":4,"user_id":"111178765189277770"}}}"#;

    #[test]
    fn an_authorization_is_read_with_its_guild() {
        let event = event(AUTHORIZED);
        assert_eq!(event.application_id.get(), 1_234_560_123_453_231_555);
        let typed = ApplicationAuthorized::from_webhook_event(&event)
            .unwrap()
            .unwrap();
        assert_eq!(typed.user.id.get(), 80_351_110_224_678_912);
        assert_eq!(
            typed.scopes,
            [OAuth2Scope::ApplicationsCommands, OAuth2Scope::Bot]
        );
        assert_eq!(
            typed.integration_type,
            Some(ApplicationIntegrationType::GuildInstall)
        );
        assert_eq!(
            typed.guild_id.map(|id| id.get()),
            Some(41_771_983_423_143_937)
        );
        assert_eq!(typed.timestamp, event.timestamp);
        let time = event.timestamp.map(|time| time.to_string());
        assert!(time.is_some_and(|time| time.starts_with("2024-10-18T")));
        assert!(ApplicationDeauthorized::from_webhook_event(&event).is_none());
        assert!(EntitlementCreate::from_webhook_event(&event).is_none());
    }

    #[test]
    fn an_entitlement_event_carries_the_entitlement() {
        let event = event(ENTITLEMENT);
        let typed = EntitlementCreate::from_webhook_event(&event)
            .unwrap()
            .unwrap();
        assert_eq!(typed.entitlement.sku_id.get(), 123_489_045_643_835_123);
        assert!(!typed.entitlement.deleted);
        assert!(EntitlementDelete::from_webhook_event(&event).is_none());
    }

    #[test]
    fn game_messages_are_read_with_the_fields_discord_sends() {
        let lobby = event(
            r#"{"application_id":"1","type":1,"event":{"type":"LOBBY_MESSAGE_CREATE",
            "timestamp":"t","data":{"id":"5","type":0,"content":"welcome!","lobby_id":"6",
            "channel_id":"7","flags":65536,"metadata":{"team":"red"},
            "author":{"id":"8","username":"Nelly","discriminator":"0"}}}}"#,
        );
        let message = LobbyMessageCreate::from_webhook_event(&lobby)
            .unwrap()
            .unwrap()
            .message;
        assert_eq!(message.content, "welcome!");
        assert_eq!(message.kind, Some(MessageType::Default));
        assert_eq!((message.sent_at, message.edited_at), (None, None));
        // Text that is no time.
        assert_eq!(lobby.timestamp, None);
        assert_eq!(message.lobby_id.map(LobbyId::get), Some(6));
        assert_eq!(message.channel_id.map(ChannelId::get), Some(7));
        assert_eq!(message.flags.bits(), 65536);
        let metadata = message.metadata.as_ref().unwrap();
        assert_eq!(metadata.get("team").map(|team| &**team), Some("red"));
        assert!(LobbyMessageUpdate::from_webhook_event(&lobby).is_none());

        // Discord's own example of an edit has no flags and no type.
        let edited = event(
            r#"{"application_id":"1","type":1,"event":{"type":"GAME_DIRECT_MESSAGE_UPDATE",
            "timestamp":"2025-08-05T20:39:19.587872",
            "data":{"id":"5","content":"almost ready to queue?",
            "timestamp":"2025-08-05T20:38:43.660000+00:00",
            "edited_timestamp":"2025-08-05T20:39:19.557970+00:00",
            "channel_id":"7","recipient_id":"7",
            "channel":{"id":"7","type":1,"recipients":[
                {"id":"9","username":"mason","discriminator":"0"}]},
            "author":{"id":"8","username":"Nelly","discriminator":"0"}}}}"#,
        );
        let edited = GameDirectMessageUpdate::from_webhook_event(&edited)
            .unwrap()
            .unwrap();
        assert_eq!(edited.message.flags, MessageFlags::empty());
        assert_eq!(edited.message.lobby_id, None);
        assert_eq!(edited.message.kind, None);
        assert_eq!(edited.message.recipient_id.map(UserId::get), Some(7));
        assert_eq!(edited.message.recipients[0].username, "mason");
        let time = |time: Option<Timestamp>| time.map(|time| time.to_string());
        assert_eq!(
            time(edited.message.sent_at).as_deref(),
            Some("2025-08-05T20:38:43.660+00:00")
        );
        assert_eq!(
            time(edited.message.edited_at).as_deref(),
            Some("2025-08-05T20:39:19.557+00:00")
        );
        // The time of the event has no offset; it is UTC.
        assert_eq!(
            time(edited.timestamp).as_deref(),
            Some("2025-08-05T20:39:19.587+00:00")
        );

        let deleted = event(
            r#"{"application_id":"1","type":1,"event":{"type":"LOBBY_MESSAGE_DELETE",
            "timestamp":"t","data":{"id":"5","lobby_id":"6"}}}"#,
        );
        let deleted = LobbyMessageDelete::from_webhook_event(&deleted)
            .unwrap()
            .unwrap();
        assert_eq!((deleted.id.get(), deleted.lobby_id.get()), (5, 6));
    }

    #[test]
    fn a_malformed_event_of_a_type_is_an_error() {
        let event = event(
            r#"{"application_id":"1","type":1,"event":{"type":"APPLICATION_DEAUTHORIZED",
            "timestamp":"t","data":{"user":"nobody"}}}"#,
        );
        let error = ApplicationDeauthorized::from_webhook_event(&event)
            .unwrap()
            .unwrap_err();
        assert!(error.to_string().contains("`user`"), "{error}");
    }

    #[test]
    fn retries_have_the_same_key_and_other_events_another() {
        let first = event(ENTITLEMENT);
        assert_eq!(first.dedup_key(), event(ENTITLEMENT).dedup_key());
        assert!(first.dedup_key().ends_with("|1234505980407808808"));
        let authorized = event(AUTHORIZED);
        assert!(
            authorized
                .dedup_key()
                .ends_with("|80351110224678912/41771983423143937/0"),
            "{}",
            authorized.dedup_key()
        );
        let mut seen = Seen::new(Duration::ZERO);
        let now = Mono::from_nanos(0);
        assert!(seen.insert(first.dedup_key(), now));
        assert!(!seen.insert(first.dedup_key(), now.saturating_add(DEDUP_WINDOW / 2)));
        assert!(seen.insert(first.dedup_key(), now.saturating_add(DEDUP_WINDOW)));
    }

    #[test]
    fn a_wide_signature_window_widens_the_replay_window() {
        let key = event(ENTITLEMENT).dedup_key();
        // A 10 minute signature window lets a request verify for 20
        // minutes, longer than the default 15.
        let mut seen = Seen::new(Duration::from_secs(10 * 60));
        let now = Mono::from_nanos(0);
        assert!(seen.insert(key.clone(), now));
        let replay = now.saturating_add(Duration::from_secs(19 * 60));
        assert!(!seen.insert(key.clone(), replay));
        assert!(seen.insert(key, now.saturating_add(Duration::from_secs(41 * 60))));
    }
}
