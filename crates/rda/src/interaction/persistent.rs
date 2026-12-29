//! Persistent Views: Views whose components keep working after a restart.
//!
//! An in-memory [`View`] lives in the process that opened it. A
//! [`PersistentView`] is a [`View`] that keeps its whole state in the
//! message instead: every component's custom ID carries the View's type, the
//! action and the serialized state, signed by the bot with an expiry. A
//! click after a restart (or on another process of the same bot) finds the
//! View's type by its tag, checks the signature, rebuilds the state from
//! the ID and runs the action. State too large for Discord's 100-character
//! custom IDs is kept in the [`Store`]'s key-value role, and the ID carries
//! only the record's key.
//!
//! A persistent View needs:
//!
//! - a [`CustomIdSigner`] on the client
//!   ([`ClientBuilder::views_secret_from_env`](crate::client::ClientBuilder::views_secret_from_env)
//!   makes one from an environment variable,
//!   [`ClientBuilder::custom_id_signer`](crate::client::ClientBuilder::custom_id_signer)
//!   takes one you built): keep its key secret and the same across
//!   restarts, or every open View stops working;
//! - its type registered with
//!   [`ClientBuilder::view`](crate::client::ClientBuilder::view) (or
//!   [`Router::view`]), so clicks find it;
//! - a [`Store`] on the client if a state can grow past the custom ID
//!   budget (about 50 bytes of JSON) or the type sets
//!   [`STATE_IN_KV`](PersistentView::STATE_IN_KV).
//!
//! ```no_run
//! use std::sync::Arc;
//! use rda::prelude::*;
//! use rda::crypto::{CustomIdSigner, SigningKey};
//!
//! #[derive(serde::Serialize, serde::Deserialize)]
//! struct Counter {
//!     count: i64,
//! }
//!
//! #[view(persistent, name = "counter")]
//! impl Counter {
//!     fn render(&self, ui: &mut Ui<Self>) {
//!         ui.content(format!("Count: **{}**", self.count));
//!         ui.button("+1", Self::inc).button("-1", Self::dec);
//!     }
//!
//!     #[action]
//!     async fn inc(&mut self, _ctx: ComponentCtx) -> Result {
//!         self.count += 1;
//!         Ok(())
//!     }
//!
//!     #[action]
//!     async fn dec(&mut self, _ctx: ComponentCtx) -> Result {
//!         self.count -= 1;
//!         Ok(())
//!     }
//! }
//!
//! /// A counter that survives restarts
//! #[command]
//! async fn counter(ctx: Ctx) -> Result {
//!     ctx.reply_persistent_view(Counter { count: 0 }).await?;
//!     Ok(())
//! }
//!
//! # fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
//! let secret = std::env::var("VIEW_SIGNING_SECRET")?;
//! let clock: Arc<dyn rda::time::Clock> = Arc::new(rda::time::RealClock::new());
//! let signer = CustomIdSigner::new(SigningKey::new('A', secret.as_bytes())?, clock);
//! let client = Client::builder(rda_model::secret::Token::from_env()?)
//!     .commands(counter)
//!     .view::<Counter>()
//!     .custom_id_signer(signer)
//!     .build()?;
//! # let _ = client;
//! # Ok(())
//! # }
//! ```
//!
//! # Expiry
//!
//! Every render signs its IDs with an expiry [`ttl`](PersistentView::ttl)
//! from now (default [`DEFAULT_PERSISTENT_VIEW_TTL`]); a click renders
//! again, so the time restarts with every click. A click after the expiry
//! runs nothing and gets an ephemeral "This menu expired." (key
//! `rda-view-expired`); a custom ID that does not verify, because it was
//! altered or its key was retired, gets "This button is no longer valid."
//! (`rda-component-invalid`). See [`texts`] to translate both.
//!
//! # Concurrency
//!
//! The clicks of one person on a message run one at a time in a process, as
//! those on a View in memory (see [`View::on_action`]). On a View that
//! [anyone](ReplyPersistentView::anyone) may click, people do not hold each
//! other up, also while one of them fills in a form. What happens to the
//! state then depends on where it is kept:
//!
//! - **In the custom ID**, it is the state the clicked message showed. A
//!   click that raced another one on the same message works on the older
//!   state, and the last one to end wins.
//! - **In the store**, no change is lost: actions still take turns, except
//!   that nobody waits for an action that itself waits for somebody (a form
//!   from `ctx.modal`, `ctx.confirm(..)`). When the state changed
//!   meanwhile, there or in another process, the action that ends later does
//!   not save its change, and its user is asked to try again (key
//!   `rda-view-changed`). Set
//!   [`STATE_IN_KV`](PersistentView::STATE_IN_KV) for a state that several
//!   people change.
//!
//! An action that leaves the state as it was, such as one that opens a
//! ticket, is not affected: the message keeps what it shows by then.
//!
//! # Changing a View type
//!
//! The type tag in the custom IDs is a digest of
//! [`NAME`](PersistentView::NAME) and [`VERSION`](PersistentView::VERSION).
//! Keep new fields `#[serde(default)]` to stay compatible; for a change
//! old states cannot be read as, raise `VERSION`: clicks on the old
//! messages then get the expired note.
//!
//! The custom IDs also carry each action's [`ViewAction`] text (with
//! `#[view]`, the method's name). Renaming or removing an action makes
//! the buttons of old messages that name it answer "This button is no
//! longer valid."; the other buttons keep working.

use std::collections::HashMap;
use std::fmt;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend};
use rda_http::builders::Reply;
use rda_model::id::{ApplicationId, ChannelId, GuildId, MessageId, UserId};
use rda_model::json::{DeserializeOwned, Serialize};
use rda_model::message::Message;
use rda_rt::crypto::{CustomIdSigner, SignError, SignedIdError};
use rda_store::Expect;

use super::IncomingInteraction;
use super::component::ComponentCtx;
use super::ctx::{Ctx, States};
use super::reply::ReplyHandle;
use super::router::Router;
use super::view::{Ui, View, ViewAction};
use super::view_click::{Clicked, OpenForm, Turn, Turns, ViewClick};
use crate::base64url::{decode, encode};
use crate::error::{Error, Result};
use crate::ext::{AsHttp, edit_message, outgoing_of};
use crate::jobs::{JobCtx, JobHandler, JobOptions, Jobs};
use crate::setup::Prefix;
use crate::store::Store;
use crate::texts::{self, Translator};

/// The prefix of the custom IDs of persistent View components.
pub const PERSISTENT_VIEW_PREFIX: &str = "P:";

/// How long a persistent View's components stay valid after its last
/// render, unless [`PersistentView::ttl`] says otherwise: 30 days.
pub const DEFAULT_PERSISTENT_VIEW_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// How much longer than its custom IDs a state record is kept, so that a
/// small clock difference between the bot and the store never loses a
/// record whose IDs are still valid.
const RECORD_GRACE: Duration = Duration::from_secs(60 * 60);

/// Characters of the type tag: 24 bits.
const TAG_LEN: usize = 4;

