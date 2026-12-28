//! What a member may do, computed from the cache or from fetched data.

use rda_model::guild::{Guild, GuildChannel, MemberData};
use rda_model::id::{ChannelId, GuildId, RoleId, UserId};
use rda_model::permissions::{
    ChannelPermissions, ChannelView, GuildView, MemberView, Permissions, UnknownReason,
    VisibleChannel, guild_permissions,
};

use super::{AnyChannel, AnyMember, Resolver, RolesOnly};
use crate::error::{Error, Result};

impl Resolver {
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
