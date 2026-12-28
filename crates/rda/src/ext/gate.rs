//! The permission check in front of a request.

#[cfg(feature = "cache")]
use rda_http::client::Http;
use rda_model::channel::ChannelType;
use rda_model::id::{ChannelId, GuildId, RoleId, ScheduledEventId, SoundboardSoundId, UserId};
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::{ChannelAction, MemberAction, RoleAction};

use super::AsHttp;
#[cfg(feature = "cache")]
use crate::error::Error;
use crate::error::Result;

/// The permission preflight of `via`, owned, for a helper's future. Does
/// nothing when preflight is off (or the cache feature is).
#[derive(Clone, Debug, Default)]
pub(crate) struct Gate {
    #[cfg(feature = "cache")]
    preflighter: Option<(crate::helpers::preflight::Preflighter, Http)>,
}

impl Gate {
    pub(crate) fn of(via: &(impl AsHttp + ?Sized)) -> Self {
        #[cfg(not(feature = "cache"))]
        let _ = via;
        Self {
            #[cfg(feature = "cache")]
            preflighter: via
                .preflighter()
                .map(|preflighter| (preflighter, via.as_http().clone())),
        }
    }

    /// The result of `answer`, about something in `guild`. A refusal counts
    /// only when the cache is sure to know the current permissions: right
    /// after the client changed some itself, the event that tells the cache
    /// is still on its way, and Discord decides.
    #[cfg(feature = "cache")]
    fn enforce(&self, guild: Option<GuildId>, answer: rda_model::permissions::Preflight) -> Result {
        use rda_http::__private::OwnChange;
        if matches!(answer, rda_model::permissions::Preflight::Denied(_))
            && let Some(guild) = guild
            && let Some((preflighter, http)) = &self.preflighter
        {
            let cache = preflighter.cache();
            let concerned = |change: &OwnChange| match *change {
                OwnChange::Guild(changed) => changed == guild,
                OwnChange::Channel(channel) => cache.guild_of_channel(channel) == Some(guild),
                OwnChange::Member(changed, user) => {
                    changed == guild && cache.current_user_id() == Some(user)
                }
                _ => false,
            };
            if http.__own_changes().iter().any(concerned) {
                tracing::debug!(
                    %guild,
                    "preflight: the bot changed permissions a moment ago, sending anyway"
                );
                return Ok(());
            }
        }
        crate::helpers::preflight::enforce(answer)
    }

    /// The type of `channel`, when the cache has it.
    pub(crate) fn kind_of(&self, channel: ChannelId) -> Option<ChannelType> {
        #[cfg(feature = "cache")]
        if let Some((preflighter, _)) = &self.preflighter {
            let cached = preflighter.cache().channel(channel)?;
            return cached.visible().map(|channel| channel.kind);
        }
        let _ = channel;
        None
    }

    /// Fails with a `MissingPermissions` user error when the bot is known
    /// to be unable to do `action` in `channel`.
    pub(crate) fn channel(&self, channel: ChannelId, action: ChannelAction) -> Result {
        #[cfg(feature = "cache")]
        if let Some((preflighter, _)) = &self.preflighter {
            let guild = preflighter.cache().guild_of_channel(channel);
            return self.enforce(guild, preflighter.channel(channel, action));
        }
        let _ = (channel, action);
        Ok(())
    }

    /// Fails with a `MissingPermissions` user error when the bot is known
    /// to be unable to do `action` to `user` in `guild` (permission, role
    /// hierarchy, owner). The target's roles come from the cache; when it
    /// lacks them, only the permission is checked.
    pub(crate) fn member(&self, guild: GuildId, user: UserId, action: MemberAction) -> Result {
        #[cfg(feature = "cache")]
        if let Some((preflighter, _)) = &self.preflighter {
            return self.enforce(
                Some(guild),
                preflighter.member(
                    guild,
                    rda_model::permissions::preflight::Target::Unknown(user),
                    action,
                ),
            );
        }
        let _ = (guild, user, action);
        Ok(())
    }

    /// Fails with a `MissingPermissions` user error when the bot is known
    /// to be unable to do `action` with `role` in `guild` (Manage Roles,
    /// role hierarchy).
    pub(crate) fn role(&self, guild: GuildId, role: RoleId, action: RoleAction) -> Result {
        #[cfg(feature = "cache")]
        if let Some((preflighter, _)) = &self.preflighter {
            return self.enforce(Some(guild), preflighter.role(guild, role, action));
        }
        let _ = (guild, role, action);
        Ok(())
    }

    /// Whether the preflight's cache knows the bot's own user ID and it is
    /// `user`; `false` when it cannot tell.
    pub(crate) fn is_current_user(&self, user: UserId) -> bool {
        #[cfg(feature = "cache")]
        if let Some((preflighter, _)) = &self.preflighter {
            return preflighter.cache().current_user_id() == Some(user);
        }
        let _ = user;
        false
    }

