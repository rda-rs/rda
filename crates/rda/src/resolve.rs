//! The resolver chain: guild data from the local cache, else from an
//! [`ExternalStore`] such as a cache projection in Redis, else from
//! Discord.
//!
//! ```text
//! local cache (sync) → ExternalStore (async) → REST (single-flight GET)
//!                                                → fills the local cache
//! ```
//!
//! A worker that receives only some guilds' events, or a bot that keeps
//! few members, uses a [`Resolver`] where a value may be missing from its
//! own cache: most lookups are answered locally, many of the rest by the
//! projection another process keeps, and only the remainder costs a REST
//! request (which the client coalesces with identical ones in flight).
//!
//! # In handlers
//!
//! Every handler context has a `resolve()` method that returns a
//! [`Resolver`] put together from what the bot has: its REST client, the
//! client's cache (unless it was turned off) and the external store given
//! with `external_store` on the client builder, the HTTP-mode builder or a
//! router. Command and event handlers can also take a `Resolver`
//! parameter.
//!
//! ```no_run
//! use rda::prelude::*;
//!
//! /// Shows the name of a channel
//! #[command]
//! async fn where_is(ctx: Ctx, channel: ChannelId) -> Result {
//!     // The option may be a thread too.
//!     let found = ctx.resolve().any_channel(channel).await?;
//!     ctx.reply(format!("That is #{}.", found.name())).await?;
//!     Ok(())
//! }
//! # let _ = where_is;
//! ```
//!
//! An HTTP-mode bot (features `http-mode` and `cache`) has no gateway
//! cache, so its resolver asks the external store and then Discord.

use std::fmt;
use std::sync::Arc;

use rda_cache::{Cache, CacheCommand, CacheEntity, CachedMember, ExternalStore, RoleBlock};
use rda_http::client::Http;
use rda_model::channel::{Channel, ChannelType, Thread};
use rda_model::format::{Mention, Mentionable};
use rda_model::guild::{
    Emoji, Guild, GuildChannel, GuildMember, GuildRole, GuildSticker, MemberData,
};
use rda_model::id::{ChannelId, EmojiId, GuildId, RoleId, StickerId, UserId};
use rda_model::permissions::moderation::{ModerationAction, ModerationBlock, check_moderation};
use rda_model::permissions::{
    ChannelPermissions, ChannelView, GuildView, MemberView, Permissions, RoleView, UnknownReason,
    VisibleChannel, guild_permissions,
};
use rda_model::user::User;
use rda_model::voice::VoiceState;

use crate::error::{Error, Result};
#[cfg(feature = "framework")]
use crate::interaction::ctx::State;

use rda_http::error::codes::{
    UNKNOWN_CHANNEL, UNKNOWN_MEMBER, UNKNOWN_ROLE, UNKNOWN_USER, UNKNOWN_VOICE_STATE,
};

mod memo;

#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub(crate) use memo::MemoInvalidation;
pub use memo::RestMemo;