/// Characters of an encoded user ID or record ID (64 bits).
const ID_LEN: usize = 11;

const EXPIRED: &str = "This menu expired.";
const INVALID: &str = "This button is no longer valid.";
const NOT_YOURS: &str = "This menu isn't yours.";
const CHANGED: &str = "This menu changed in the meantime. Please try again.";

/// A [`View`] whose state lives in its message, so that it keeps working
/// after a restart. See the [module docs](self).
///
/// The View's [`render`](View::render) and [`on_action`](View::on_action)
/// are the same as for an in-memory View; this trait adds what the
/// custom IDs need. An error from `on_action` goes to the router's error
/// handlers as a handler's would, and the message keeps its old render.
///
/// The state is the type itself, serialized with serde; keep it small.
/// Action names must not contain `:`.
pub trait PersistentView: View + Serialize + DeserializeOwned + Send + Sync {
    /// The type's name in custom IDs, unique among the bot's persistent
    /// Views (for example `"ticket"`). Changing it ends every open View of
    /// the type.
    const NAME: &'static str;

    /// The version of the state's form. Raise it when old states can no
    /// longer be read as this type: their clicks get the expired note.
    const VERSION: u32 = 1;

    /// Whether the state is always kept in the [`Store`], even when it
    /// fits the custom ID. Use it for a state that concurrent clicks must
    /// not lose a change of (see [Concurrency](self#concurrency)).
    const STATE_IN_KV: bool = false;

    /// Whether the components are removed from the View's message when it
    /// expires, so nobody clicks a dead button. A message made of components
    /// alone (Components V2, or buttons without a text) cannot lose them all:
    /// it stays as it is with its buttons and menus grayed out, for which the
    /// bot needs `READ_MESSAGE_HISTORY` in a server. The bot needs a store
    /// for it, and says so in the log when it is built without one: each
    /// render keeps one small entry and one [`PersistentViewExpiry`] job
    /// there until it expires. Default `false`: an expired View keeps its
    /// components, and a click on them gets the expired note.
    const REMOVE_ON_EXPIRY: bool = false;

    /// How long the components of a render stay valid. Default
    /// [`DEFAULT_PERSISTENT_VIEW_TTL`].
    fn ttl(&self) -> Duration {
        DEFAULT_PERSISTENT_VIEW_TTL
    }
}

/// The type tag of `T` in custom IDs: four characters derived from its
/// name and version.
pub fn type_tag<T: PersistentView>() -> String {
    // FNV-1a: a fixed function, so the tag is the same in every build.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let version = T::VERSION.to_le_bytes();
    for byte in T::NAME.bytes().chain([0]).chain(version) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let mut tag = encode(&hash.to_be_bytes()[..3]);
    tag.truncate(TAG_LEN);
    tag
}

/// Renders persistent Views with signed custom IDs, and edits their
/// messages. Cheap to clone.
///
/// In a handler, get one from [`Ctx::persistent_views`]; an event handler, a
/// task and a job have `ctx.persistent_views(guild)` for the server the
/// message goes to
/// ([`EventCtx::persistent_views`](crate::event::EventCtx::persistent_views),
/// [`TaskCtx::persistent_views`](crate::tasks::TaskCtx::persistent_views),
/// [`JobCtx::persistent_views`]). Elsewhere, such as in a job worker without
/// a client, build it with [`new`](Self::new) from the client's signer.
#[derive(Clone, Debug)]
pub struct PersistentViews {
    signer: CustomIdSigner,
    store: Option<Store>,
    jobs: Option<Jobs>,
    application: ApplicationId,
    guild: Option<GuildId>,
}

/// The bot's application ID, among the client's shared values. The client
/// fills it in when it starts, before it runs a task or a job.
#[derive(Debug, Default)]
pub(crate) struct OwnApplication(OnceLock<ApplicationId>);

impl OwnApplication {
    /// Sets the ID. It never changes: it belongs to the bot's token.
    pub(crate) fn fill(&self, application: ApplicationId) {
        let _ = self.0.set(application);
    }
}

impl PersistentViews {
    /// Views of the application `application`, signed with `signer` (the
    /// client's, or clicks fail to verify), for messages outside guilds
    /// until [`guild`](Self::guild) says otherwise.
    pub fn new(signer: CustomIdSigner, application: ApplicationId) -> Self {
        Self {
            signer,
            store: None,
            jobs: None,
            application,
            guild: None,
        }
    }

    /// Keeps states too large for a custom ID in `store`.
    #[must_use]
    pub fn store(mut self, store: Store) -> Self {
        self.store = Some(store);
        self
    }

    /// Removes the components of Views with
    /// [`REMOVE_ON_EXPIRY`](PersistentView::REMOVE_ON_EXPIRY) when they
    /// expire, through `jobs` (which must run [`PersistentViewExpiry`]).
    #[must_use]
    pub fn jobs(mut self, jobs: Jobs) -> Self {
        self.jobs = Some(jobs);
        self
    }

    /// The guild the messages are sent in (`None` for DMs). The signature
    /// covers it, so a View's components only work in that guild.
    #[must_use]
    pub fn guild(mut self, guild: Option<GuildId>) -> Self {
        self.guild = guild;
        self
    }

    /// The handle for clicks and replies of an interaction.
    fn from_interaction(states: &States, interaction: &IncomingInteraction) -> Result<Self> {
        Self::from_parts(
            states,
            interaction.core.application_id,
            interaction.core.guild_id,
        )
    }

    /// The renderer for a `run` ("task" or "job"), which no event or
    /// interaction tells the bot's application ID.
    pub(crate) fn for_run(
        states: &States,
        run: &str,
        guild: Option<rda_model::id::GuildId>,
    ) -> Result<Self> {
        let own = states.peek::<OwnApplication>().ok_or_else(|| {
            Error::internal(format!(
                "this {run} is not run by a client, so the application ID that persistent Views \
                 need is not known; let the client run it, or use `PersistentViews::new`"
            ))
        })?;
        let application = *own.0.get().ok_or_else(|| {
            Error::internal(
                "the client has not read its application yet, whose ID persistent Views need; \
                 try again once it has started",
            )
        })?;
        Self::from_parts(states, application, guild)
    }

    /// The renderer for `application`'s Views in `guild` (`None`: a DM).
    pub(crate) fn from_parts(
        states: &States,
        application: rda_model::id::ApplicationId,
        guild: Option<rda_model::id::GuildId>,
    ) -> Result<Self> {
        let signer = states.get::<CustomIdSigner>().map_err(|_| {
            Error::internal(
                "persistent Views need a custom ID signer: give the client one with \
                 `ClientBuilder::custom_id_signer`",
            )
        })?;
        let store = states
            .get::<Store>()
            .ok()
            .map(|store| store.0.as_ref().clone());
        let jobs = states
            .get::<Jobs>()
            .ok()
            .map(|jobs| jobs.0.as_ref().clone());
        Ok(Self {
            signer: signer.0.as_ref().clone(),
            store,
            jobs,
            application,
            guild,
        })
    }