    /// The roles of member `user` of `guild`, when the cache keeps that
    /// member and its data is current; `None` otherwise. Without the
    /// `GUILD_MEMBERS` intent only the bot's own roles are current: nothing
    /// tells the cache when those of others change. Nor are they right after
    /// the bot changed them itself, until the event arrives. Roles that were
    /// deleted are left out, since no event takes them off the members.
    pub(crate) fn member_roles(&self, guild: GuildId, user: UserId) -> Option<Vec<RoleId>> {
        #[cfg(feature = "cache")]
        if let Some((preflighter, http)) = &self.preflighter {
            if !preflighter.has_member_updates() && !self.is_current_user(user) {
                return None;
            }
            // A list made from the roles before the last change would undo it.
            let changed = rda_http::__private::OwnChange::Member(guild, user);
            if http.__own_changes().contains(&changed) {
                return None;
            }
            let cached = preflighter
                .cache()
                .guild(guild)
                .filter(|cached| cached.state().has_structure())?;
            let member = cached.member(user)?;
            let structure = cached.structure();
            let roles = member.roles.iter().copied();
            return Some(
                roles
                    .filter(|role| structure.role(*role).is_some())
                    .collect(),
            );
        }
        let _ = (guild, user);
        None
    }

    /// The voice channel member `user` of `guild` is in, when the cache
    /// has their voice state and the guild's data is current; `None`
    /// otherwise (including when the cache does not keep voice states).
    pub(crate) fn voice_channel(&self, guild: GuildId, user: UserId) -> Option<ChannelId> {
        #[cfg(feature = "cache")]
        if let Some((preflighter, _)) = &self.preflighter {
            return preflighter
                .cache()
                .guild(guild)
                .filter(|cached| cached.state().has_structure())
                .and_then(|cached| cached.voice_state(user))
                .and_then(|state| state.channel_id);
        }
        let _ = (guild, user);
        None
    }

    /// Fails with a `MissingPermissions` user error when the bot is known
    /// to lack `required` in `guild`.
    pub(crate) fn guild(&self, guild: GuildId, required: Permissions) -> Result {
        #[cfg(feature = "cache")]
        if let Some((preflighter, _)) = &self.preflighter {
            return self.enforce(
                Some(guild),
                preflighter.guild(
                    guild,
                    rda_model::permissions::preflight::GuildAction::Require(required),
                ),
            );
        }
        let _ = (guild, required);
        Ok(())
    }

    /// Fails with a `MissingPermissions` user error when the bot is known
    /// to be unable to prune `guild`: it needs Manage Guild and Kick
    /// Members, or Administrator in a guild with the
    /// `PRUNE_REQUIRES_ADMIN` feature (when the cache knows the guild's
    /// features).
    pub(crate) fn prune(&self, guild: GuildId) -> Result {
        // discord: developers/resources/guild.mdx, "Get Guild Prune Count"
        // and "Begin Guild Prune": MANAGE_GUILD and KICK_MEMBERS, or
        // ADMINISTRATOR with the PRUNE_REQUIRES_ADMIN guild feature.
        #[cfg(feature = "cache")]
        if let Some((preflighter, _)) = &self.preflighter {
            let admin_only = preflighter
                .cache()
                .guild(guild)
                .and_then(|cached| {
                    cached.structure().guild().map(|data| {
                        data.features
                            .contains(&rda_model::guild::GuildFeature::PruneRequiresAdmin)
                    })
                })
                .unwrap_or(false);
            let required = if admin_only {
                Permissions::ADMINISTRATOR
            } else {
                Permissions::MANAGE_GUILD | Permissions::KICK_MEMBERS
            };
            return self.enforce(
                Some(guild),
                preflighter.guild(
                    guild,
                    rda_model::permissions::preflight::GuildAction::Require(required),
                ),
            );
        }
        let _ = guild;
        Ok(())
    }