/// `None` for an error with one of Discord's `unknown` codes. The code and
/// not the status 404 decides: "Unknown Guild" for a member says nothing
/// about the member.
fn known<T>(result: Result<T>, unknown: &[u32]) -> Result<Option<T>> {
    match result {
        Ok(found) => Ok(Some(found)),
        Err(error)
            if error
                .discord_code()
                .is_some_and(|code| unknown.contains(&code)) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// The external store given to the client, kept among its shared values
/// so every handler context can build a [`Resolver`] with it.
#[cfg(feature = "framework")]
pub(crate) struct ExternalSource(pub(crate) Arc<dyn ExternalStore>);

/// Looks guild data up along the resolver chain; see the
/// [module docs](self). Cheap to clone.
///
/// In a handler, get one with the context's `resolve()` (for example
/// [`Ctx::resolve`](crate::interaction::ctx::Ctx::resolve)), which uses
/// the client's cache and external store. Build one by hand with
/// [`new`](Self::new) where there is no context.
///
/// - The **local cache** answers first, synchronously. It is skipped for a
///   guild whose cache state is not ready (stale or suspect after a
///   failure), since its data may be wrong.
/// - The **external store**, if one is set, answers next. A miss or an
///   error there (a store that cannot be reached) goes on to REST; errors
///   are logged at `debug`.
/// - The **REST memo** ([`RestMemo`]) answers guilds, channels and
///   threads (and roles, from a remembered guild) that REST returned in
///   the last few seconds (10 by default), so a guild the local cache does
///   not hold does not cost a request on every lookup.
/// - **REST** answers last. A guild channel, thread or role fetched there
///   is offered to the local cache (`CacheCommand::FillIfAbsent`), which
///   takes it only if it has the guild and no newer data; guilds,
///   channels and threads are also put in the REST memo. Members, emojis,
///   stickers and voice states fetched there are not kept: which of them
///   the cache keeps is its policy's decision, and emojis and stickers
///   come complete with the guild and its events.
///
/// Values from the external store or REST can be as old as the time the
/// store took to write them or the request took to come back; they are the
/// right source for display and lookups, not for checks that must see the
/// latest state (fetch those directly).
///
/// # Examples
///
/// ```no_run
/// # async fn run(cache: std::sync::Arc<rda::cache::Cache>, http: rda_http::client::Http, store: std::sync::Arc<dyn rda::cache::ExternalStore>) -> rda::Result {
/// use rda::model::id::ChannelId;
/// use rda::resolve::Resolver;
///
/// let resolver = Resolver::new(http).cache(cache).external(store);
/// let channel = resolver.channel(ChannelId::new(1).unwrap()).await?;
/// println!("#{}", channel.name);
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct Resolver {
    http: Http,
    cache: Option<Arc<Cache>>,
    external: Option<Arc<dyn ExternalStore>>,
    memo: Arc<RestMemo>,
    /// Asks for several members at once, in a gateway client.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    members: Option<State<crate::members::MemberSource>>,
}

/// A member from [`Resolver::member`], from whichever source had it: the
/// local cache keeps its own compact form, the external store and REST
/// return Discord's.
///
/// Read it through [`MemberData`] (in the prelude), which every member
/// type implements, or match on the source. The methods below are the
/// same as the trait's and work without importing it.
///
/// # Examples
///
/// ```no_run
/// use rda::prelude::*;
/// use rda::resolve::AnyMember;
///
/// # async fn run(ctx: EventCtx, guild: GuildId, user: UserId) -> Result {
/// let member: AnyMember = ctx.resolve().member(guild, user).await?;
/// println!("{} has {} roles", member.display_name(), member.roles().len());
/// # Ok(()) }
/// ```
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum AnyMember {
    /// From the local cache.
    Cached(Arc<CachedMember>),
    /// From the external store or REST.
    Fetched(Box<GuildMember>),
}

impl AnyMember {
    /// The member's user ID.
    pub fn id(&self) -> UserId {
        match self {
            Self::Cached(member) => member.user_id,
            Self::Fetched(member) => member.user.id,
        }
    }

    /// The member's roles, without the @everyone role.
    pub fn roles(&self) -> &[RoleId] {
        match self {
            Self::Cached(member) => &member.roles,
            Self::Fetched(member) => &member.roles,
        }
    }

    /// The member's user: their username, avatar and so on.
    pub fn user(&self) -> Arc<User> {
        match self {
            Self::Cached(member) => member.user(),
            Self::Fetched(member) => Arc::new(member.user.clone()),
        }
    }

    /// Whether the member is a bot (or another application's user), such as
    /// to leave bots out of a count or a leaderboard.
    pub fn is_bot(&self) -> bool {
        match self {
            Self::Cached(member) => member.user().is_bot(),
            Self::Fetched(member) => member.user.is_bot(),
        }
    }

    /// The member's nickname in the guild.
    pub fn nick(&self) -> Option<&str> {
        match self {
            Self::Cached(member) => member.nick.as_deref(),
            Self::Fetched(member) => member.nick.as_deref(),
        }
    }
}

/// A channel of a guild or one of its threads, from
/// [`Resolver::any_channel`]. A [`ChannelId`] does not say which of the two
/// it is: a command option without a channel type, a pasted link and
/// `ctx.channel_id()` can all be a thread.
///
/// Match on it for the full value, or read what both have through the
/// methods.
///
/// # Examples
///
/// ```no_run
/// use rda::prelude::*;
/// use rda::resolve::AnyChannel;
///
/// # async fn run(ctx: Ctx, channel: ChannelId) -> Result {
/// let text = match ctx.resolve().any_channel(channel).await? {
///     AnyChannel::Guild(channel) => format!("#{} is a channel.", channel.name),
///     AnyChannel::Thread(thread) => {
///         format!("{} is a thread with {} members.", thread.name, thread.member_count)
///     }
/// };
/// ctx.reply(text).await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Debug)]
pub enum AnyChannel {
    /// A channel or category of a guild.
    Guild(Arc<GuildChannel>),
    /// A thread, also the post of a forum or media channel.
    Thread(Arc<Thread>),
}

impl AnyChannel {
    /// The ID of the channel or thread.
    pub fn id(&self) -> ChannelId {
        match self {
            Self::Guild(found) => found.id,
            Self::Thread(found) => found.id,
        }
    }

    /// The guild the channel or thread is in.
    pub fn guild_id(&self) -> GuildId {
        match self {
            Self::Guild(found) => found.guild_id,
            Self::Thread(found) => found.guild_id,
        }
    }

    /// The name, without a `#`.
    pub fn name(&self) -> &str {
        match self {
            Self::Guild(found) => &found.name,
            Self::Thread(found) => &found.name,
        }
    }

    /// What kind of channel or thread it is.
    pub fn kind(&self) -> ChannelType {
        match self {
            Self::Guild(found) => found.kind,
            Self::Thread(found) => found.kind,
        }
    }

    /// The category of a channel, if it is in one, or the channel a thread
    /// was started in.
    pub fn parent_id(&self) -> Option<ChannelId> {
        match self {
            Self::Guild(found) => found.parent_id,
            Self::Thread(found) => found.parent_id,
        }
    }

    /// Whether it is a thread. Sending messages there needs
    /// [`SEND_MESSAGES_IN_THREADS`](Permissions::SEND_MESSAGES_IN_THREADS)
    /// instead of [`SEND_MESSAGES`](Permissions::SEND_MESSAGES).
    pub fn is_thread(&self) -> bool {
        matches!(self, Self::Thread(_))
    }

    /// The channel, or `None` for a thread.
    pub fn as_guild(&self) -> Option<&Arc<GuildChannel>> {
        match self {
            Self::Guild(found) => Some(found),
            Self::Thread(_) => None,
        }
    }

    /// The thread, or `None` for a channel.
    pub fn as_thread(&self) -> Option<&Arc<Thread>> {
        match self {
            Self::Guild(_) => None,
            Self::Thread(found) => Some(found),
        }
    }

    fn is_voice(&self) -> bool {
        self.kind().is_voice_based()
    }
}

impl Mentionable for AnyChannel {
    fn to_mention(&self) -> Mention {
        self.id().to_mention()
    }
}

impl MemberData for AnyMember {
    fn id(&self) -> UserId {
        AnyMember::id(self)
    }

    fn roles(&self) -> &[RoleId] {
        AnyMember::roles(self)
    }

    fn nick(&self) -> Option<&str> {
        AnyMember::nick(self)
    }

    fn joined_at(&self) -> Option<rda_model::timestamp::Timestamp> {
        match self {
            Self::Cached(member) => member.joined_at,
            Self::Fetched(member) => member.joined_at,
        }
    }

    fn communication_disabled_until(&self) -> Option<rda_model::timestamp::Timestamp> {
        match self {
            Self::Cached(member) => member.communication_disabled_until,
            Self::Fetched(member) => member.communication_disabled_until,
        }
    }

    fn display_name(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Self::Cached(member) => member.display_name(),
            Self::Fetched(member) => member.display_name(),
        }
    }

    fn avatar(&self) -> Option<&rda_model::image_hash::ImageHash> {
        match self {
            Self::Cached(member) => member.avatar.as_ref(),
            Self::Fetched(member) => member.avatar.as_ref(),
        }
    }

    fn display_avatar_url(&self, guild: GuildId) -> rda_model::cdn::CdnUrl {
        match self {
            Self::Cached(member) => member.display_avatar_url(guild),
            Self::Fetched(member) => member.display_avatar_url(guild),
        }
    }

    fn premium_since(&self) -> Option<rda_model::timestamp::Timestamp> {
        match self {
            Self::Cached(member) => member.premium_since,
            Self::Fetched(member) => member.premium_since,
        }
    }

    fn is_pending(&self) -> bool {
        match self {
            Self::Cached(member) => member.pending,
            Self::Fetched(member) => member.pending,
        }
    }
}

impl From<&AnyMember> for UserId {
    /// The ID of the member's user.
    fn from(member: &AnyMember) -> Self {
        member.id()
    }
}

impl rda_model::format::Mentionable for AnyMember {
    fn to_mention(&self) -> rda_model::format::Mention {
        self.id().mention()
    }
}

impl Resolver {
    /// A resolver that asks Discord through `http`; add the local cache
    /// with [`cache`](Self::cache) and a store with
    /// [`external`](Self::external). It remembers REST answers in a
    /// default [`RestMemo`] of its own, shared by its clones; see
    /// [`memo`](Self::memo).
    pub fn new(http: Http) -> Self {
        Self {
            http,
            cache: None,
            external: None,
            memo: Arc::new(RestMemo::default()),
            #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
            members: None,
        }
    }

    /// Asks `cache` first.
    #[must_use]
    pub fn cache(mut self, cache: Arc<Cache>) -> Self {
        self.cache = Some(cache);
        self
    }

    /// Asks `store` after the local cache and before REST.
    #[must_use]
    pub fn external(mut self, store: Arc<dyn ExternalStore>) -> Self {
        self.external = Some(store);
        self
    }

    /// Remembers REST answers in `memo`, which other resolvers can share,
    /// instead of this resolver's own. Expiry is measured on the clock of
    /// the REST client.
    #[must_use]
    pub fn memo(mut self, memo: Arc<RestMemo>) -> Self {
        self.memo = memo;
        self
    }

    /// The resolver of the handler context `ctx`: its REST client, plus the
    /// client's cache, external store and REST memo when the context's
    /// shared values hold them.
    #[cfg(feature = "framework")]
    pub(crate) fn from_context(ctx: &(impl crate::context::Context + ?Sized)) -> Self {
        let cache = ctx.state::<Arc<Cache>>().ok();
        let external = ctx.state::<ExternalSource>().ok();
        let memo = ctx.state::<RestMemo>().ok();
        Self {
            http: ctx.http().clone(),
            cache: cache.map(|cache| Arc::clone(&*cache)),
            external: external.map(|source| Arc::clone(&source.0.0)),
            memo: memo.map_or_else(|| Arc::new(RestMemo::default()), |memo| memo.0),
            #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
            members: ctx.state().ok(),
        }
    }

    /// The resolver of a client with these shared values, outside a handler.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn from_states(http: Http, states: &crate::interaction::ctx::States) -> Self {
        let cache = states.get::<Arc<Cache>>().ok();
        let external = states.get::<ExternalSource>().ok();
        let memo = states.get::<RestMemo>().ok();
        Self {
            http,
            cache: cache.map(|cache| Arc::clone(&*cache)),
            external: external.map(|source| Arc::clone(&source.0.0)),
            memo: memo.map_or_else(|| Arc::new(RestMemo::default()), |memo| memo.0),
            members: None,
        }
    }

    /// The guild's metadata with its roles, emojis and stickers, the same
    /// from every source: a cached guild has them filled in from the
    /// cache's role, emoji and sticker maps (see
    /// [`GuildStructure::to_guild`](rda_cache::GuildStructure::to_guild)),
    /// which clones them; to look up a single role, [`role`](Self::role)
    /// is cheaper.
    ///
    /// # Errors
    ///
    /// The REST error when no earlier source has the guild and Discord's
    /// answer is an error (for example `404` for a guild the bot is not
    /// in).
    pub async fn guild(&self, guild: GuildId) -> Result<Arc<Guild>> {
        if let Some(found) = self.local(guild, |cache| cache.structure().to_guild()) {
            return Ok(Arc::new(found));
        }
        if let Some(found) = self.ask("guild", |store| store.guild(guild)).await {
            return Ok(Arc::new(found));
        }
        if let Some(found) = self.memo.guild(guild, self.now()) {
            return Ok(found);
        }
        self.fetch_guild(guild).await
    }

    /// The guild from Discord, whoever else has it, remembered in the memo.
    async fn fetch_guild(&self, guild: GuildId) -> Result<Arc<Guild>> {
        let ticket = self.memo.start(memo::Fetching::Guild(guild));
        let fetched = self.http.api().get_guild(guild).await?;
        // `GET /guilds/{id}` answers with the guild and optional counts; the
        // guild's fields are the same.
        let mut json = rda_model::json::to_vec(&fetched).map_err(|error| {
            Error::internal(format!("cannot re-encode a fetched guild: {error}"))
        })?;
        let found: Guild = rda_model::json::from_slice(&mut json).map_err(|error| {
            Error::internal(format!("cannot read a fetched guild as a guild: {error}"))
        })?;
        let found = Arc::new(found);
        self.memo
            .remember_guild(&ticket, Arc::clone(&found), self.now());
        Ok(found)
    }

    /// A guild channel (not a thread or DM channel). Where the ID may also
    /// be a thread, use [`any_channel`](Self::any_channel).
    ///
    /// # Errors
    ///
    /// The REST error when no earlier source has the channel and Discord's
    /// answer is an error; an internal error when the channel is not a
    /// guild channel.
    pub async fn channel(&self, channel: ChannelId) -> Result<Arc<GuildChannel>> {
        if let Some(cache) = &self.cache
            && let Some(guild) = cache.guild_of_channel(channel)
            && let Some(found) =
                self.local(guild, |cached| match cached.structure().channel(channel) {
                    Some(rda_cache::CachedChannel::Visible(found)) => Some(Arc::clone(found)),
                    _ => None,
                })
        {
            return Ok(found);
        }
        if let Some(found) = self.ask("channel", |store| store.channel(channel)).await {
            return Ok(Arc::new(found));
        }
        match self.fetch_place(channel).await? {
            AnyChannel::Guild(found) => Ok(found),
            AnyChannel::Thread(_) => Err(Error::internal(format!(
                "channel {channel} is a thread; `any_channel` finds both"
            ))),
        }
    }

    /// The channel or thread `channel` of a guild: for an ID that may be
    /// either, as most channel IDs from users and from
    /// `ctx.channel_id()` are.
    ///
    /// # Errors
    ///
    /// The REST error when no earlier source has it and Discord's answer is
    /// an error (`404` for one that does not exist, `403` for one the bot
    /// cannot see); an internal error when it is a DM.
    pub async fn any_channel(&self, channel: ChannelId) -> Result<AnyChannel> {
        if let Some(cache) = &self.cache
            && let Some(guild) = cache.guild_of_channel(channel)
            && let Some(found) =
                self.local(guild, |cached| match cached.structure().channel(channel) {
                    Some(rda_cache::CachedChannel::Visible(found)) => {
                        Some(AnyChannel::Guild(Arc::clone(found)))
                    }
                    _ => cached.thread(channel).map(AnyChannel::Thread),
                })
        {
            return Ok(found);
        }
        if let Some(found) = self.ask("channel", |store| store.channel(channel)).await {
            return Ok(AnyChannel::Guild(Arc::new(found)));
        }
        if let Some(found) = self.ask("thread", |store| store.thread(channel)).await {
            return Ok(AnyChannel::Thread(Arc::new(found)));
        }
        self.fetch_place(channel).await
    }

    /// A role of `guild`.
    ///
    /// # Errors
    ///
    /// The REST error when no earlier source has the role and Discord's
    /// answer is an error.
    pub async fn role(&self, guild: GuildId, role: RoleId) -> Result<Arc<GuildRole>> {
        if let Some(found) = self.local(guild, |cached| cached.structure().role(role).cloned()) {
            return Ok(found);
        }
        if let Some(found) = self.ask("role", |store| store.role(guild, role)).await {
            return Ok(Arc::new(found));
        }
        if let Some(found) = self
            .memo
            .guild(guild, self.now())
            .and_then(|found| found.roles.iter().find(|found| found.id == role).cloned())
        {
            return Ok(Arc::new(found));
        }
        let found = self.http.api().get_guild_role(guild, role).await?;
        self.fill(CacheEntity::role(guild, found.clone()));
        Ok(Arc::new(found))
    }

    /// The member `user` of `guild`.
    ///
    /// Members fetched from the external store or REST are not added to the
    /// local cache: which members it keeps is its policy's decision.
    ///
    /// # Errors
    ///
    /// The REST error when no earlier source has the member and Discord's
    /// answer is an error (`404` when the user is not a member).
    pub async fn member(&self, guild: GuildId, user: UserId) -> Result<AnyMember> {
        if let Some(found) = self.local(guild, |cached| cached.member(user)) {
            return Ok(AnyMember::Cached(found));
        }
        if let Some(found) = self.ask("member", |store| store.member(guild, user)).await {
            return Ok(AnyMember::Fetched(Box::new(found)));
        }
        let found = self.http.api().get_guild_member(guild, user).await?;
        Ok(AnyMember::Fetched(Box::new(found)))
    }

    /// The member `user` of `guild`, or `None` when they are not in it (any
    /// more): [`member`](Self::member) with a missing member as an answer
    /// instead of an error.
    ///
    /// Prefer it to `member(..).await.ok()`, which also takes an outage for
    /// "has left".
    ///
    /// # Errors
    ///
    /// The REST error when Discord answers with anything but "Unknown
    /// Member" or "Unknown User".
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// # async fn run(ctx: Ctx, user: UserId) -> Result {
    /// let text = match ctx.resolve().find_member(ctx.guild_id()?, user).await? {
    ///     Some(member) => format!("{} has {} roles.", member.display_name(), member.roles().len()),
    ///     None => "They left the server.".to_owned(),
    /// };
    /// ctx.reply(text).await?;
    /// # Ok(()) }
    /// ```
    pub async fn find_member(&self, guild: GuildId, user: UserId) -> Result<Option<AnyMember>> {
        known(
            self.member(guild, user).await,
            &[UNKNOWN_MEMBER, UNKNOWN_USER],
        )
    }

    /// The guild channel `channel`, or `None` when it does not exist (any
    /// more); otherwise as [`channel`](Self::channel).
    ///
    /// # Errors
    ///
    /// As for [`channel`](Self::channel), except for "Unknown Channel". A
    /// channel the bot cannot see is an error too: it exists.
    pub async fn find_channel(&self, channel: ChannelId) -> Result<Option<Arc<GuildChannel>>> {
        known(self.channel(channel).await, &[UNKNOWN_CHANNEL])
    }

    /// The channel or thread `channel`, or `None` when it does not exist
    /// (any more); otherwise as [`any_channel`](Self::any_channel).
    ///
    /// # Errors
    ///
    /// As for [`any_channel`](Self::any_channel), except for "Unknown
    /// Channel". One the bot cannot see is an error too: it exists.
    pub async fn find_any_channel(&self, channel: ChannelId) -> Result<Option<AnyChannel>> {
        known(self.any_channel(channel).await, &[UNKNOWN_CHANNEL])
    }

    /// The role `role` of `guild`, or `None` when it does not exist (any
    /// more); otherwise as [`role`](Self::role).
    ///
    /// # Errors
    ///
    /// The REST error when Discord answers with anything but "Unknown Role".
    pub async fn find_role(&self, guild: GuildId, role: RoleId) -> Result<Option<Arc<GuildRole>>> {
        known(self.role(guild, role).await, &[UNKNOWN_ROLE])
    }

    /// The user `user`, or `None` when there is no such user; otherwise as
    /// [`user`](Self::user). A deleted account is still a user.
    ///
    /// # Errors
    ///
    /// The REST error when Discord answers with anything but "Unknown User".
    pub async fn find_user(&self, user: UserId) -> Result<Option<Arc<User>>> {
        known(self.user(user).await, &[UNKNOWN_USER])
    }

    /// Those of `users` who are members of `guild`, in the same order and
    /// each once; the others are left out.
    ///
    /// The members nobody has are asked for over the gateway, a hundred in
    /// one request, so this is the way to look up a long list. One
    /// missing member is fetched over REST. Without a gateway (in HTTP mode
    /// or a worker), or when it does not answer, all of them are, one after
    /// the other. No intent is needed.
    ///
    /// # Errors
    ///
    /// The REST error when Discord answers with anything but "Unknown
    /// Member" or "Unknown User".
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// # async fn run(ctx: Ctx, users: Vec<UserId>) -> Result {
    /// let members = ctx.resolve().members(ctx.guild_id()?, users).await?;
    /// for member in &members {
    ///     println!("{} has {} roles", member.display_name(), member.roles().len());
    /// }
    /// # Ok(()) }
    /// ```
    pub async fn members(
        &self,
        guild: GuildId,
        users: impl IntoIterator<Item = UserId>,
    ) -> Result<Vec<AnyMember>> {
        let mut seen = std::collections::HashSet::new();
        let users: Vec<UserId> = users
            .into_iter()
            .filter(|user| seen.insert(*user))
            .collect();
        let mut found = std::collections::HashMap::with_capacity(users.len());
        let mut missing = Vec::new();
        for &user in &users {
            if let Some(member) = self.local(guild, |cached| cached.member(user)) {
                found.insert(user, AnyMember::Cached(member));
            } else if let Some(member) = self.ask("member", |store| store.member(guild, user)).await
            {
                found.insert(user, AnyMember::Fetched(Box::new(member)));
            } else {
                missing.push(user);
            }
        }
        #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
        if missing.len() > 1 {
            missing = self.request_members(guild, missing, &mut found).await;
        }
        for user in missing {
            match self.http.api().get_guild_member(guild, user).await {
                Ok(member) => {
                    found.insert(user, AnyMember::Fetched(Box::new(member)));
                }
                Err(error) if matches!(error.code(), Some(UNKNOWN_MEMBER | UNKNOWN_USER)) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(users.iter().filter_map(|user| found.remove(user)).collect())
    }

    /// Asks for `users` over the gateway, puts the members into `found` and
    /// returns those there was no answer for.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    async fn request_members(
        &self,
        guild: GuildId,
        users: Vec<UserId>,
        found: &mut std::collections::HashMap<UserId, AnyMember>,
    ) -> Vec<UserId> {
        // discord: developers/events/gateway-events.mdx, "Request Guild
        // Members" (`user_ids`: at most 100).
        const AT_ONCE: usize = 100;

        let Some(source) = &self.members else {
            return users;
        };
        for (index, some) in users.chunks(AT_ONCE).enumerate() {
            let request = crate::members::MemberRequest::users(guild, some.iter().copied());
            match crate::members::request(source, request).await {
                Ok(answer) => found.extend(answer.members().map(|member| {
                    let member = Box::new(member.clone());
                    (member.user.id, AnyMember::Fetched(member))
                })),
                Err(error) => {
                    tracing::debug!(%error, "the gateway did not answer a member request");
                    return users[index * AT_ONCE..].to_vec();
                }
            }
        }
        Vec::new()
    }

    /// A thread, active or archived.
    ///
    /// The local cache answers for the threads it keeps (active ones, and
    /// archived ones while Discord keeps sending them); a thread fetched
    /// over REST is offered to it, which takes it only if it knows the
    /// guild and can see the thread's parent channel.
    ///
    /// # Errors
    ///
    /// The REST error when no earlier source has the thread and Discord's
    /// answer is an error (`404` for an unknown channel, `403` for a
    /// private thread the bot cannot see); an internal error when the
    /// channel is not a thread.
    pub async fn thread(&self, thread: ChannelId) -> Result<Arc<Thread>> {
        if let Some(cache) = &self.cache
            && let Some(guild) = cache.guild_of_channel(thread)
            && let Some(found) = self.local(guild, |cached| cached.thread(thread))
        {
            return Ok(found);
        }
        if let Some(found) = self.ask("thread", |store| store.thread(thread)).await {
            return Ok(Arc::new(found));
        }
        match self.fetch_place(thread).await? {
            AnyChannel::Thread(found) => Ok(found),
            AnyChannel::Guild(_) => {
                Err(Error::internal(format!("channel {thread} is not a thread")))
            }
        }
    }

    /// A custom emoji of `guild`.
    ///
    /// An emoji fetched over REST is not added to the local cache: the
    /// cache gets a guild's emojis complete with the guild and keeps them
    /// current from their events, so one it lacks was either removed by
    /// its emoji sweep on purpose or is not in the guild.
    ///
    /// # Errors
    ///
    /// The REST error when no earlier source has the emoji and Discord's
    /// answer is an error (`404` when the guild has no such emoji).
    pub async fn emoji(&self, guild: GuildId, emoji: EmojiId) -> Result<Arc<Emoji>> {
        if let Some(found) = self.local(guild, |cached| cached.structure().emoji(emoji).cloned()) {
            return Ok(found);
        }
        if let Some(found) = self.ask("emoji", |store| store.emoji(guild, emoji)).await {
            return Ok(Arc::new(found));
        }
        let found = self.http.api().get_guild_emoji(guild, emoji).await?;
        Ok(Arc::new(found))
    }

    /// A sticker of `guild`.
    ///
    /// Like [`emoji`](Self::emoji), a sticker fetched over REST is not
    /// added to the local cache.
    ///
    /// # Errors
    ///
    /// The REST error when no earlier source has the sticker and Discord's
    /// answer is an error (`404` when the guild has no such sticker).
    pub async fn sticker(&self, guild: GuildId, sticker: StickerId) -> Result<Arc<GuildSticker>> {
        if let Some(found) =
            self.local(guild, |cached| cached.structure().sticker(sticker).cloned())
        {
            return Ok(found);
        }
        if let Some(found) = self
            .ask("sticker", |store| store.sticker(guild, sticker))
            .await
        {
            return Ok(Arc::new(found));
        }
        let found = self.http.api().get_guild_sticker(guild, sticker).await?;
        Ok(Arc::new(found))
    }

    /// The user `user`, in any guild or none.
    ///
    /// The local cache answers for the users it keeps (those with at least
    /// one cached membership, so by default the bot itself); otherwise
    /// Discord is asked (`GET /users/{id}`), which knows every user. The
    /// external store is not asked: it keeps guild data, not users. A user
    /// fetched over REST is not added to the local cache, which keeps
    /// users only with their memberships.
    ///
    /// Lower-level equivalent: [`Api::get_user`](rda_http::client::Api::get_user).
    ///
    /// # Errors
    ///
    /// The REST error when the cache does not have the user and Discord's
    /// answer is an error (`404` for an unknown user, error code 10013).
    pub async fn user(&self, user: UserId) -> Result<Arc<User>> {
        if let Some(found) = self.cache.as_ref().and_then(|cache| cache.user(user)) {
            return Ok(found);
        }
        Ok(Arc::new(self.http.api().get_user(user).await?))
    }

    /// The voice state of `user` in `guild`, or `None` when the user is
    /// not in a voice channel there.
    ///
    /// The local cache answers for the voice states it keeps (the bot's
    /// own always, every member's with the voice state cache policy), the
    /// external store for the ones it keeps; a miss in either says nothing
    /// about whether the user is in voice, so Discord is asked next. A
    /// voice state fetched over REST is not added to the local cache,
    /// whose policy decides which voice states it keeps.
    ///
    /// # Errors
    ///
    /// The REST error when no earlier source has the voice state and
    /// Discord's answer is an error other than "unknown voice state" (for
    /// example `403` when the user is in a channel the bot may not
    /// connect to).
    pub async fn voice_state(
        &self,
        guild: GuildId,
        user: UserId,
    ) -> Result<Option<Arc<VoiceState>>> {
        if let Some(found) = self.local(guild, |cached| cached.voice_state(user)) {
            return Ok(Some(found));
        }
        if let Some(found) = self
            .ask("voice state", |store| store.voice_state(guild, user))
            .await
        {
            return Ok(Some(Arc::new(found)));
        }
        match self.http.api().get_voice_state(guild, user).await {
            Ok(found) => Ok(Some(Arc::new(found))),
            // discord: discord-api-docs topics/opcodes-and-status-codes
            // (JSON error code 10065, "Unknown voice state")
            Err(error) if error.code() == Some(UNKNOWN_VOICE_STATE) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// The permissions of member `user` in channel or thread `channel` of
    /// `guild`: the guild's base permissions from the member's roles, then
    /// the channel's overwrites (`@everyone`, the member's roles, the
    /// member), with the owner and `ADMINISTRATOR` holding every
    /// permission, a timed-out member keeping only View Channel and Read
    /// Message History, and the implicit rules (no View Channel means
    /// nothing; a thread uses its parent's overwrites; a private thread
    /// needs membership or Manage Threads). Whether a timeout is still
    /// running is read from the clock of the REST client, the client's
    /// clock in a handler.
    ///
    /// Writing in a thread needs
    /// [`SEND_MESSAGES_IN_THREADS`](Permissions::SEND_MESSAGES_IN_THREADS).
    /// The answer for a thread still has the parent's
    /// [`SEND_MESSAGES`](Permissions::SEND_MESSAGES), as in Discord's own
    /// data, but there it says nothing about the thread.
    ///
    /// Every piece comes from the resolver chain: the member, the guild's
    /// roles and owner, the channel (and a thread's parent) from the local
    /// cache when it has them, else the external store, else REST. When the
    /// cache has everything (a cached member in a ready guild) no request
    /// is made. A private thread's membership of someone other than the
    /// bot is asked of Discord, and so is the member's voice state in a
    /// voice channel they cannot connect to (it decides Set Voice Channel
    /// Status) when no source has it.
    ///
    /// For the user of an interaction in its own channel,
    /// `Ctx::user_permissions` reads the same answer from the payload
    /// without any lookup.
    ///
    /// # Errors
    ///
    /// The REST error when a piece no earlier source has cannot be
    /// fetched: `404` when the user is not a member of the guild or the
    /// channel does not exist, `403` when the bot cannot see the channel.
    /// An internal error when `channel` is not a channel or thread of
    /// `guild`, or Discord's data lacks what the computation needs (a
    /// thread without a parent, a guild without its `@everyone` role).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// # async fn run(ctx: EventCtx, guild: GuildId, user: UserId, channel: ChannelId) -> Result {
    /// let permissions = ctx.resolve().permissions_in(guild, user, channel).await?;
    /// if permissions.contains(Permissions::READ_MESSAGE_HISTORY) {
    ///     println!("{} can read back in {}", user.mention(), channel.mention());
    /// }
    /// # Ok(()) }
    /// ```
    pub async fn permissions_in(
        &self,
        guild: GuildId,
        user: UserId,
        channel: ChannelId,
    ) -> Result<Permissions> {
        let member = self.member(guild, user).await?;
        self.permissions_of(guild, &member, channel).await
    }

    /// [`permissions_in`](Self::permissions_in) of a member who is at hand.
    pub(crate) async fn permissions_of(
        &self,
        guild: GuildId,
        member: &impl MemberData,
        channel: ChannelId,
    ) -> Result<Permissions> {
        let now = self.http.clock().wall();
        let view = MemberView::new(member.id(), member.roles())
            .timed_out_until(member.communication_disabled_until());
        if let Some(found) = self.cached_permissions(guild, channel, now, view).await {
            return Ok(found);
        }
        self.fetched_permissions(guild, channel, now, view).await
    }

    /// What the roles of `member` allow in the whole server `guild`, without
    /// the exceptions that channels make. The owner has every permission, and
    /// a timeout leaves almost none.
    ///
    /// # Errors
    ///
    /// Those of [`guild`](Self::guild), and an internal error when Discord's
    /// data lacks the `@everyone` role.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// # async fn run(ctx: EventCtx, guild: GuildId, user: UserId) -> Result {
    /// let member = ctx.resolve().member(guild, user).await?;
    /// let permissions = ctx.resolve().permissions(guild, &member).await?;
    /// if permissions.contains(Permissions::MANAGE_GUILD) {
    ///     println!("{} may change the settings", user.mention());
    /// }
    /// # Ok(()) }
    /// ```
    pub async fn permissions(&self, guild: GuildId, member: &AnyMember) -> Result<Permissions> {
        let now = self.http.clock().wall();
        let view = MemberView::new(member.id(), member.roles())
            .timed_out_until(MemberData::communication_disabled_until(member));
        if let Some(cache) = &self.cache
            && let Ok(found) = cache.permissions(guild, &view, now)
        {
            return Ok(found);
        }
        let found = self.guild(guild).await?;
        guild_permissions(&RolesOnly(&found), &view, now)
            .map_err(|reason| Error::internal(format!("cannot tell the permissions: {reason:?}")))
    }

    /// Whether `member` could give `role` of `guild` to others themselves:
    /// `None` if nothing stands in the way, otherwise the first
    /// [`RoleBlock`]. Ask it whenever someone chooses a role that the bot will
    /// give, as [`check_role_choice`](crate::helpers::roles::check_role_choice)
    /// does; see there for why.
    ///
    /// The cache answers when it has the guild
    /// ([`Cache::role_block_for`]), else the external store or Discord.
    ///
    /// # Errors
    ///
    /// Those of [`guild`](Self::guild), and an internal error when Discord's
    /// data lacks the `@everyone` role.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// # async fn run(ctx: EventCtx, guild: GuildId, user: UserId, role: RoleId) -> Result {
    /// let resolver = ctx.resolve();
    /// let member = resolver.member(guild, user).await?;
    /// if let Some(block) = resolver.role_block_for(guild, &member, role).await? {
    ///     println!("{} cannot give the role: {block}", user.mention());
    /// }
    /// # Ok(()) }
    /// ```
    pub async fn role_block_for(
        &self,
        guild: GuildId,
        member: &(impl MemberData + ?Sized),
        role: RoleId,
    ) -> Result<Option<RoleBlock>> {
        let view = MemberView::new(member.id(), member.roles())
            .timed_out_until(member.communication_disabled_until());
        let now = self.http.clock().wall();
        if let Some(cache) = &self.cache
            && let Ok(found) = cache.role_block_for(guild, &view, role, now)
        {
            return Ok(found);
        }
        self.role_block_of(guild, |guild| {
            RoleBlock::in_guild_for(guild, &view, role, now)
        })
        .await
    }

    /// Whether the bot can give `role` of `guild` to members: `None` if
    /// nothing stands in the way, otherwise the first [`RoleBlock`].
    ///
    /// The cache answers when it has the guild and the bot's membership
    /// ([`Cache::role_block_for_bot`]), else the external store or Discord.
    ///
    /// # Errors
    ///
    /// Those of [`guild`](Self::guild) and [`member`](Self::member), and an
    /// internal error when Discord's data lacks the `@everyone` role.
    pub async fn role_block_for_bot(
        &self,
        guild: GuildId,
        role: RoleId,
    ) -> Result<Option<RoleBlock>> {
        let now = self.http.clock().wall();
        if let Some(cache) = &self.cache
            && let Ok(found) = cache.role_block_for_bot(guild, role, now)
        {
            return Ok(found);
        }
        let bot = self.member(guild, self.bot_id().await?).await?;
        let view = MemberView::new(bot.id(), bot.roles())
            .timed_out_until(MemberData::communication_disabled_until(&bot));
        self.role_block_of(guild, |guild| {
            RoleBlock::in_guild_for_bot(guild, &view, role, now)
        })
        .await
    }

    /// Whether `actor` may do `action` to `target` in `guild`: `None` if
    /// nothing stands in the way, otherwise the first [`ModerationBlock`]. For
    /// the moderator who used a command, whom Discord does not check;
    /// [`check_target`](crate::helpers::moderation::check_target) asks this
    /// and [`moderation_block_for_bot`](Self::moderation_block_for_bot) and
    /// words the answer.
    ///
    /// The cache answers when it has the guild ([`Cache::moderation_by`]),
    /// else the external store or Discord.
    ///
    /// # Errors
    ///
    /// Those of [`guild`](Self::guild), and an internal error when Discord's
    /// data lacks the `@everyone` role.
    pub async fn moderation_block_for(
        &self,
        guild: GuildId,
        actor: &(impl MemberData + ?Sized),
        target: &(impl MemberData + ?Sized),
        action: ModerationAction,
    ) -> Result<Option<ModerationBlock>> {
        let (actor, target) = (member_view(actor), member_view(target));
        let now = self.http.clock().wall();
        if let Some(cache) = &self.cache
            && let Ok(found) = cache.moderation_by(guild, &actor, &target, action, now)
        {
            return Ok(found);
        }
        self.fetched_moderation(guild, &actor, &target, action, now)
            .await
    }

    /// Whether the bot may do `action` to `target` in `guild`: as
    /// [`moderation_block_for`](Self::moderation_block_for) for its own
    /// membership.
    ///
    /// The cache answers when it has the guild and the bot's membership
    /// ([`Cache::moderation_by_bot`]), else the external store or Discord.
    ///
    /// # Errors
    ///
    /// Those of [`guild`](Self::guild) and [`member`](Self::member), and an
    /// internal error when Discord's data lacks the `@everyone` role.
    pub async fn moderation_block_for_bot(
        &self,
        guild: GuildId,
        target: &(impl MemberData + ?Sized),
        action: ModerationAction,
    ) -> Result<Option<ModerationBlock>> {
        let target = member_view(target);
        let now = self.http.clock().wall();
        if let Some(cache) = &self.cache
            && let Ok(found) = cache.moderation_by_bot(guild, &target, action, now)
        {
            return Ok(found);
        }
        let bot = self.member(guild, self.bot_id().await?).await?;
        self.fetched_moderation(guild, &member_view(&bot), &target, action, now)
            .await
    }

    /// The moderation rules with `guild` from the store, the memo or Discord.
    async fn fetched_moderation(
        &self,
        guild: GuildId,
        actor: &MemberView<'_>,
        target: &MemberView<'_>,
        action: ModerationAction,
        now: rda_base::time::Wall,
    ) -> Result<Option<ModerationBlock>> {
        let mut found = self.guild(guild).await?;
        // A role the copy does not know may be a new one above the actor's.
        let knows = |id: &RoleId| found.roles.iter().any(|role| role.id == *id);
        if !actor.roles.iter().chain(target.roles).all(knows) {
            found = self.fetch_guild(guild).await?;
        }
        check_moderation(&RolesOnly(&found), actor, target, action, now)
            .map_err(|reason| Error::internal(format!("cannot check the member: {reason:?}")))
    }

    /// Asks `judge` about `guild` from the store, the memo or Discord. A role
    /// one of them does not know may be a new one, so Discord has the last
    /// word on it.
    async fn role_block_of(
        &self,
        guild: GuildId,
        judge: impl Fn(&Guild) -> std::result::Result<Option<RoleBlock>, UnknownReason>,
    ) -> Result<Option<RoleBlock>> {
        let judge = |guild: &Guild| {
            judge(guild)
                .map_err(|reason| Error::internal(format!("cannot check the role: {reason:?}")))
        };
        let known = self.guild(guild).await?;
        match judge(&known)? {
            Some(RoleBlock::Unknown) => {
                let fetched = self.fetch_guild(guild).await?;
                judge(&fetched)
            }
            block => Ok(block),
        }
    }

    /// The bot's own user ID: from the cache, else asked of Discord once.
    pub(crate) async fn bot_id(&self) -> Result<UserId> {
        let cached = self
            .cache
            .as_ref()
            .and_then(|cache| cache.current_user_id());
        if let Some(bot) = cached.or_else(|| self.memo.bot()) {
            return Ok(bot);
        }
        let bot = self.http.api().get_my_user().await?.id;
        self.memo.remember_bot(bot);
        Ok(bot)
    }

    /// [`permissions_in`](Self::permissions_in) from the local cache alone,
    /// if it knows enough; `None` sends the caller to the other sources.
    async fn cached_permissions(
        &self,
        guild: GuildId,
        channel: ChannelId,
        now: rda_base::time::Wall,
        view: MemberView<'_>,
    ) -> Option<Permissions> {
        let user = view.user_id;
        let cache = self.cache.as_ref()?;
        let cached = self.local(guild, |cached| Some(cached.voice_state(user)))?;
        let voice = cached.as_ref().and_then(|state| state.channel_id);
        let found = cache
            .permissions_in(guild, &view.in_voice(voice), channel, now)
            .known()?;
        let is_voice = self
            .local(guild, |cached| match cached.structure().channel(channel) {
                Some(rda_cache::CachedChannel::Visible(found)) => Some(found.kind.is_voice_based()),
                _ => None,
            })
            .unwrap_or(false);
        if voice.is_some() || !needs_voice_state(is_voice, found) {
            return Some(found);
        }
        // Not connected as far as the cache knows; ask the other sources.
        let voice = self.voice_channel(guild, user).await;
        cache
            .permissions_in(guild, &view.in_voice(voice), channel, now)
            .known()
    }

    /// [`permissions_in`](Self::permissions_in) from what the resolver
    /// chain gives for each piece.
    async fn fetched_permissions(
        &self,
        guild: GuildId,
        channel: ChannelId,
        now: rda_base::time::Wall,
        view: MemberView<'_>,
    ) -> Result<Permissions> {
        let user = view.user_id;
        let found_guild = self.guild(guild).await?;
        let place = self.any_channel(channel).await?;
        let parent = match &place {
            AnyChannel::Guild(found) if found.guild_id == guild => None,
            AnyChannel::Thread(found) if found.guild_id == guild => match found.parent_id {
                Some(parent) => Some(self.channel(parent).await?),
                None => None,
            },
            _ => {
                return Err(Error::internal(format!(
                    "channel {channel} is not in guild {guild}"
                )));
            }
        };
        let mut fetched = FetchedView {
            guild: &found_guild,
            place: &place,
            parent: parent.as_deref(),
            thread_member: None,
        };
        let mut voice = None;
        let mut asked_voice = false;
        let mut asked_membership = false;
        loop {
            match rda_model::permissions::permissions_in(
                &fetched,
                &view.in_voice(voice),
                channel,
                now,
            ) {
                ChannelPermissions::Known(found) => {
                    if !asked_voice && needs_voice_state(place.is_voice(), found) {
                        asked_voice = true;
                        voice = self.voice_channel(guild, user).await;
                        if voice.is_some() {
                            continue;
                        }
                    }
                    return Ok(found);
                }
                ChannelPermissions::Unknown(UnknownReason::ThreadMembershipMissing)
                    if !asked_membership =>
                {
                    asked_membership = true;
                    fetched.thread_member = Some(self.thread_member(channel, user).await?);
                }
                unknown => {
                    return Err(Error::internal(format!(
                        "the permissions of user {user} in channel {channel} cannot be computed \
                         from Discord's data ({unknown:?})"
                    )));
                }
            }
        }
    }

    /// Channel or thread `channel` from the REST memo, else from Discord:
    /// a fetched one is offered to the local cache and remembered.
    async fn fetch_place(&self, channel: ChannelId) -> Result<AnyChannel> {
        if let Some(found) = self.memo.place(channel, self.now()) {
            return Ok(found);
        }
        let ticket = self.memo.start(memo::Fetching::Place(channel));
        let found = match self.http.api().get_channel(channel).await? {
            Channel::Guild(found) => {
                self.fill(CacheEntity::Channel(Box::new(found.clone())));
                AnyChannel::Guild(Arc::new(found))
            }
            Channel::Thread(found) => {
                self.fill(CacheEntity::Thread(Box::new(found.clone())));
                AnyChannel::Thread(Arc::new(found))
            }
            _ => {
                return Err(Error::internal(format!(
                    "channel {channel} is not a guild channel or thread"
                )));
            }
        };
        self.memo
            .remember_place(&ticket, channel, found.clone(), self.now());
        Ok(found)
    }

    /// Now on the REST client's clock, for the REST memo.
    fn now(&self) -> rda_base::time::Mono {
        self.http.clock().mono()
    }

    /// Whether `user` joined thread `thread`, asked of Discord.
    async fn thread_member(&self, thread: ChannelId, user: UserId) -> Result<bool> {
        match self.http.api().get_thread_member(thread, user).await {
            Ok(_) => Ok(true),
            // discord: developers/resources/channel.mdx, "Get Thread
            // Member": a 404 when the user is not a member of the thread.
            Err(error) if error.status() == Some(404) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    /// The voice channel `user` is connected to in `guild`, if any source
    /// knows it; a source that fails counts as not connected, since it
    /// decides only Set Voice Channel Status.
    async fn voice_channel(&self, guild: GuildId, user: UserId) -> Option<ChannelId> {
        match self.voice_state(guild, user).await {
            Ok(state) => state?.channel_id,
            Err(error) => {
                tracing::debug!(%error, "the voice state for a permission check is unknown");
                None
            }
        }
    }

    /// Looks `guild` up in the local cache with `read`, unless the guild's
    /// data is not trustworthy right now. A `Partial` guild answers too:
    /// its structure is current, and what it lacks (members, voice states)
    /// is a miss that sends the lookup on to the next source.
    fn local<T>(
        &self,
        guild: GuildId,
        read: impl FnOnce(&rda_cache::GuildCache) -> Option<T>,
    ) -> Option<T> {
        let cached = self.cache.as_ref()?.guild(guild)?;
        if !cached.state().has_structure() {
            return None;
        }
        read(&cached)
    }

    /// Asks the external store; a miss and an error both give `None`.
    async fn ask<'a, T>(
        &'a self,
        what: &str,
        call: impl FnOnce(
            &'a dyn ExternalStore,
        ) -> rda_base::rt::BoxFuture<
            'a,
            std::result::Result<Option<T>, rda_cache::ExternalStoreError>,
        >,
    ) -> Option<T> {
        let store = self.external.as_deref()?;
        match call(store).await {
            Ok(found) => found,
            Err(error) => {
                tracing::debug!(%error, what, "the external store did not answer");
                None
            }
        }
    }

    /// Offers an entity fetched over REST to the local cache.
    fn fill(&self, entity: CacheEntity) {
        if let Some(cache) = &self.cache {
            // Refused when the guild is unknown or its writer is gone;
            // either way the cache stays as it was.
            let _ = cache.submit(CacheCommand::FillIfAbsent(entity));
        }
    }
}

/// Whether the member's voice channel can change `found`: in a voice
/// channel without Connect, being connected to it keeps Set Voice Channel
/// Status.
// discord: developers/topics/permissions.mdx, "Implicit Permissions"
fn needs_voice_state(is_voice: bool, found: Permissions) -> bool {
    is_voice && found.contains(Permissions::VIEW_CHANNEL) && !found.contains(Permissions::CONNECT)
}

/// What the permission computation reads of guild channel `found`.
fn visible(found: &GuildChannel) -> VisibleChannel<'_> {
    VisibleChannel::new(
        found.kind,
        found.permission_overwrites.as_deref().unwrap_or_default(),
    )
}

/// A guild's roles, for permissions that no channel changes.
struct RolesOnly<'a>(&'a Guild);

impl GuildView for RolesOnly<'_> {
    fn id(&self) -> GuildId {
        self.0.id
    }

    fn owner_id(&self) -> Option<UserId> {
        Some(self.0.owner_id)
    }

    fn role_permissions(&self, role: RoleId) -> Option<Permissions> {
        let role = self.0.roles.iter().find(|known| known.id == role)?;
        Some(role.permissions)
    }

    fn channel(&self, _: ChannelId) -> Option<ChannelView<'_>> {
        None
    }

    fn role(&self, role: RoleId) -> Option<RoleView<'_>> {
        let role = self.0.roles.iter().find(|known| known.id == role)?;
        Some(RoleView::new(role.id, role.position, &role.name))
    }

    fn has_all_roles(&self) -> bool {
        true
    }
}