    /// Renders `view` with signed custom IDs, owned by `owner` if given
    /// (others' clicks get "This menu isn't yours."), ready to send.
    ///
    /// # Errors
    ///
    /// An error when the state does not serialize, when it does not fit a
    /// custom ID and there is no store (or the store fails), or when an
    /// action name is too long or contains `:`.
    pub async fn render<T: PersistentView>(
        &self,
        view: &T,
        owner: Option<UserId>,
    ) -> Result<Reply> {
        self.render_with(view, owner, None).await
    }

    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Interaction tokens are valid for 15 minutes": later edits go through
    // the channel's message endpoint, which ephemeral messages lack.
    /// Updates message `message` in `channel` to a new render of `view`,
    /// owned by `owner` if given, with the bot token: for changes that do
    /// not come from a click, at any time after the message was sent.
    ///
    /// A state kept in the store gets a new record; the old one expires
    /// with its custom IDs.
    ///
    /// Pass the context as `via`: the edit then passes the client's
    /// [outgoing middleware](crate::middleware::point::Outgoing), as every
    /// message helper does.
    ///
    /// # Errors
    ///
    /// As for [`render`](Self::render), the error of an outgoing middleware
    /// that stopped the edit, and the request's error (an
    /// ephemeral message cannot be edited this way).
    pub async fn edit_message<T: PersistentView>(
        &self,
        via: &impl AsHttp,
        channel: ChannelId,
        message: MessageId,
        view: &T,
        owner: Option<UserId>,
    ) -> Result<Message> {
        let (http, outgoing) = (via.as_http().clone(), outgoing_of(via));
        let reply = self.render(view, owner).await?;
        let edited = edit_message(http, outgoing, channel, message, reply).await?;
        self.expire_later(view, channel, message).await;
        Ok(edited)
    }

    /// The queue that removes the components of a `T` when it expires, if
    /// anything does.
    fn expiry_jobs<T: PersistentView>(&self) -> Option<&Jobs> {
        self.jobs
            .as_ref()
            .filter(|jobs| T::REMOVE_ON_EXPIRY && jobs.is_registered(PersistentViewExpiry::NAME))
    }

    /// Whether [`expire_later`](Self::expire_later) does something for a `T`.
    fn schedules_expiry<T: PersistentView>(&self) -> bool {
        self.expiry_jobs::<T>().is_some()
    }

    /// Arranges for the components of `view`'s render in message
    /// `message` of `channel` to be removed when it expires, if `T` sets
    /// [`REMOVE_ON_EXPIRY`](PersistentView::REMOVE_ON_EXPIRY) and the
    /// handle has [`jobs`](Self::jobs) that run [`PersistentViewExpiry`].
    /// Clicks and [`edit_message`](Self::edit_message) do it themselves;
    /// call it after sending a [`render`](Self::render) by other means.
    /// Each call replaces the previous arrangement for the message.
    ///
    /// Failures are logged, not returned: the View works without it.
    pub async fn expire_later<T: PersistentView>(
        &self,
        view: &T,
        channel: ChannelId,
        message: MessageId,
    ) {
        let Some(jobs) = self.expiry_jobs::<T>() else {
            return;
        };
        let store = jobs.store();
        let at = store.clock().wall().saturating_add(view.ttl());
        let millis = at.as_unix_millis();
        let marked = store
            .kv()
            .put(
                &expiry_key(message),
                millis.to_be_bytes().to_vec(),
                Some(view.ttl().saturating_add(RECORD_GRACE)),
                Expect::Any,
            )
            .await;
        let enqueued = match marked {
            Ok(_) => jobs
                .enqueue_as::<PersistentViewExpiry>((channel.get(), message.get(), millis))
                .at(at)
                .await
                .map(drop),
            Err(error) => Err(error.into()),
        };
        if let Err(error) = enqueued {
            tracing::warn!(view = T::NAME, %error, "the View's expiry could not be scheduled");
        }
    }

    /// The bytes the signatures cover besides the body: the application
    /// and the guild (0 in DMs).
    fn context(&self) -> [u8; 16] {
        let mut context = [0; 16];
        context[..8].copy_from_slice(&self.application.get().to_be_bytes());
        let guild = self.guild.map_or(0, GuildId::get);
        context[8..].copy_from_slice(&guild.to_be_bytes());
        context
    }

    /// Renders `view`, with its state in the custom IDs if it fits and
    /// otherwise in a store record: `record` (its ID and version) when the
    /// state already has one, a new one when not.
    async fn render_with<T: PersistentView>(
        &self,
        view: &T,
        owner: Option<UserId>,
        record: Option<(String, u64)>,
    ) -> Result<Reply> {
        if !T::STATE_IN_KV && record.is_none() {
            let state = encode(&rda_model::json::to_vec(view)?);
            let payload = match owner {
                Some(owner) => format!("o{}{state}", encode(&owner.get().to_be_bytes())),
                None => format!("n{state}"),
            };
            match self.sign_render(view, &payload) {
                Err(Failure::TooLong) => {}
                other => return other.map_err(Failure::into_error),
            }
        }
        let (id, expect) = match record {
            Some((id, version)) => (id, Expect::Version(version)),
            None => (new_record_id(), Expect::Absent),
        };
        // A record reference is the shortest form custom IDs take: when
        // even it does not fit, an action name is too long. Found out
        // before anything is written, so no record is left behind.
        let reply = self
            .sign_render(view, &format!("k{id}"))
            .map_err(Failure::into_error)?;
        let store = self.store.as_ref().ok_or_else(|| {
            Error::internal(format!(
                "the state of the persistent View `{}` does not fit a custom ID; give the \
                 client a store (`ClientBuilder::store`) to keep it there",
                T::NAME
            ))
        })?;
        let mut value = owner.map_or(0, UserId::get).to_be_bytes().to_vec();
        value.extend(rda_model::json::to_vec(view)?);
        let ttl = view.ttl().saturating_add(RECORD_GRACE);
        store
            .kv()
            .put(&record_key::<T>(&id), value, Some(ttl), expect)
            .await?;
        Ok(reply)
    }

    /// Renders `view` with custom IDs carrying `payload`.
    fn sign_render<T: PersistentView>(
        &self,
        view: &T,
        payload: &str,
    ) -> std::result::Result<Reply, Failure> {
        let failure = Arc::new(Mutex::new(None));
        let signer = self.signer.clone();
        let context = self.context();
        let prefix = format!("{PERSISTENT_VIEW_PREFIX}{}:", type_tag::<T>());
        let payload = payload.to_owned();
        let ttl = view.ttl();
        let failed = Arc::clone(&failure);
        let mut ui = Ui::<T>::with_ids(move |action| {
            let result = if action.is_empty() || action.contains(':') {
                Err(Failure::Action(action.to_owned()))
            } else {
                let body = format!("{prefix}{action}:{payload}");
                signer
                    .sign(&body, &context, Some(ttl))
                    .map_err(|error| match error {
                        SignError::TooLong { .. } => Failure::TooLong,
                        other => Failure::Sign(other.to_string()),
                    })
            };
            result.unwrap_or_else(|error| {
                failed
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get_or_insert(error);
                String::new()
            })
        });
        view.render(&mut ui);
        let failure = failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        match failure {
            Some(failure) => Err(failure),
            None => ui.finish().map_err(Failure::Render),
        }
    }
}

