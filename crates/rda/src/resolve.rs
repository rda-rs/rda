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

use rda_cache::{Cache, CacheCommand, CacheEntity, ExternalStore};
use rda_http::client::Http;
use rda_http::error::codes::{
    UNKNOWN_CHANNEL, UNKNOWN_MEMBER, UNKNOWN_ROLE, UNKNOWN_USER, UNKNOWN_VOICE_STATE,
};
use rda_model::channel::{Channel, Thread};
use rda_model::guild::{Emoji, Guild, GuildChannel, GuildRole, GuildSticker};
use rda_model::id::{ChannelId, EmojiId, GuildId, RoleId, StickerId, UserId};
use rda_model::permissions::{ChannelView, GuildView, Permissions, RoleView};
use rda_model::user::User;
use rda_model::voice::VoiceState;

use crate::error::{Error, Result};
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
use crate::interaction::ctx::State;

mod any;
mod memo;
mod moderation;
mod permissions;

pub use any::{AnyChannel, AnyMember};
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
mod tests;