/// What the permission rules read of `member`.
fn member_view(member: &(impl MemberData + ?Sized)) -> MemberView<'_> {
    MemberView::new(member.id(), member.roles())
        .timed_out_until(member.communication_disabled_until())
}

/// The guild data [`Resolver::permissions_in`] gathered, as the permission
/// computation reads it.
struct FetchedView<'a> {
    guild: &'a Guild,
    place: &'a AnyChannel,
    parent: Option<&'a GuildChannel>,
    /// Whether the member joined the thread, once asked.
    thread_member: Option<bool>,
}

impl GuildView for FetchedView<'_> {
    fn id(&self) -> GuildId {
        self.guild.id
    }

    fn owner_id(&self) -> Option<UserId> {
        Some(self.guild.owner_id)
    }

    fn role_permissions(&self, role: RoleId) -> Option<Permissions> {
        self.guild
            .roles
            .iter()
            .find(|found| found.id == role)
            .map(|found| found.permissions)
    }

    fn channel(&self, channel: ChannelId) -> Option<ChannelView<'_>> {
        let view = match self.place {
            AnyChannel::Guild(found) if found.id == channel => visible(found),
            AnyChannel::Thread(found) if found.id == channel => {
                // Threads have no overwrites of their own; the
                // computation takes the parent's.
                let view =
                    VisibleChannel::new(found.kind, &[]).locked(found.thread_metadata.locked);
                match found.parent_id {
                    Some(parent) => view.thread_of(parent),
                    None => view,
                }
            }
            _ => visible(self.parent.filter(|parent| parent.id == channel)?),
        };
        Some(ChannelView::Visible(view))
    }

    fn is_thread_member(&self, thread: ChannelId, _: UserId) -> Option<bool> {
        match self.place {
            AnyChannel::Thread(found) if found.id == thread => self.thread_member,
            _ => None,
        }
    }
}