/// Why a render's custom IDs could not be made.
enum Failure {
    /// The body does not fit the custom ID budget.
    TooLong,
    /// An action name is empty or contains `:`.
    Action(String),
    /// Another signing error (an expiry out of range).
    Sign(String),
    /// The render named an action that is not the View's.
    Render(Error),
}

impl Failure {
    fn into_error(self) -> Error {
        Error::internal(match self {
            Self::TooLong => "a persistent View's action name is too long for a custom ID, \
                              even with its state kept in the store; shorten it"
                .to_owned(),
            Self::Action(action) => format!(
                "`{action}` cannot name a persistent View action: names must be non-empty \
                 and must not contain `:`"
            ),
            Self::Sign(error) => format!("a persistent View's custom ID cannot be signed: {error}"),
            Self::Render(error) => return error,
        })
    }
}

/// The store key of record `id` of `T`.
fn record_key<T: PersistentView>(id: &str) -> String {
    format!("rda:view:{}:{id}", type_tag::<T>())
}

/// A fresh, unguessable-enough record ID: 64 bits from the standard
/// library's randomly keyed hasher.
fn new_record_id() -> String {
    let random = std::collections::hash_map::RandomState::new().hash_one(());
    encode(&random.to_be_bytes())
}

/// Where a clicked custom ID keeps the View's state.
#[derive(Debug, PartialEq, Eq)]
enum Payload<'a> {
    /// In the ID: the owner and the encoded state.
    Inline {
        owner: Option<UserId>,
        state: &'a str,
    },
    /// In store record `id`.
    Record { id: &'a str },
}

/// Splits a verified body `P:{tag}:{action}:{payload}` of tag `tag`.
fn parse_body<'a>(body: &'a str, tag: &str) -> Option<(&'a str, Payload<'a>)> {
    let rest = body
        .strip_prefix(PERSISTENT_VIEW_PREFIX)?
        .strip_prefix(tag)?
        .strip_prefix(':')?;
    let (action, payload) = rest.split_once(':')?;
    let payload = match payload.split_at_checked(1)? {
        ("n", state) => Payload::Inline { owner: None, state },
        ("o", rest) => {
            let (owner, state) = rest.split_at_checked(ID_LEN)?;
            let owner = u64::from_be_bytes(decode(owner)?.try_into().ok()?);
            Payload::Inline {
                owner: Some(UserId::new(owner)?),
                state,
            }
        }
        ("k", id) if id.len() == ID_LEN => Payload::Record { id },
        _ => return None,
    };
    Some((action, payload))
}

impl Router {
    /// Registers the persistent View type `T`: clicks on its components
    /// reach it, also after a restart. See
    /// [`persistent`](super::persistent).
    ///
    /// Clicks on persistent Views of a type that is not registered (or no
    /// longer, such as an old [`VERSION`](PersistentView::VERSION)) get the
    /// expired note. Registering a type twice changes nothing.
    ///
    /// # Panics
    ///
    /// When another registered type has the same type tag (the same
    /// [`NAME`](PersistentView::NAME) and version, or, very rarely, a
    /// digest collision): rename one of them.
    pub fn view<T: PersistentView>(mut self) -> Self {
        let tag = type_tag::<T>();
        let mut tags = self
            .states()
            .get::<ViewTags>()
            .map(|tags| ViewTags::clone(&tags))
            .unwrap_or_default();
        let name = std::any::type_name::<T>();
        match tags.names.get(&tag) {
            Some(other) if *other == name => return self,
            Some(other) => panic!(
                "the persistent Views `{other}` and `{name}` have the same type tag `{tag}`; \
                 give them different `NAME`s"
            ),
            None => {}
        }
        let first = tags.names.is_empty();
        tags.names.insert(tag.clone(), name);
        if T::REMOVE_ON_EXPIRY {
            tags.removed_on_expiry.push(name);
        }
        // The route of clicks on types that are not registered belongs to
        // no plugin: it answers for all of them.
        let scope = self.enter_scope(None);
        let mut router = self.state(tags);
        if first {
            router = router.component(
                PERSISTENT_VIEW_PREFIX,
                |interaction: IncomingInteraction| async move {
                    note(&interaction, texts::VIEW_EXPIRED, EXPIRED).await;
                    Ok(())
                },
            );
        }
        router.enter_scope(scope);
        let locks = Arc::new(MessageLocks::default());
        router.component(
            format!("{PERSISTENT_VIEW_PREFIX}{tag}:"),
            move |interaction: IncomingInteraction| click::<T>(interaction, Arc::clone(&locks)),
        )
    }
}

/// The type tags of the registered persistent Views, with their types'
/// names.
#[derive(Clone, Default)]
pub(crate) struct ViewTags {
    names: HashMap<String, &'static str>,
    /// The names of those with [`PersistentView::REMOVE_ON_EXPIRY`].
    removed_on_expiry: Vec<&'static str>,
}

impl ViewTags {
    /// The name of the registered type with `tag`.
    pub(crate) fn type_name(&self, tag: &str) -> Option<&'static str> {
        self.names.get(tag).copied()
    }

    /// The types whose components are to be removed when they expire.
    pub(crate) fn removed_on_expiry(&self) -> &[&'static str] {
        &self.removed_on_expiry
    }
}

/// Checks the persistent View setup when a bot is built: a signer
/// is there, and no routed component's prefix overlaps theirs.
pub(crate) fn check(router: &Router, components: &[Prefix], problems: &mut Vec<String>) {
    let states = router.states();
    if states.get::<ViewTags>().is_err() {
        return;
    }
    if states.get::<CustomIdSigner>().is_err() {
        problems.push(
            "persistent Views are registered but there is no custom ID signer to sign their \
             components; give the bot one with `views_secret_from_env` or `custom_id_signer` of \
             its builder"
                .to_owned(),
        );
    }
    for Prefix { text: prefix, .. } in components {
        if prefix.starts_with(PERSISTENT_VIEW_PREFIX) || PERSISTENT_VIEW_PREFIX.starts_with(prefix)
        {
            problems.push(format!(
                "the component template starting `{prefix}` overlaps the custom IDs of \
                 persistent Views (`{PERSISTENT_VIEW_PREFIX}`); give it another prefix"
            ));
        }
    }
}

/// Answers `interaction` with the ephemeral framework text `key`.
async fn note(interaction: &IncomingInteraction, key: &'static str, english: &str) {
    let text = Translator::new(&interaction.states, &interaction.payload).show_key(key, english);
    let _ = interaction
        .responder
        .reply(Reply::new().content(text).ephemeral())
        .await;
}

