//! Whether a member stands above a role or another member.

use rda_cache::RoleBlock;
use rda_model::guild::{Guild, MemberData};
use rda_model::id::{GuildId, RoleId};
use rda_model::permissions::moderation::{ModerationAction, ModerationBlock, check_moderation};
use rda_model::permissions::{MemberView, UnknownReason};

use super::{Resolver, RolesOnly};
use crate::error::{Error, Result};

impl Resolver {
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
    ///
    /// [`Cache::role_block_for`]: super::Cache::role_block_for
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
    ///
    /// [`Cache::role_block_for_bot`]: super::Cache::role_block_for_bot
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
    ///
    /// [`Cache::moderation_by`]: super::Cache::moderation_by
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
    ///
    /// [`Cache::moderation_by_bot`]: super::Cache::moderation_by_bot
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
}

/// What the permission rules read of `member`.
fn member_view(member: &(impl MemberData + ?Sized)) -> MemberView<'_> {
    MemberView::new(member.id(), member.roles())
        .timed_out_until(member.communication_disabled_until())
}