    /// Fails with a `MissingPermissions` user error when the bot is known
    /// to be unable to edit or delete scheduled event `event` of `guild`.
    /// Checks only an event the cache has: Manage Events, or Create
    /// Events when the bot created it (or the cache cannot tell who did),
    /// in the event's channel together with that channel's permissions,
    /// or guild-wide for an external event.
    pub(crate) fn edit_event(&self, guild: GuildId, event: ScheduledEventId) -> Result {
        #[cfg(feature = "cache")]
        if let Some((preflighter, _)) = &self.preflighter {
            use rda_model::permissions::preflight::{GuildAction, Preflight};
            use rda_model::scheduled_event::AnyScheduledEvent;
            let cache = preflighter.cache();
            let Some((channel, creator, base)) = cache
                .guild(guild)
                .filter(|cached| cached.state().has_structure())
                .and_then(|cached| {
                    // discord: developers/resources/guild-scheduled-event.mdx,
                    // "Guild Scheduled Event Permissions Requirements",
                    // "Modify/Delete Permissions" of each entity type.
                    let structure = cached.structure();
                    Some(match &**structure.scheduled_event(event)? {
                        AnyScheduledEvent::StageInstance(event) => (
                            event.channel_id,
                            event.creator_id,
                            Permissions::MANAGE_CHANNELS
                                | Permissions::MUTE_MEMBERS
                                | Permissions::MOVE_MEMBERS,
                        ),
                        AnyScheduledEvent::Voice(event) => (
                            event.channel_id,
                            event.creator_id,
                            Permissions::VIEW_CHANNEL | Permissions::CONNECT,
                        ),
                        AnyScheduledEvent::External(event) => {
                            (None, event.creator_id, Permissions::empty())
                        }
                        _ => return None,
                    })
                })
            else {
                return Ok(());
            };
            let created_by_bot = Self::created_by_bot(cache, creator);
            let Some(channel) = channel else {
                return self.enforce(
                    Some(guild),
                    preflighter.guild(guild, GuildAction::EditEvent { created_by_bot }),
                );
            };
            // Event permissions of a channel event are computed in its
            // channel, so overwrites count: try Manage Events, then
            // Create Events for the bot's own event.
            let check = |event: Permissions| {
                preflighter.guild_channel(guild, channel, ChannelAction::Require(base | event))
            };
            let manage = check(Permissions::MANAGE_EVENTS);
            if created_by_bot && matches!(manage, Preflight::Denied(_)) {
                let create = check(Permissions::CREATE_EVENTS);
                if !matches!(create, Preflight::Denied(_)) {
                    return self.enforce(Some(guild), create);
                }
            }
            return self.enforce(Some(guild), manage);
        }
        let _ = (guild, event);
        Ok(())
    }

    /// Fails with a `MissingPermissions` user error when the bot is known
    /// to be unable to edit or delete soundboard sound `sound` of `guild`:
    /// it needs Manage Expressions, or Create Expressions for a sound it
    /// created. The creator comes from the cached sound; without it,
    /// either permission passes.
    pub(crate) fn edit_sound(&self, guild: GuildId, sound: SoundboardSoundId) -> Result {
        // discord: developers/resources/soundboard.mdx, "Modify Guild
        // Soundboard Sound" and "Delete Guild Soundboard Sound".
        #[cfg(feature = "cache")]
        if let Some((preflighter, _)) = &self.preflighter {
            let cache = preflighter.cache();
            let creator = cache.guild(guild).and_then(|cached| {
                cached
                    .structure()
                    .soundboard_sound(sound)
                    .and_then(|sound| sound.user.as_ref().map(|user| user.id))
            });
            let created_by_bot = Self::created_by_bot(cache, creator);
            return self.enforce(
                Some(guild),
                preflighter.guild(
                    guild,
                    rda_model::permissions::preflight::GuildAction::EditExpression {
                        created_by_bot,
                    },
                ),
            );
        }
        let _ = (guild, sound);
        Ok(())
    }

    /// Whether the bot may have created something made by `creator`:
    /// `false` only when both the creator and the bot's own user are
    /// known and differ.
    #[cfg(feature = "cache")]
    fn created_by_bot(cache: &rda_cache::Cache, creator: Option<UserId>) -> bool {
        match (creator, cache.current_user_id()) {
            (Some(creator), Some(me)) => creator == me,
            _ => true,
        }
    }

    /// Like [`channel`](Self::channel) with `required` for a message by
    /// `author`, only when the bot did not write it (its own messages need
    /// no extra permission). An unknown bot user checks `required`.
    /// Fails with a user error when the cache knows the bot's own user and
    /// `author` is someone else; passes when it cannot tell.
    pub(crate) fn own_message(&self, author: UserId) -> Result {
        #[cfg(feature = "cache")]
        if let Some((preflighter, _)) = &self.preflighter
            && preflighter
                .cache()
                .current_user_id()
                .is_some_and(|me| me != author)
        {
            return Err(Error::user("Only polls the bot sent can be ended."));
        }
        let _ = author;
        Ok(())
    }

    pub(crate) fn others_message(
        &self,
        channel: ChannelId,
        author: UserId,
        required: Permissions,
    ) -> Result {
        #[cfg(feature = "cache")]
        if let Some((preflighter, _)) = &self.preflighter {
            let required = if preflighter.cache().current_user_id() == Some(author) {
                Permissions::empty()
            } else {
                required
            };
            return self.enforce(
                preflighter.cache().guild_of_channel(channel),
                preflighter.channel(channel, ChannelAction::Require(required)),
            );
        }
        let _ = (channel, author, required);
        Ok(())
    }
}