/// Handles a click on a component of a `T` View.
async fn click<T: PersistentView>(
    mut interaction: IncomingInteraction,
    locks: Arc<MessageLocks>,
) -> Result {
    let views = PersistentViews::from_interaction(&interaction.states, &interaction)?;
    let custom_id = interaction.core.custom_id.clone().unwrap_or_default();
    let body = match views.signer.verify(&custom_id, &views.context()) {
        Ok(verified) => verified.body,
        Err(SignedIdError::Expired { .. }) => {
            note(&interaction, texts::VIEW_EXPIRED, EXPIRED).await;
            return Ok(());
        }
        Err(error) => {
            tracing::warn!(view = T::NAME, %error, "refused a persistent View click");
            note(&interaction, texts::COMPONENT_INVALID, INVALID).await;
            return Ok(());
        }
    };
    let Some((action, payload)) = parse_body(body, &type_tag::<T>()) else {
        note(&interaction, texts::COMPONENT_INVALID, INVALID).await;
        return Ok(());
    };
    let user = interaction.core.user_id;
    let place = locks.enter(interaction.core.message_id);
    // A state in the custom ID is the clicked message's: taking turns with
    // others would not make it newer.
    let alone = matches!(payload, Payload::Inline { owner: None, .. });
    let in_store = matches!(payload, Payload::Record { .. });
    let mut row = 0;
    let (turn, form, opened) = loop {
        let mut turn = place.turn((user.filter(|_| alone), row));
        let form = Arc::clone(&turn.lock.form);
        // A state in the store: nobody waits for an action that waits.
        let passes = || in_store && turn.lock.turns.waits_for_another(user);
        match form.clicked(user, interaction.responder.clock().mono()) {
            Clicked::Double => return Ok(interaction.responder.defer_update().await?),
            Clicked::Busy if !in_store => return super::view::busy(&interaction).await,
            Clicked::Go(opened) if !passes() => {
                if turn.wait(interaction.responder.clock()).await {
                    break (turn, form, opened);
                }
                if form.opened_since(opened, user) {
                    // The second half of a double click that opened a form.
                    return Ok(interaction.responder.defer_update().await?);
                }
                if !(in_store && turn.lock.turns.waits_for_another(user)) {
                    return super::view::waits(&interaction).await;
                }
            }
            Clicked::Busy | Clicked::Go(_) => {}
        }
        row += 1;
    };
    let lock = Arc::clone(&turn.lock.turns);
    // Ends before `turn` gives the lock to the next click.
    let _action: Turn<'_> = lock.begin(user);
    let shown = place.message.shown.load(Ordering::Acquire);
    let loaded = match payload {
        Payload::Inline { owner, state } => decode(state)
            .and_then(|mut json| state_from::<T>(&mut json))
            .map(|view| (view, owner, None)),
        Payload::Record { id } => load_record::<T>(&views, id).await?,
    };
    let Some((mut view, owner, record)) = loaded else {
        // A record past its time, or a state of an older form.
        note(&interaction, texts::VIEW_EXPIRED, EXPIRED).await;
        return Ok(());
    };
    if owner.is_some() && owner != user {
        note(&interaction, texts::NOT_YOURS, NOT_YOURS).await;
        return Ok(());
    }
    let before = rda_model::json::to_vec(&view)?;
    let responder = interaction.responder.clone();
    let (channel, message) = (interaction.core.channel_id, interaction.core.message_id);
    let Some(action) = T::Action::parse(action) else {
        // An action this version of the type no longer has.
        note(&interaction, texts::COMPONENT_INVALID, INVALID).await;
        return Ok(());
    };
    if form.opened_since(opened, user) {
        // The click before this one opened a form: this was the second half
        // of a double click.
        return Ok(responder.defer_update().await?);
    }
    interaction.view_click = Some(ViewClick::new(form, false));
    let ctx = ComponentCtx::new(Ctx::new(interaction.clone())?)?;
    view.check(&ctx).await?;
    view.on_action(ctx, action).await?;
    // One render at a time, so that an older one never replaces a newer one.
    let _showing = place.message.showing.lock().await;
    let unchanged = before == rda_model::json::to_vec(&view)?;
    if unchanged && place.message.shown.load(Ordering::Acquire) != shown {
        // Somebody else's click updated the message meanwhile.
        responder.auto_defer(false).await?;
        return Ok(());
    }
    let reply = match views.render_with(&view, owner, record).await {
        Ok(reply) => reply,
        Err(error) if is_conflict(&error) => {
            if unchanged {
                responder.auto_defer(false).await?;
            } else {
                tracing::debug!(view = T::NAME, "the saved state changed during an action");
                // The user waits where they sent the form, if there was one.
                if let Some(form) = interaction.this_use.last_form() {
                    interaction.responder = form;
                }
                note(&interaction, texts::VIEW_CHANGED, CHANGED).await;
            }
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    place.message.shown.fetch_add(1, Ordering::AcqRel);
    // If the action answered already, the responder edits the View's
    // message by its ID instead.
    if let Err(error) = responder.update(reply).await.map_err(Error::from) {
        if error.discord_code() != Some(rda_http::error::codes::UNKNOWN_MESSAGE) {
            return Err(error);
        }
        // The action deleted the message, or someone else did.
        tracing::debug!(view = T::NAME, %error, "the View's message is gone");
        return Ok(());
    }
    if let (Some(channel), Some(message)) = (channel, message) {
        views.expire_later(&view, channel, message).await;
    }
    Ok(())
}

/// Whether `error` is the store's refusal of a write that expected an older
/// version of the record.
fn is_conflict(error: &Error) -> bool {
    // The causes leave out an error that the text itself names.
    let itself = error.downcast_ref::<rda_store::StoreError>();
    let below = error.causes().filter_map(|cause| cause.downcast_ref());
    itself
        .into_iter()
        .chain(below)
        .any(|cause| cause.kind() == rda_store::StoreErrorKind::Conflict)
}

/// Reads a View's state; `None`, with a warning in the log, when it does
/// not parse as `T` any more. The person who clicked only sees that the
/// menu expired.
fn state_from<T: PersistentView>(json: &mut [u8]) -> Option<T> {
    rda_model::json::from_slice::<T>(json)
        .inspect_err(|error| {
            tracing::warn!(
                view = T::NAME,
                error = error.message(),
                "a persistent View's state no longer parses; give new fields `#[serde(default)]`"
            );
        })
        .ok()
}

/// Reads the state record `id` of a `T` View: the View, its owner and the
/// record's ID and version, or `None` when it is gone or unreadable.
async fn load_record<T: PersistentView>(
    views: &PersistentViews,
    id: &str,
) -> Result<Option<(T, Option<UserId>, Option<(String, u64)>)>> {
    let Some(store) = &views.store else {
        return Err(Error::internal(
            "a persistent View keeps its state in the store, but the client has none; give \
             it the same store it had when the View was opened",
        ));
    };
    let Some(mut entry) = store.kv().get(&record_key::<T>(id)).await? else {
        return Ok(None);
    };
    if entry.value.len() < 8 {
        tracing::warn!(
            view = T::NAME,
            id,
            "a persistent View's saved state is damaged"
        );
        return Ok(None);
    }
    let (owner, json) = entry.value.split_at_mut(8);
    let owner = UserId::new(u64::from_be_bytes(owner.try_into().unwrap_or_default()));
    let Some(view) = state_from::<T>(json) else {
        return Ok(None);
    };
    Ok(Some((view, owner, Some((id.to_owned(), entry.version)))))
}

/// The messages with Views that are clicked now.
#[derive(Default)]
struct MessageLocks(Mutex<HashMap<u64, Arc<ClickedMessage>>>);

/// One message with a View, while clicks on it are handled.
#[derive(Default)]
struct ClickedMessage {
    /// The rows the clicks stand in: each row runs one at a time.
    rows: Mutex<HashMap<Row, RowLock>>,
    /// How many times the message was rendered again.
    shown: AtomicU64,
    /// Held while the message is rendered again and updated.
    showing: tokio::sync::Mutex<()>,
}

/// A row: whose it is, for people who do not take turns with each other,
/// and its number, for those who do. The next row is for clicks that go past
/// an action which waits for somebody.
type Row = (Option<UserId>, u32);

#[derive(Clone, Default)]
struct RowLock {
    turn: Arc<tokio::sync::Mutex<()>>,
    /// The action that runs now.
    turns: Arc<Turns>,
    /// The form the running action waits for.
    form: Arc<OpenForm>,
}

/// A click's place at a message; removes the message from the map when no
/// other click is there.
struct Place<'a> {
    locks: &'a MessageLocks,
    id: u64,
    message: Arc<ClickedMessage>,
}

/// A click's place in a row, and the lock once it is its turn; removes the
/// row when nobody else stands in it.
struct RowTurn<'a> {
    message: &'a ClickedMessage,
    row: Row,
    lock: RowLock,
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl MessageLocks {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Arc<ClickedMessage>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A place for a click on `message`.
    fn enter(&self, message: Option<MessageId>) -> Place<'_> {
        let id = message.map_or(0, MessageId::get);
        let message = Arc::clone(self.lock().entry(id).or_default());
        Place {
            locks: self,
            id,
            message,
        }
    }
}