impl fmt::Debug for Resolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Resolver")
            .field("cache", &self.cache.is_some())
            .field("external", &self.external.is_some())
            .field("memo", &self.memo)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use bytes::Bytes;
    use rda_base::rt::BoxFuture;
    use rda_cache::ExternalStoreError;
    use rda_http::transport::{Transport, TransportError};
    use rda_model::gateway::{DispatchEvent, EventKind};

    use super::*;

    const FIXTURE: &str = include_str!("../../rda-model/tests/fixtures/guild_create.json");
    const GUILD: u64 = 197_038_439_483_310_086;
    const TEXT: u64 = 41_771_983_423_143_937;
    const VOICE: u64 = 41_771_983_423_143_938;
    const THREAD: u64 = 41_771_983_423_143_939;
    /// The user Discord says is in no voice channel.
    const NOT_IN_VOICE: u64 = 404;

    fn role_json(id: u64) -> String {
        format!(
            r#"{{"id":"{id}","name":"r{id}","color":0,"colors":{{"primary_color":0,"secondary_color":null,"tertiary_color":null}},"hoist":false,"position":1,"permissions":"0","managed":false,"mentionable":false,"flags":0}}"#
        )
    }

    /// A public thread in the text channel.
    fn thread_json(id: u64) -> String {
        format!(
            r#"{{"id":"{id}","guild_id":"{GUILD}","type":11,"name":"t{id}","parent_id":"{TEXT}","owner_id":"9","message_count":0,"member_count":1,"flags":0,"rate_limit_per_user":0,"last_message_id":null,"total_message_sent":0,"thread_metadata":{{"archived":false,"auto_archive_duration":1440,"archive_timestamp":"2026-01-02T03:04:05.678+00:00","locked":false}}}}"#
        )
    }

    fn member_json(user: u64) -> String {
        format!(
            r#"{{"roles":[],"user":{{"id":"{user}","username":"u","discriminator":"0","global_name":null,"avatar":null}},"nick":"rest","avatar":null,"premium_since":null,"joined_at":"2026-01-02T03:04:05.678+00:00","pending":false,"deaf":false,"mute":false,"flags":0}}"#
        )
    }

    /// The fixture guild with roles @everyone and 7 and emoji 30, as REST
    /// sends it.
    fn guild_json() -> String {
        FIXTURE
            .replacen(
                "\n  \"roles\": [],",
                &format!("\n  \"roles\": [{},{}],", role_json(GUILD), role_json(7)),
                1,
            )
            .replacen(
                "\n  \"emojis\": [],",
                &format!("\n  \"emojis\": [{}],", emoji_json(30)),
                1,
            )
    }

    fn emoji_json(id: u64) -> String {
        format!(
            r#"{{"id":"{id}","name":"wave","roles":[],"require_colons":true,"managed":false,"animated":false,"available":true}}"#
        )
    }

    /// Discord: answers roles and members, and records the paths asked.
    #[derive(Default)]
    struct Discord {
        paths: Mutex<Vec<String>>,
    }

    impl Transport for Discord {
        fn send(
            &self,
            request: http::Request<Bytes>,
        ) -> BoxFuture<'static, std::result::Result<http::Response<Bytes>, TransportError>>
        {
            let path = request.uri().path().to_owned();
            self.paths.lock().unwrap().push(path.clone());
            let last = path.rsplit('/').next().unwrap_or("").parse().unwrap_or(1);
            let (status, body) = if path.contains("/roles/") {
                (200, role_json(last))
            } else if path == format!("/api/v10/guilds/{GUILD}") {
                (200, guild_json())
            } else if path.starts_with("/api/v10/channels/") {
                (200, thread_json(last))
            } else if path.contains("/emojis/") {
                (
                    200,
                    format!(
                        r#"{{"id":"{last}","name":"wave","roles":[],"require_colons":true,"managed":false,"animated":false,"available":true}}"#
                    ),
                )
            } else if path.contains("/stickers/") {
                (
                    200,
                    format!(
                        r#"{{"id":"{last}","name":"hello","tags":"x","type":2,"format_type":1,"description":null,"available":true,"guild_id":"{GUILD}"}}"#
                    ),
                )
            } else if path.contains("/voice-states/") && last == NOT_IN_VOICE {
                (
                    404,
                    r#"{"message":"Unknown Voice State","code":10065}"#.to_owned(),
                )
            } else if path.contains("/voice-states/") {
                (
                    200,
                    format!(
                        r#"{{"guild_id":"{GUILD}","channel_id":"{VOICE}","user_id":"{last}","session_id":"s","deaf":false,"mute":false,"self_deaf":false,"self_mute":false,"self_video":false,"suppress":false,"request_to_speak_timestamp":null}}"#
                    ),
                )
            } else {
                (200, member_json(last))
            };
            let response = http::Response::builder()
                .status(status)
                .header("content-type", "application/json")
                .body(Bytes::from(body))
                .unwrap();
            Box::pin(async move { Ok(response) })
        }
    }

    /// A store with role 5 only, or one that always fails.
    struct Store {
        failing: bool,
        asked: AtomicUsize,
    }

    impl ExternalStore for Store {
        fn guild(
            &self,
            _: GuildId,
        ) -> BoxFuture<'_, std::result::Result<Option<Guild>, ExternalStoreError>> {
            Box::pin(async { Ok(None) })
        }
        fn channel(
            &self,
            _: ChannelId,
        ) -> BoxFuture<'_, std::result::Result<Option<GuildChannel>, ExternalStoreError>> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(None) })
        }
        fn role(
            &self,
            _: GuildId,
            role: RoleId,
        ) -> BoxFuture<'_, std::result::Result<Option<GuildRole>, ExternalStoreError>> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            let failing = self.failing;
            Box::pin(async move {
                if failing {
                    return Err(ExternalStoreError::new("connection refused"));
                }
                Ok((role.get() == 5)
                    .then(|| rda_model::json::from_slice(&mut role_json(5).into_bytes()).unwrap()))
            })
        }
        fn member(
            &self,
            _: GuildId,
            _: UserId,
        ) -> BoxFuture<'_, std::result::Result<Option<GuildMember>, ExternalStoreError>> {
            Box::pin(async { Ok(None) })
        }
    }

    fn setup(failing: bool) -> (Resolver, Arc<Cache>, Arc<Discord>, Arc<Store>) {
        let cache = Arc::new(Cache::new());
        let ready = r#"{"v":10,"session_id":"s","resume_gateway_url":"wss://x","guilds":[],"user":{"id":"1","username":"b","discriminator":"0","global_name":null,"avatar":null},"application":{"id":"1","flags":0}}"#;
        cache.apply(
            &DispatchEvent::from_json(EventKind::Ready, &mut ready.as_bytes().to_vec()).unwrap(),
        );
        let event =
            DispatchEvent::from_json(EventKind::GuildCreate, &mut FIXTURE.as_bytes().to_vec())
                .unwrap();
        cache.apply(&event);
        let discord = Arc::new(Discord::default());
        let runtime = rda_rt::tokio::TokioRuntime::new(rda_rt::tokio::TaskTracker::new());
        let (http, _limiter) = Http::builder(rda_model::secret::Token::new("token").unwrap())
            .transport(discord.clone())
            .build(&runtime, Arc::new(rda_rt::tokio::RealClock::new()))
            .unwrap();
        let store = Arc::new(Store {
            failing,
            asked: AtomicUsize::new(0),
        });
        let resolver = Resolver::new(http)
            .cache(cache.clone())
            .external(store.clone());
        (resolver, cache, discord, store)
    }

    fn guild() -> GuildId {
        GuildId::new(GUILD).unwrap()
    }

    #[tokio::test]
    async fn a_cached_guild_has_its_roles_and_emojis_like_a_fetched_one() {
        let (resolver, cache, discord, _) = setup(false);
        assert_ne!(guild_json(), FIXTURE, "the fixture's lists moved");
        let event = |kind, json: String| {
            cache.apply(&DispatchEvent::from_json(kind, &mut json.into_bytes()).unwrap());
        };
        for role in [GUILD, 7] {
            event(
                EventKind::GuildRoleCreate,
                format!(r#"{{"guild_id":"{GUILD}","role":{}}}"#, role_json(role)),
            );
        }
        event(
            EventKind::GuildEmojisUpdate,
            format!(r#"{{"guild_id":"{GUILD}","emojis":[{}]}}"#, emoji_json(30)),
        );
        let lists = |guild: &Guild| {
            let roles: Vec<u64> = guild.roles.iter().map(|role| role.id.get()).collect();
            let emojis: Vec<u64> = guild.emojis.iter().map(|emoji| emoji.id.get()).collect();
            (roles, emojis)
        };

        let cached = resolver.guild(guild()).await.unwrap();
        assert!(discord.paths.lock().unwrap().is_empty(), "answered locally");
        assert_eq!(lists(&cached), (vec![7, GUILD], vec![30]));
        assert_eq!(cached.stickers.as_deref().map(<[_]>::len), Some(0));

        let fetched = Resolver::new(resolver.http.clone())
            .guild(guild())
            .await
            .unwrap();
        assert_eq!(discord.paths.lock().unwrap().len(), 1, "fetched over REST");
        let (mut roles, emojis) = lists(&fetched);
        roles.sort_unstable();
        assert_eq!((roles, emojis), (vec![7, GUILD], vec![30]));
        assert_eq!(cached.name, fetched.name);
    }

    #[tokio::test]
    async fn the_local_cache_answers_first_then_the_store_then_discord() {
        let (resolver, cache, discord, store) = setup(false);
        let text = resolver
            .channel(ChannelId::new(TEXT).unwrap())
            .await
            .unwrap();
        assert_eq!(text.name.as_ref(), "general");
        assert_eq!(store.asked.load(Ordering::SeqCst), 0, "answered locally");

        let five = resolver
            .role(guild(), RoleId::new(5).unwrap())
            .await
            .unwrap();
        assert_eq!(five.id.get(), 5);
        assert!(discord.paths.lock().unwrap().is_empty(), "the store had it");

        let six = RoleId::new(6).unwrap();
        assert_eq!(resolver.role(guild(), six).await.unwrap().id, six);
        assert_eq!(
            *discord.paths.lock().unwrap(),
            [format!("/api/v10/guilds/{GUILD}/roles/6")]
        );
        // The fetched role was offered to the cache, which took it.
        cache.run_commands(0);
        assert!(
            cache
                .guild(guild())
                .unwrap()
                .structure()
                .role(six)
                .is_some()
        );
        assert_eq!(resolver.role(guild(), six).await.unwrap().id, six);
        assert_eq!(discord.paths.lock().unwrap().len(), 1, "now local");

        let member = resolver
            .member(guild(), UserId::new(9).unwrap())
            .await
            .unwrap();
        assert!(matches!(member, AnyMember::Fetched(_)));
        assert_eq!((member.id().get(), member.nick()), (9, Some("rest")));
        assert_eq!(member.display_name(), "rest");
        assert!(member.joined_at().is_some());
    }

    #[tokio::test]
    async fn threads_emojis_stickers_and_voice_states_follow_the_chain() {
        let (resolver, cache, discord, _) = setup(false);
        let cached = resolver
            .thread(ChannelId::new(THREAD).unwrap())
            .await
            .unwrap();
        assert_eq!(cached.name.as_ref(), "a thread");
        let either = resolver
            .any_channel(ChannelId::new(THREAD).unwrap())
            .await
            .unwrap();
        assert!(either.is_thread() && either.as_guild().is_none());
        assert_eq!((either.name(), either.guild_id()), ("a thread", guild()));
        let text = resolver
            .any_channel(ChannelId::new(TEXT).unwrap())
            .await
            .unwrap();
        assert_eq!(text.kind(), ChannelType::GuildText);
        assert!(discord.paths.lock().unwrap().is_empty(), "answered locally");

        // A thread only Discord has is fetched and offered to the cache.
        let other = ChannelId::new(THREAD + 10).unwrap();
        assert_eq!(
            resolver.thread(other).await.unwrap().parent_id,
            ChannelId::new(TEXT)
        );
        cache.run_commands(0);
        assert!(cache.guild(guild()).unwrap().thread(other).is_some());
        assert_eq!(resolver.thread(other).await.unwrap().id, other);
        assert_eq!(discord.paths.lock().unwrap().len(), 1, "now local");

        // Emojis and stickers come from Discord and stay out of the cache.
        let emoji = rda_model::id::EmojiId::new(30).unwrap();
        assert_eq!(resolver.emoji(guild(), emoji).await.unwrap().id, emoji);
        let sticker = rda_model::id::StickerId::new(31).unwrap();
        assert_eq!(
            resolver.sticker(guild(), sticker).await.unwrap().id,
            sticker
        );
        cache.run_commands(0);
        let structure = cache.guild(guild()).unwrap().structure();
        assert!(structure.emoji(emoji).is_none() && structure.sticker(sticker).is_none());

        let in_voice = resolver
            .voice_state(guild(), UserId::new(7).unwrap())
            .await
            .unwrap()
            .expect("in voice");
        assert_eq!(in_voice.channel_id, ChannelId::new(VOICE));
        let out = resolver
            .voice_state(guild(), UserId::new(NOT_IN_VOICE).unwrap())
            .await
            .unwrap();
        assert!(out.is_none(), "unknown voice state means not in voice");
        assert_eq!(
            discord.paths.lock().unwrap()[1..],
            [
                format!("/api/v10/guilds/{GUILD}/emojis/30"),
                format!("/api/v10/guilds/{GUILD}/stickers/31"),
                format!("/api/v10/guilds/{GUILD}/voice-states/7"),
                format!("/api/v10/guilds/{GUILD}/voice-states/{NOT_IN_VOICE}"),
            ]
        );
    }

    /// Discord for permission checks: fixed answers by path, 404 for the
    /// rest, and the paths asked.
    #[derive(Default)]
    struct Routes {
        answers: Mutex<std::collections::HashMap<String, String>>,
        paths: Mutex<Vec<String>>,
    }

    impl Routes {
        fn answer(&self, path: &str, body: String) {
            self.answers
                .lock()
                .unwrap()
                .insert(format!("/api/v10{path}"), body);
        }

        fn asked(&self) -> Vec<String> {
            self.paths.lock().unwrap().clone()
        }
    }

    impl Transport for Routes {
        fn send(
            &self,
            request: http::Request<Bytes>,
        ) -> BoxFuture<'static, std::result::Result<http::Response<Bytes>, TransportError>>
        {
            let path = request.uri().path().to_owned();
            self.paths.lock().unwrap().push(path.clone());
            let (status, body) = match self.answers.lock().unwrap().get(&path) {
                Some(body) => (200, body.clone()),
                None => (
                    404,
                    r#"{"message":"Unknown Member","code":10007}"#.to_owned(),
                ),
            };
            let response = http::Response::builder()
                .status(status)
                .header("content-type", "application/json")
                .body(Bytes::from(body))
                .unwrap();
            Box::pin(async move { Ok(response) })
        }
    }

    fn http_with(transport: Arc<dyn Transport>) -> Http {
        let runtime = rda_rt::tokio::TokioRuntime::new(rda_rt::tokio::TaskTracker::new());
        let clock = rda_rt::test::TestClock::new(rda_base::time::Wall::from_unix_millis(
            1_767_225_600_000, // 2026-01-01
        ));
        let (http, _limiter) = Http::builder(rda_model::secret::Token::new("token").unwrap())
            .transport(transport)
            .build(&runtime, Arc::new(clock))
            .unwrap();
        http
    }

    fn role_with(id: u64, permissions: Permissions) -> String {
        role_json(id).replace(
            r#""permissions":"0""#,
            &format!(r#""permissions":"{}""#, permissions.bits()),
        )
    }

    fn member_with(user: u64, roles: &[u64], until: Option<&str>) -> String {
        let roles: Vec<String> = roles.iter().map(|role| format!(r#""{role}""#)).collect();
        let until = until.map_or_else(|| "null".to_owned(), |until| format!(r#""{until}""#));
        member_json(user)
            .replace(
                r#""roles":[]"#,
                &format!(r#""roles":[{}]"#, roles.join(",")),
            )
            .replace(
                r#""flags":0}"#,
                &format!(r#""flags":0,"communication_disabled_until":{until}}}"#),
            )
    }

    const VIEW_AND_SEND: Permissions = Permissions::VIEW_CHANNEL.union(Permissions::SEND_MESSAGES);

    #[tokio::test]
    async fn permissions_come_from_the_cache_when_it_has_everything() {
        let routes = Arc::new(Routes::default());
        let cache = Arc::new(Cache::with_policy(
            rda_cache::CachePolicy::default().members(rda_cache::MemberPolicy::all()),
        ));
        let apply = |kind, json: String| {
            cache.apply(&DispatchEvent::from_json(kind, &mut json.into_bytes()).unwrap());
        };
        apply(EventKind::GuildCreate, FIXTURE.to_owned());
        for (role, permissions) in [
            (GUILD, VIEW_AND_SEND),
            (7, Permissions::empty()),
            (8, Permissions::ADMINISTRATOR),
        ] {
            apply(
                EventKind::GuildRoleCreate,
                format!(
                    r#"{{"guild_id":"{GUILD}","role":{}}}"#,
                    role_with(role, permissions)
                ),
            );
        }
        let add = |user, roles: &[u64], until| {
            let member = member_with(user, roles, until);
            apply(
                EventKind::GuildMemberAdd,
                format!(r#"{{"guild_id":"{GUILD}",{}"#, &member[1..]),
            );
        };
        add(5, &[7], None);
        add(6, &[8], Some("2100-01-01T00:00:00+00:00"));
        add(7, &[7], Some("2100-01-01T00:00:00+00:00"));
        add(8, &[7], Some("2020-01-01T00:00:00+00:00"));
        let resolver = Resolver::new(http_with(routes.clone())).cache(cache);
        let text = ChannelId::new(TEXT).unwrap();
        let of = async |user| {
            resolver
                .permissions_in(guild(), UserId::new(user).unwrap(), text)
                .await
                .unwrap()
        };

        assert_eq!(of(5).await, VIEW_AND_SEND);
        assert_eq!(
            of(6).await,
            Permissions::all(),
            "administrators are exempt from timeouts"
        );
        assert_eq!(
            of(7).await,
            Permissions::VIEW_CHANNEL,
            "a timed-out member only views"
        );
        assert_eq!(of(8).await, VIEW_AND_SEND, "a timeout in the past is over");
        assert!(
            routes.asked().is_empty(),
            "no request: {:?}",
            routes.asked()
        );
    }

    #[tokio::test]
    async fn permissions_fall_back_to_discord_for_missing_pieces() {
        let routes = Arc::new(Routes::default());
        let guild_body = FIXTURE.replacen(
            "\n  \"roles\": [],",
            &format!(
                "\n  \"roles\": [{},{},{}],",
                role_with(GUILD, VIEW_AND_SEND),
                role_with(7, Permissions::empty()),
                role_with(8, Permissions::ADMINISTRATOR)
            ),
            1,
        );
        routes.answer(&format!("/guilds/{GUILD}"), guild_body);
        routes.answer(
            &format!("/guilds/{GUILD}/members/9"),
            member_with(9, &[7], None),
        );
        routes.answer(
            &format!("/guilds/{GUILD}/members/10"),
            member_with(10, &[8], None),
        );
        // The text channel denies sending to role 7.
        routes.answer(
            &format!("/channels/{TEXT}"),
            format!(
                r#"{{"id":"{TEXT}","guild_id":"{GUILD}","type":0,"name":"general","position":0,"flags":0,"permission_overwrites":[{{"id":"7","type":0,"allow":"0","deny":"2048"}}]}}"#
            ),
        );
        let private = THREAD + 1;
        routes.answer(
            &format!("/channels/{private}"),
            thread_json(private).replace(r#""type":11"#, r#""type":12"#),
        );
        // No cache: every piece is fetched.
        let resolver = Resolver::new(http_with(routes.clone()));
        let of = async |user, channel| {
            resolver
                .permissions_in(
                    guild(),
                    UserId::new(user).unwrap(),
                    ChannelId::new(channel).unwrap(),
                )
                .await
        };

        assert_eq!(of(9, TEXT).await.unwrap(), Permissions::VIEW_CHANNEL);
        assert_eq!(of(10, TEXT).await.unwrap(), Permissions::all());
        // User 9 is not a member of the private thread (Discord answers
        // 404), so it may do nothing there.
        assert_eq!(of(9, private).await.unwrap(), Permissions::empty());
        let asked = routes.asked();
        assert!(
            asked.contains(&format!("/api/v10/channels/{private}/thread-members/9")),
            "{asked:?}"
        );
        // An administrator needs no thread membership.
        assert_eq!(of(10, private).await.unwrap(), Permissions::all());
        assert!(
            of(11, TEXT).await.unwrap_err().is_not_found(),
            "not a member"
        );
    }

    #[tokio::test]
    async fn a_failing_store_falls_back_to_discord() {
        let (resolver, _, discord, store) = setup(true);
        let role = resolver
            .role(guild(), RoleId::new(5).unwrap())
            .await
            .unwrap();
        assert_eq!(role.id.get(), 5);
        assert_eq!(store.asked.load(Ordering::SeqCst), 1);
        assert_eq!(discord.paths.lock().unwrap().len(), 1);
    }

    /// A worker without the guild reads it from the projection another
    /// process wrote, against a real Redis (`RDA_TEST_REDIS_URL`).
    #[cfg(all(feature = "redis", not(target_arch = "wasm32")))]
    #[tokio::test]
    async fn a_worker_reads_what_the_projection_holds() {
        use rda_redis::{RedisCacheProjection, RedisStore};

        let Some(url) = crate::test_redis::url() else {
            return;
        };
        let prefix = crate::test_redis::prefix("resolve");
        let store = RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        // The keys expire a minute after the test.
        let writer =
            RedisCacheProjection::new(store.clone()).ttl(std::time::Duration::from_secs(60));
        let event =
            DispatchEvent::from_json(EventKind::GuildCreate, &mut FIXTURE.as_bytes().to_vec())
                .unwrap();
        writer
            .apply(&[(&event, rda_cache::EventPosition::new(1, 1))])
            .await
            .unwrap();

        let discord = Arc::new(Discord::default());
        let runtime = rda_rt::tokio::TokioRuntime::new(rda_rt::tokio::TaskTracker::new());
        let (http, _limiter) = Http::builder(rda_model::secret::Token::new("token").unwrap())
            .transport(discord.clone())
            .build(&runtime, Arc::new(rda_rt::tokio::RealClock::new()))
            .unwrap();
        // An empty local cache: this worker does not hold the guild.
        let resolver = Resolver::new(http)
            .cache(Arc::new(Cache::new()))
            .external(Arc::new(RedisCacheProjection::new(store)));
        let text = resolver
            .channel(ChannelId::new(TEXT).unwrap())
            .await
            .unwrap();
        assert_eq!(text.guild_id, guild());
        let projected = resolver.guild(guild()).await.unwrap();
        assert_eq!(projected.id, guild());
        let thread = resolver
            .thread(ChannelId::new(THREAD).unwrap())
            .await
            .unwrap();
        assert_eq!(thread.guild_id, guild());
        assert!(discord.paths.lock().unwrap().is_empty(), "no REST request");
        crate::test_redis::delete_keys(&url, &prefix).await;
    }

    /// A resolver with no local cache, asking a mock Discord that knows the
    /// guild (roles @everyone and 7), the text channel and every member,
    /// on a test clock.
    fn uncached() -> (
        Resolver,
        rda_test::mock::MockDiscord,
        rda_rt::test::TestClock,
    ) {
        use rda_http::route::Method;
        use rda_test::mock::{MockDiscord, MockResponse};

        let discord = MockDiscord::new();
        discord.respond_always(
            Method::Get,
            "/guilds/{guild_id}",
            MockResponse::json(200, guild_json()),
        );
        discord.respond_always(
            Method::Get,
            "/channels/{channel_id}",
            MockResponse::json(
                200,
                format!(
                    r#"{{"id":"{TEXT}","guild_id":"{GUILD}","type":0,"name":"general","position":0,"flags":0,"permission_overwrites":[],"nsfw":false,"parent_id":null,"topic":null,"rate_limit_per_user":0,"last_message_id":null}}"#
                ),
            ),
        );
        discord.respond_always(
            Method::Get,
            "/guilds/{guild_id}/members/{user_id}",
            MockResponse::json(200, member_with(5, &[7], None)),
        );
        let clock = rda_rt::test::TestClock::new(rda_base::time::Wall::from_unix_millis(0));
        let runtime = rda_rt::tokio::TokioRuntime::new(rda_rt::tokio::TaskTracker::new());
        let (http, _limiter) = Http::builder(rda_model::secret::Token::new("token").unwrap())
            .transport(discord.transport())
            .build(&runtime, Arc::new(clock.clone()))
            .unwrap();
        (Resolver::new(http), discord, clock)
    }

    fn requests(discord: &rda_test::mock::MockDiscord, template: &str) -> usize {
        discord
            .calls_to(rda_http::route::Method::Get, template)
            .len()
    }

    #[tokio::test(start_paused = true)]
    async fn an_uncached_guild_is_fetched_once_until_its_time_is_up() {
        let (resolver, discord, clock) = uncached();
        let first = resolver.guild(guild()).await.unwrap();
        let second = resolver.guild(guild()).await.unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(requests(&discord, "/guilds/{guild_id}"), 1);
        // A role of the remembered guild needs no request either.
        let role = resolver
            .role(guild(), RoleId::new(7).unwrap())
            .await
            .unwrap();
        assert_eq!(role.name.as_ref(), "r7");
        assert!(
            discord
                .calls()
                .iter()
                .all(|call| !call.route().contains("roles"))
        );

        clock.advance(RestMemo::DEFAULT_TTL).await;
        resolver.guild(guild()).await.unwrap();
        assert_eq!(requests(&discord, "/guilds/{guild_id}"), 2, "expired");
    }

    #[tokio::test(start_paused = true)]
    async fn permission_checks_in_an_uncached_guild_reuse_the_guild_and_channel() {
        let (resolver, discord, _clock) = uncached();
        let text = ChannelId::new(TEXT).unwrap();
        for _ in 0..3 {
            resolver
                .permissions_in(guild(), UserId::new(5).unwrap(), text)
                .await
                .unwrap();
        }
        assert_eq!(requests(&discord, "/guilds/{guild_id}"), 1);
        assert_eq!(requests(&discord, "/channels/{channel_id}"), 1);
        // Members are not remembered.
        assert_eq!(
            requests(&discord, "/guilds/{guild_id}/members/{user_id}"),
            3
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_disabled_memo_asks_discord_every_time() {
        let (resolver, discord, _clock) = uncached();
        let resolver = resolver.memo(Arc::new(RestMemo::disabled()));
        resolver.guild(guild()).await.unwrap();
        resolver.guild(guild()).await.unwrap();
        assert_eq!(requests(&discord, "/guilds/{guild_id}"), 2);
    }

    /// Discord with answers that wait until the gate opens.
    struct Held {
        routes: Routes,
        gate: Arc<tokio::sync::Semaphore>,
    }

    impl Transport for Held {
        fn send(
            &self,
            request: http::Request<Bytes>,
        ) -> BoxFuture<'static, std::result::Result<http::Response<Bytes>, TransportError>>
        {
            let answer = self.routes.send(request);
            let gate = Arc::clone(&self.gate);
            Box::pin(async move {
                gate.acquire().await.unwrap().forget();
                answer.await
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_shared_with_a_request_from_before_a_change_is_not_kept() {
        let discord = Arc::new(Held {
            routes: Routes::default(),
            gate: Arc::new(tokio::sync::Semaphore::new(0)),
        });
        discord
            .routes
            .answer(&format!("/guilds/{GUILD}"), guild_json());
        let resolver = Resolver::new(http_with(discord.clone()));

        let before = resolver.guild(guild());
        let after = async {
            while discord.routes.asked().is_empty() {
                tokio::task::yield_now().await;
            }
            // A role changes while the first request is on its way.
            resolver.memo.forget_guild_structure(guild());
            let lookup = resolver.guild(guild());
            let open = async {
                for _ in 0..50 {
                    tokio::task::yield_now().await;
                }
                discord.gate.add_permits(10);
            };
            tokio::join!(lookup, open).0
        };
        let (before, after) = tokio::join!(before, after);
        before.unwrap();
        after.unwrap();
        assert_eq!(discord.routes.asked().len(), 1, "one request for both");

        resolver.guild(guild()).await.unwrap();
        assert_eq!(discord.routes.asked().len(), 2, "the old answer is gone");
        resolver.guild(guild()).await.unwrap();
        assert_eq!(discord.routes.asked().len(), 2, "the new one is kept");
    }

    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    #[tokio::test(start_paused = true)]
    async fn role_and_channel_events_make_the_memo_forget() {
        use rda_base::time::Mono;
        use rda_gateway::dispatch::{Dispatch, Envelope, Overflow, Payload};

        /// Takes every event.
        struct Accept;

        impl Dispatch for Accept {
            fn try_dispatch(&self, _: Envelope) -> std::result::Result<(), Overflow> {
                Ok(())
            }
        }

        let (resolver, discord, _clock) = uncached();
        let memo = Arc::new(RestMemo::default());
        let resolver = resolver.memo(Arc::clone(&memo));
        let invalidation = MemoInvalidation {
            memo,
            inner: Arc::new(Accept),
        };
        let dispatch = |kind, json: String| {
            let event = DispatchEvent::from_json(kind, &mut json.into_bytes()).unwrap();
            invalidation
                .try_dispatch(Envelope::new(0, Mono::ZERO, Payload::Event(event)))
                .unwrap();
        };
        let text = ChannelId::new(TEXT).unwrap();
        resolver.guild(guild()).await.unwrap();
        resolver.channel(text).await.unwrap();

        dispatch(
            EventKind::GuildRoleUpdate,
            format!(r#"{{"guild_id":"{GUILD}","role":{}}}"#, role_json(7)),
        );
        resolver.guild(guild()).await.unwrap();
        resolver.channel(text).await.unwrap();
        assert_eq!(requests(&discord, "/guilds/{guild_id}"), 2, "role changed");
        assert_eq!(
            requests(&discord, "/channels/{channel_id}"),
            1,
            "the channel stays"
        );

        dispatch(
            EventKind::ChannelUpdate,
            format!(
                r#"{{"id":"{TEXT}","guild_id":"{GUILD}","type":0,"name":"renamed","position":0,"flags":0,"permission_overwrites":[],"nsfw":false,"parent_id":null,"topic":null,"rate_limit_per_user":0,"last_message_id":null}}"#
            ),
        );
        resolver.channel(text).await.unwrap();
        assert_eq!(
            requests(&discord, "/channels/{channel_id}"),
            2,
            "channel changed"
        );
        resolver.guild(guild()).await.unwrap();
        assert_eq!(
            requests(&discord, "/guilds/{guild_id}"),
            2,
            "the guild stays"
        );

        dispatch(
            EventKind::GuildEmojisUpdate,
            format!(r#"{{"guild_id":"{GUILD}","emojis":[{}]}}"#, emoji_json(31)),
        );
        resolver.guild(guild()).await.unwrap();
        assert_eq!(
            requests(&discord, "/guilds/{guild_id}"),
            3,
            "emojis changed"
        );
        dispatch(
            EventKind::GuildStickersUpdate,
            format!(r#"{{"guild_id":"{GUILD}","stickers":[]}}"#),
        );
        resolver.guild(guild()).await.unwrap();
        assert_eq!(
            requests(&discord, "/guilds/{guild_id}"),
            4,
            "stickers changed"
        );
    }
}