impl ClickedMessage {
    fn rows(&self) -> std::sync::MutexGuard<'_, HashMap<Row, RowLock>> {
        self.rows.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Place<'_> {
    /// A place in `row`.
    fn turn(&self, row: Row) -> RowTurn<'_> {
        let lock = self.message.rows().entry(row).or_default().clone();
        RowTurn {
            message: &self.message,
            row,
            lock,
            guard: None,
        }
    }
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        let mut locks = self.locks.lock();
        // Two are the map's and this one's: whoever comes next enters
        // through the map, which is locked here.
        if Arc::strong_count(&self.message) == 2 {
            locks.remove(&self.id);
        }
    }
}

impl RowTurn<'_> {
    /// Waits for the clicks before this one; `false` when the action before
    /// waits for somebody (see [`Turns::wait`]).
    async fn wait(&mut self, clock: &dyn rda_base::time::Clock) -> bool {
        let lock = Arc::clone(&self.lock.turn).lock_owned();
        self.guard = self.lock.turns.wait(clock, lock).await;
        self.guard.is_some()
    }
}

impl Drop for RowTurn<'_> {
    fn drop(&mut self) {
        drop(self.guard.take());
        let mut rows = self.message.rows();
        // As for the message: the map's and this one's.
        if Arc::strong_count(&self.lock.turn) == 2 {
            rows.remove(&self.row);
        }
    }
}

impl Ctx {
    /// The persistent View renderer for this interaction's guild, with the
    /// client's signer and store.
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when the client has no custom ID signer, and
    /// for a prefix command used before the client learned its
    /// application ID (before `READY`, which no message can precede).
    pub fn persistent_views(&self) -> Result<PersistentViews> {
        if let Some(interaction) = self.interaction() {
            return PersistentViews::from_interaction(&interaction.states, interaction);
        }
        let source = self
            .message_source()
            .ok_or_else(|| Error::internal("the context answers no use"))?;
        let application = source.application.ok_or_else(|| {
            Error::internal("persistent Views need the application ID, which `READY` gives")
        })?;
        PersistentViews::from_parts(&source.states, application, source.message.guild_id)
    }

    /// Renders `view` as a persistent View owned by the invoking user, to
    /// pass to a component's `update` or to
    /// [`followup`](Self::followup). To answer with one, use
    /// [`reply_persistent_view`](Self::reply_persistent_view); for one that
    /// anyone may click, `ctx.persistent_views()?.render(&view, None)`.
    ///
    /// # Errors
    ///
    /// As for [`persistent_views`](Self::persistent_views) and
    /// [`PersistentViews::render`].
    pub async fn open_persistent_view<T: PersistentView>(&self, view: &T) -> Result<Reply> {
        self.persistent_views()?
            .render(view, Some(self.user_id()))
            .await
    }

    /// Answers with a persistent View, once awaited. Its components keep
    /// working after a restart, until they expire.
    ///
    /// The View is the invoking user's: others get "This menu isn't yours.".
    /// Before the `.await`, [`anyone`](ReplyPersistentView::anyone) lets
    /// everyone click, as for a panel in a channel, and
    /// [`with`](ReplyPersistentView::with) changes the message. It gives the
    /// handle of the sent message, as [`reply`](Self::reply) does.
    ///
    /// # Errors
    ///
    /// At the `.await`: as for
    /// [`open_persistent_view`](Self::open_persistent_view) and
    /// [`reply`](Self::reply).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    /// use serde::{Deserialize, Serialize};
    ///
    /// #[derive(Serialize, Deserialize)]
    /// struct Tickets;
    ///
    /// #[view(persistent)]
    /// impl Tickets {
    ///     fn render(&self, ui: &mut Ui<Self>) {
    ///         ui.content("Need help?").button("Open a ticket", Self::open);
    ///     }
    ///
    ///     #[action]
    ///     async fn open(&mut self, ctx: ComponentCtx) -> Result {
    ///         ctx.reply("Somebody will help you soon.").ephemeral().await?;
    ///         Ok(())
    ///     }
    /// }
    ///
    /// /// Puts the ticket panel in this channel
    /// #[command(guild_only, default_permissions = MANAGE_GUILD)]
    /// async fn panel(ctx: Ctx) -> Result {
    ///     ctx.reply_persistent_view(Tickets).anyone().await?;
    ///     Ok(())
    /// }
    /// # let _ = panel;
    /// ```
    pub fn reply_persistent_view<T: PersistentView>(&self, view: T) -> ReplyPersistentView<'_, T> {
        ReplyPersistentView {
            ctx: self,
            view,
            owner: Some(self.user_id()),
            changes: Vec::new(),
        }
    }
}

/// A persistent View about to be sent, from [`Ctx::reply_persistent_view`]:
/// say who may click it, then `.await` it for the handle of its message.
#[must_use = "a View is sent only when it is awaited"]
pub struct ReplyPersistentView<'a, T> {
    ctx: &'a Ctx,
    view: T,
    owner: Option<UserId>,
    changes: Vec<super::ctx::ChangeReply<'a>>,
}

impl<T> fmt::Debug for ReplyPersistentView<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplyPersistentView")
            .field("owner", &self.owner)
            .finish_non_exhaustive()
    }
}

impl<'a, T> ReplyPersistentView<'a, T> {
    /// Lets everyone who sees the message click.
    pub fn anyone(mut self) -> Self {
        self.owner = None;
        self
    }

    /// Lets `user` click instead of the invoking user: others get "This
    /// menu isn't yours.".
    pub fn user(mut self, user: impl Into<rda_model::id::UserId>) -> Self {
        self.owner = Some(user.into());
        self
    }

    /// Shows the message only to the invoking user.
    pub fn ephemeral(self) -> Self {
        self.with(Reply::ephemeral)
    }

    /// Changes the first render before it is sent, for what
    /// [`Ui`] does not have, such as who it pings. Later
    /// renders do not get the change.
    pub fn with(mut self, change: impl FnOnce(Reply) -> Reply + MaybeSend + 'a) -> Self {
        self.changes.push(Box::new(change));
        self
    }
}

impl<'a, T: PersistentView> IntoFuture for ReplyPersistentView<'a, T> {
    type Output = Result<ReplyHandle>;
    type IntoFuture = BoxFuture<'a, Self::Output>;

    /// Renders the View and sends it.
    ///
    /// # Errors
    ///
    /// As for [`Ctx::reply_persistent_view`].
    fn into_future(self) -> Self::IntoFuture {
        let Self {
            ctx,
            view,
            owner,
            changes,
        } = self;
        Box::pin(async move {
            let views = ctx.persistent_views()?;
            let mut reply = views.render(&view, owner).await?;
            for change in changes {
                reply = change(reply);
            }
            let sent = ctx.reply(reply).await?;
            if !views.schedules_expiry::<T>() {
                return Ok(sent);
            }
            // The expiry job needs the message; an answer in an HTTP response
            // body does not return it, so it is fetched then.
            match sent.message().await {
                Ok(message) => {
                    views
                        .expire_later(&view, message.channel_id, message.id)
                        .await;
                }
                Err(error) => tracing::debug!(
                    %error,
                    "the persistent View's message could not be read; its expiry is not scheduled"
                ),
            }
            Ok(sent)
        })
    }
}

/// The job that removes the components of persistent Views with
/// [`REMOVE_ON_EXPIRY`](PersistentView::REMOVE_ON_EXPIRY) once they
/// expire, or grays them out in a message that has nothing else.
///
/// A client with a store registers and runs it by itself when one of its
/// Views asks for it, so a bot has nothing to do. Register it only for a
/// [`Worker`](crate::jobs::Worker) in a process of its own, on the same
/// store:
///
/// ```no_run
/// use rda::interaction::persistent::PersistentViewExpiry;
/// use rda::jobs::Jobs;
/// use rda::store::Store;
///
/// fn jobs(store: Store) -> Jobs {
///     Jobs::new(store).register(PersistentViewExpiry)
/// }
/// ```
///
/// A click renders the View again with a later expiry; the job of the
/// older render then finds a newer one recorded and does nothing. The edit
/// uses the bot token, so it cannot reach ephemeral messages.
#[derive(Clone, Copy, Debug, Default)]
pub struct PersistentViewExpiry;

impl JobHandler for PersistentViewExpiry {
    /// The channel, the message and the expiry (Unix milliseconds) of the
    /// render.
    type Payload = (u64, u64, i64);

    const NAME: &'static str = "rda:view-expiry";

    fn options(&self) -> JobOptions {
        JobOptions::new().max_attempts(3)
    }

    fn run(
        &self,
        ctx: JobCtx,
        (channel, message, at): (u64, u64, i64),
    ) -> BoxFuture<'static, Result> {
        let store = ctx.jobs().store().clone();
        let http = ctx.http().clone();
        Box::pin(async move {
            let (Some(channel), Some(message)) = (ChannelId::new(channel), MessageId::new(message))
            else {
                return Ok(());
            };
            let key = expiry_key(message);
            let Some(entry) = store.kv().get(&key).await? else {
                return Ok(());
            };
            if entry.value != at.to_be_bytes() {
                // Rendered again since: a later job handles it.
                return Ok(());
            }
            match super::outdated::retire(&http, channel, message).await {
                Ok(()) => {}
                // A deleted or ephemeral message, or a channel the bot lost:
                // nothing left to remove.
                Err(error) if matches!(error.status(), Some(403 | 404)) => {
                    tracing::debug!(%error, "an expired View's message could not be edited");
                    crate::observe::edit_skipped(&http, &error.into());
                }
                // Trying again would not help.
                Err(error) if error.status() == Some(400) => {
                    tracing::warn!(
                        %error,
                        "Discord refused to remove the components of an expired View"
                    );
                    crate::observe::edit_skipped(&http, &error.into());
                }
                // The job runs again, so the key must stay.
                Err(error) => return Err(error.into()),
            }
            store
                .kv()
                .delete(&key, Expect::Version(entry.version))
                .await?;
            Ok(())
        })
    }
}

/// The store key of the latest expiry of message `message`'s View.
fn expiry_key(message: MessageId) -> String {
    format!("rda:view-expiry:{}", message.get())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_gets_the_application_of_its_client() {
        let key = rda_rt::crypto::SigningKey::new('A', &[7; 32]).unwrap();
        let clock = rda_rt::test::TestClock::new(rda_base::time::Wall::from_unix_millis(0));
        let mut states = States::default();
        states.insert(CustomIdSigner::new(key, Arc::new(clock)));
        let refused = |states: &States| {
            let error = PersistentViews::for_run(states, "task", None).unwrap_err();
            error.to_string()
        };
        let alone = refused(&states);
        assert!(
            alone.contains("this task is not run by a client"),
            "{alone}"
        );

        states.insert(OwnApplication::default());
        let early = refused(&states);
        assert!(
            early.contains("has not read its application yet"),
            "{early}"
        );

        let application = ApplicationId::new(3).unwrap();
        states.peek::<OwnApplication>().unwrap().fill(application);
        let guild = GuildId::new(5);
        let views = PersistentViews::for_run(&states, "task", guild).unwrap();
        assert_eq!((views.application, views.guild), (application, guild));
    }

    #[test]
    fn bodies_parse_into_action_and_payload() {
        let owner = encode(&42_u64.to_be_bytes());
        assert_eq!(
            parse_body("P:abcd:inc:neyJ9", "abcd"),
            Some((
                "inc",
                Payload::Inline {
                    owner: None,
                    state: "eyJ9"
                }
            ))
        );
        assert_eq!(
            parse_body(&format!("P:abcd:inc:o{owner}eyJ9"), "abcd"),
            Some((
                "inc",
                Payload::Inline {
                    owner: UserId::new(42),
                    state: "eyJ9"
                }
            ))
        );
        assert_eq!(
            parse_body("P:abcd:x:kAAAAAAAAAAA", "abcd"),
            Some(("x", Payload::Record { id: "AAAAAAAAAAA" }))
        );
        assert_eq!(parse_body("P:abcd:x:kshort", "abcd"), None);
        assert_eq!(parse_body("P:wxyz:inc:neyJ9", "abcd"), None);
        assert_eq!(parse_body("P:abcd:inc", "abcd"), None);
        assert_eq!(parse_body("P:abcd:inc:zeyJ9", "abcd"), None);
    }

    /// A View whose only action name is far too long for a custom ID.
    #[derive(serde::Serialize, serde::Deserialize)]
    struct LongAction {
        count: u32,
    }

    impl View for LongAction {
        type Action = String;

        fn render(&self, ui: &mut Ui<Self>) {
            ui.content(format!("Count: {}", self.count));
            ui.buttons([("+1", "x".repeat(120).as_str())]);
        }

        async fn on_action(&mut self, _ctx: ComponentCtx, _action: String) -> Result {
            Ok(())
        }
    }

    impl PersistentView for LongAction {
        const NAME: &'static str = "long";

        fn ttl(&self) -> Duration {
            Duration::from_secs(60)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_overlong_action_writes_no_record() {
        let clock = rda_rt::test::TestClock::new(rda_base::time::Wall::from_unix_millis(0));
        let clock: Arc<dyn rda_base::time::Clock> = Arc::new(clock);
        let key = rda_rt::crypto::SigningKey::new('A', &[7; 32]).unwrap();
        let signer = CustomIdSigner::new(key, Arc::clone(&clock));
        let application = ApplicationId::new(3).unwrap();

        let without_store = PersistentViews::new(signer.clone(), application);
        let error = without_store
            .render(&LongAction { count: 0 }, None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("action name"), "{error}");

        let memory = rda_store::Memory::new(Arc::clone(&clock));
        let views = PersistentViews::new(signer, application)
            .store(Store::new(memory.clone(), Arc::clone(&clock)));
        let error = views
            .render(&LongAction { count: 0 }, None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("action name"), "{error}");
        // Past the record's lifetime, purging finds nothing it wrote.
        tokio::time::advance(Duration::from_secs(2 * 60 * 60)).await;
        assert_eq!(
            rda_store::Kv::purge_expired(&memory).await.unwrap(),
            0,
            "no record was written"
        );
    }

    #[test]
    fn record_ids_are_fresh() {
        let first = new_record_id();
        assert_eq!(first.len(), ID_LEN);
        assert_ne!(first, new_record_id());
    }

    /// A View of a user's text, which may be too long for a custom ID.
    #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
    struct Draft {
        text: String,
    }

    impl View for Draft {
        type Action = String;

        fn render(&self, ui: &mut Ui<Self>) {
            ui.content(self.text.as_str());
            ui.buttons([("Send", "send")]);
        }

        async fn on_action(&mut self, _ctx: ComponentCtx, _action: String) -> Result {
            Ok(())
        }
    }

    impl PersistentView for Draft {
        const NAME: &'static str = "draft";
        const VERSION: u32 = 3;

        fn ttl(&self) -> Duration {
            Duration::from_secs(60)
        }
    }

    /// The Views of application 3, with a store, at a fixed time.
    fn drafts() -> (PersistentViews, Store) {
        let now = rda_base::time::Wall::from_unix_millis(1_800_000_000_000);
        let clock: Arc<dyn rda_base::time::Clock> = Arc::new(rda_rt::test::TestClock::new(now));
        let key = rda_rt::crypto::SigningKey::new('A', &[7; 32]).unwrap();
        let store = Store::in_memory_with_clock(Arc::clone(&clock));
        let signer = CustomIdSigner::new(key, clock);
        let views = PersistentViews::new(signer, ApplicationId::new(3).unwrap());
        (views.store(store.clone()), store)
    }

    #[tokio::test(start_paused = true)]
    async fn a_button_of_the_released_version_is_read_and_written() {
        // The custom ID RDA 0.1.1 gave the button of `Draft { text: "hi" }`
        // for user 42. Messages keep their buttons, so when the ID changes,
        // this one must still be read.
        const RELEASED: &str = "P:LfFI:send:oAAAAAAAAACoeyJ0ZXh0IjoiaGkifQ~A6pJr_LjuSC0AYJ8B";
        let (views, _) = drafts();
        let id = views.signer.verify(RELEASED, &views.context()).unwrap();
        let (action, payload) = parse_body(id.body, &type_tag::<Draft>()).unwrap();
        let Payload::Inline { owner, state } = payload else {
            panic!("{payload:?}");
        };
        assert_eq!((action, owner), ("send", UserId::new(42)));
        let view = state_from::<Draft>(&mut decode(state).unwrap()).unwrap();
        assert_eq!(view.text, "hi");

        let reply = views.render(&view, owner).await.unwrap();
        let written = format!("{reply:?}");
        assert!(written.contains(RELEASED), "{written}");
    }

    #[tokio::test(start_paused = true)]
    async fn records_of_the_released_version_are_read_and_written() {
        // What RDA 0.1.1 stored for a long `Draft` of user 42: the owner,
        // then the state as JSON. The key has the type tag that is in the
        // custom IDs too.
        const RELEASED_KEY: &str = "rda:view:LfFI:AAAAAAAAAAA";
        let released = [
            &b"\0\0\0\0\0\0\0*{\"text\":\""[..],
            "a long text ".repeat(12).as_bytes(),
            b"\"}",
        ]
        .concat();
        let (views, store) = drafts();
        let draft = Draft {
            text: "a long text ".repeat(12),
        };
        let (id, owner) = ("AAAAAAAAAAA", UserId::new(42));
        let key = record_key::<Draft>(id);
        assert_eq!(key, RELEASED_KEY);
        let kv = store.kv();
        let version = kv
            .put(&key, released.clone(), None, Expect::Absent)
            .await
            .unwrap();
        let loaded = load_record::<Draft>(&views, id).await.unwrap().unwrap();
        assert_eq!((&loaded.0, loaded.1), (&draft, owner));

        kv.put(&key, Vec::new(), None, Expect::Version(version))
            .await
            .unwrap();
        let version = kv.get(&key).await.unwrap().unwrap().version;
        let _reply = views
            .render_with(&draft, owner, Some((id.to_owned(), version)))
            .await
            .unwrap();
        assert_eq!(kv.get(&key).await.unwrap().unwrap().value, released);

        // The job that removes the components, which waits in the queue.
        const JOB: &[u8] = b"[10,900,1800000060000]";
        assert_eq!(PersistentViewExpiry::NAME, "rda:view-expiry");
        let payload: <PersistentViewExpiry as JobHandler>::Payload =
            rda_model::json::from_slice(&mut JOB.to_vec()).unwrap();
        assert_eq!(payload, (10, 900, 1_800_000_060_000));
        assert_eq!(rda_model::json::to_vec(&payload).unwrap(), JOB);
    }
}
