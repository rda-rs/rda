//! Methods on Discord IDs and messages: `channel_id.send(&ctx, "..")`,
//! `user_id.send(&ctx, "..")`, `message.edit(&ctx, "..")`. They are traits
//! because the types come from another crate; the
//! [prelude](crate::prelude) brings them into scope.
//!
//! The first argument is anything that can reach Discord ([`AsHttp`]): a
//! handler context or the [`Http`] client itself.
//!
//! # Outgoing middleware
//!
//! Messages sent or edited through a handler context, or the context of a
//! task or job the client runs, pass the client's
//! [outgoing middleware](crate::middleware::point::Outgoing) first, like
//! interaction replies: a middleware can change them or stop them, and
//! the helper then fails with the middleware's error. Through the [`Http`]
//! client they do not: `Http` is the transport layer, usable without a
//! client, so it knows no client's middleware. Pass the context, not
//! `ctx.http()`, to keep the middleware in the path.
//!
//! # Permission preflight
//!
//! Unless [`ClientBuilder::preflight`] turns it
//! off, the helpers called through a handler context first check against
//! the cache whether Discord would refuse the request for lack of
//! permissions, and fail with a
//! [`MissingPermissions`](crate::error::ErrorKind::MissingPermissions)
//! user error instead of sending it. Each helper's docs name the
//! permissions it checks; when the cache cannot tell, the request is sent.
//! The check runs when the returned future is first polled. See
//! [`helpers::preflight`].
//!
#![cfg_attr(
    all(feature = "gateway", feature = "cache"),
    doc = "[`ClientBuilder::preflight`]: crate::client::ClientBuilder::preflight"
)]
#![cfg_attr(
    not(all(feature = "gateway", feature = "cache")),
    doc = "[`ClientBuilder::preflight`]: crate#feature-flags"
)]
#![cfg_attr(
    feature = "cache",
    doc = "[`helpers::preflight`]: crate::helpers::preflight"
)]
#![cfg_attr(
    not(feature = "cache"),
    doc = "[`helpers::preflight`]: crate#feature-flags"
)]

use std::fmt;
use std::future::IntoFuture;
use std::sync::Arc;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_http::api::{
    BanUserFromGuildRequest, BulkBanUsersFromGuildRequest, CreateDmRequest, CreateMessageRequest,
    MessageReferenceRequest, UpdateMessageRequest,
};
use rda_http::builders::Reply;
use rda_http::client::Http;
use rda_http::error::codes;
use rda_http::paginate::{AnswerVoters, ChannelMessages, GuildBans, ScheduledEventUsers};
use rda_model::automod::AutoModerationRule;
use rda_model::channel::{Channel, ChannelType, DmChannel, StageInstance, Threads};
use rda_model::guild::{
    Emoji, GuildBan, GuildChannel, GuildJoinRequest, GuildMember, GuildPreview, GuildRole,
    GuildSticker, GuildTemplate, GuildWelcomeScreen, GuildWithCounts, Integration, SoundboardSound,
    VanityUrl, WidgetSettings,
};
use rda_model::id::{
    AutoModerationRuleId, ChannelId, EmojiId, GuildId, IntegrationId, JoinRequestId, MessageId,
    RoleId, ScheduledEventExceptionId, ScheduledEventId, SoundboardSoundId, StickerId, UserId,
};
use rda_model::invite::Invite;
use rda_model::message::{Message, MessageFlags, MessageReferenceType, MessageType, ReactionEmoji};
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::{ChannelAction, MemberAction, RoleAction};
use rda_model::timestamp::Timestamp;
use rda_model::user::User;
use rda_model::voice::VoiceRegion;
use rda_model::webhook::Webhook;

use crate::error::{Error, Result};
#[cfg(feature = "gateway")]
use crate::event::EventCtx;
use crate::helpers::overwrites::EditOverwrite;
use crate::helpers::positions::{SetChannelPosition, SetRolePosition};
use crate::interaction::autocomplete::AutocompleteCtx;
use crate::interaction::component::ComponentCtx;
use crate::interaction::ctx::Ctx;
use crate::interaction::modal::ModalCtx;
use crate::middleware::{Chain, OutgoingKind, point};
use crate::setup::IntoCommands;

mod add_member;
mod application_edit;
mod attachments;
mod audit_log;
mod automod;
mod channel_actions;
mod channels;
mod clone_channel;
pub(crate) mod emojis;
mod forum_tags;
mod guild_edit;
mod guild_info;
mod image;
mod incidents;
mod invite_users;
mod invites;
mod join_requests;
mod lobbies;
mod member_edit;
mod members;
mod message_actions;
mod message_ref;
mod message_search;
mod occurrences;
mod onboarding;
mod profile;
mod roles;
mod scheduled_events;
mod soundboard;
mod stage;
mod stickers;
mod templates;
mod transcript;
mod webhooks;

pub use add_member::AddMember;
pub use application_edit::{EditApplication, edit_application};
#[cfg(not(target_arch = "wasm32"))]
pub use attachments::SaveAttachment;
pub use attachments::{AttachmentExt, DownloadAttachment};
pub use audit_log::AuditLog;
pub use automod::{
    AutoModAction, AutoModTrigger, CreateAutoModRule, DeleteAutoModRule, EditAutoModRule,
};
pub use channel_actions::{DeleteOverwrite, FollowChannel, SetVoiceStatus};
pub use channels::{
    CreateChannel, CreateMessageThread, CreatePost, CreateThread, DeleteChannel, EditChannel,
    EditThread, Purge,
};
pub use clone_channel::{CloneChannel, SyncOverwrites};
pub use emojis::{CreateEmoji, DeleteEmoji, EditEmoji};
pub use forum_tags::ForumTagDraft;
pub use guild_edit::EditGuild;
pub use guild_info::{DeleteIntegration, EditWidget};
pub use incidents::EditIncidentActions;
pub use invite_users::{InviteUsers, invite_users};
pub use invites::{CreateInvite, DeleteInvite, FetchInvite, fetch_invite};
pub use join_requests::{FetchJoinRequests, RejectJoinRequest};
pub use lobbies::{LobbyIdExt, SaveLobby, create_lobby};
pub use member_edit::{AddRoles, ChangeRoles, EditMember, RemoveRoles};
pub use members::{Prune, PruneDryRun, SearchMembers};
pub use message_actions::{BulkDelete, DeleteMessage, MoveMembers, PinMessage, SwitchInvites};
pub use message_ref::{AsMessage, MessageRef, PollState, Reference};
pub use message_search::{FoundMessages, SearchMessages};
pub use occurrences::{EditOccurrence, Occurrence};
pub use onboarding::{
    EditOnboarding, EditWelcomeScreen, PromptDraft, PromptOptionDraft, WelcomeChannel,
};
pub use profile::{EditGuildProfile, EditProfile, edit_profile};
pub use roles::{CreateRole, DeleteRole, EditRole};
pub use scheduled_events::{
    CreateScheduledEvent, EditScheduledEvent, EventLocation, FetchScheduledEvent,
    FetchScheduledEvents,
};
pub use soundboard::{
    CreateSoundboardSound, DeleteSoundboardSound, EditSoundboardSound, SendSoundboardSound,
    default_soundboard_sounds,
};
pub use stage::{CreateStageInstance, DeleteStageInstance, EditStageInstance};
pub use stickers::{CreateSticker, DeleteSticker, EditSticker, fetch_sticker_packs};
pub use templates::{CreateTemplate, EditTemplate, fetch_template};
pub use transcript::{FetchTranscript, Transcript, transcript};
pub use webhooks::{CreateWebhook, DeleteWebhook, EditWebhook, WebhookIdExt};

/// A least-privilege bot invite: [`Permissions::from_commands`] collects
/// the `bot_permissions` of a set of commands.
///
/// `Permissions` comes from `rda-model`, which knows nothing about
/// commands, so this is an extension trait; the [prelude](crate::prelude)
/// brings it into scope. A [`Router`](crate::interaction::router::Router)
/// that already has the commands registered answers the same with
/// [`Router::bot_permissions`](crate::interaction::router::Router::bot_permissions).
///
/// # Examples
///
/// The permissions for the bot's invite link, from the commands it
/// registers:
///
/// ```
/// use rda::prelude::*;
/// use rda_http::oauth::AuthorizationUrl;
/// use rda_model::id::ApplicationId;
///
/// /// Bans a member
/// #[command(guild_only, bot_permissions = BAN_MEMBERS)]
/// async fn ban(ctx: Ctx) -> Result {
///     ctx.reply("Banned").await?;
///     Ok(())
/// }
///
/// /// Clears messages
/// #[command(bot_permissions = MANAGE_MESSAGES | READ_MESSAGE_HISTORY)]
/// async fn purge(ctx: Ctx) -> Result {
///     ctx.reply("Purged").await?;
///     Ok(())
/// }
///
/// let commands = (ban, purge);
/// let permissions = Permissions::from_commands(&commands);
/// assert_eq!(
///     permissions,
///     Permissions::BAN_MEMBERS | Permissions::MANAGE_MESSAGES | Permissions::READ_MESSAGE_HISTORY
/// );
///
/// let app = ApplicationId::new(157730590492196864).unwrap();
/// let invite = AuthorizationUrl::bot(app).permissions(permissions).build()?;
/// assert!(invite.contains(&format!("permissions={}", permissions.bits())));
/// // Then register the same commands: `.commands(commands)`.
/// # Ok::<(), rda_http::oauth::AuthorizationUrlError>(())
/// ```
///
/// Only RDA implements this trait.
pub trait PermissionsExt: crate::sealed::Sealed {
    /// The union of the `bot_permissions` of `commands` (one command or a
    /// tuple, as [`ClientBuilder::commands`]
    /// takes), with every subcommand's and group's included: what to
    /// request in the bot's invite link so that each command has what it
    /// declared, and nothing more.
    ///
    /// Only declared requirements count. Permissions a handler needs but
    /// does not declare (with `bot_permissions` or the builder method of
    /// the same name) are not included, and `user_permissions` never are:
    /// they describe the user, not the bot. Creating emoji, stickers,
    /// soundboard sounds and scheduled events needs
    /// `CREATE_GUILD_EXPRESSIONS` and `CREATE_EVENTS`, not the matching
    /// `MANAGE_*` permissions; declare those.
    ///
    #[cfg_attr(
        feature = "gateway",
        doc = "[`ClientBuilder::commands`]: crate::client::ClientBuilder::commands"
    )]
    #[cfg_attr(
        not(feature = "gateway"),
        doc = "[`ClientBuilder::commands`]: crate#feature-flags"
    )]
    fn from_commands(commands: &impl IntoCommands) -> Permissions;
}

impl PermissionsExt for Permissions {
    fn from_commands(commands: &impl IntoCommands) -> Permissions {
        commands.bot_permissions()
    }
}

/// Something that can reach Discord: a handler context or the [`Http`]
/// client.
///
/// Implement it for a type of your own that wraps a context, forwarding
/// every method to the context, so that messages sent through your type
/// still pass the client's outgoing middleware. A reference to such a value
/// and an [`Arc`] of it can be used in its place.
pub trait AsHttp {
    /// The REST client.
    fn as_http(&self) -> &Http;

    /// The client's [outgoing middleware](crate::middleware::point::Outgoing),
    /// which messages sent or edited through this value pass before they
    /// are sent; `None` when there are none to run.
    ///
    /// The handler contexts, and the task and job contexts of a client,
    /// return their client's. The default, which
    /// [`Http`] keeps, is `None`: the REST client belongs to the transport
    /// layer and knows no client's middleware (see the
    /// [module docs](self)).
    fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
        None
    }

    /// The client's permission preflight, which the mutating helpers run
    /// before sending a request; `None` when it is off.
    ///
    /// The handler contexts return their client's when
    /// [`ClientBuilder::preflight`](crate::client::ClientBuilder::preflight)
    /// is on. The default, which [`Http`] keeps, is `None`: the REST client
    /// knows no cache. Override it in a wrapper of your own to check
    /// against a cache of your choice.
    #[cfg(feature = "cache")]
    fn preflighter(&self) -> Option<crate::helpers::preflight::Preflighter> {
        None
    }
}

impl AsHttp for Http {
    fn as_http(&self) -> &Http {
        self
    }
}

/// A reference reaches Discord as what it refers to does, so a generic
/// helper may be given `&ctx` or `&&ctx`.
impl<T: AsHttp + ?Sized> AsHttp for &T {
    fn as_http(&self) -> &Http {
        T::as_http(self)
    }

    fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
        T::outgoing_middleware(self)
    }

    #[cfg(feature = "cache")]
    fn preflighter(&self) -> Option<crate::helpers::preflight::Preflighter> {
        T::preflighter(self)
    }
}

/// A shared value reaches Discord as the value itself does, so a struct of
/// your own that several tasks hold in an `Arc` needs no `&*`.
impl<T: AsHttp + ?Sized> AsHttp for Arc<T> {
    fn as_http(&self) -> &Http {
        T::as_http(self)
    }

    fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
        T::outgoing_middleware(self)
    }

    #[cfg(feature = "cache")]
    fn preflighter(&self) -> Option<crate::helpers::preflight::Preflighter> {
        T::preflighter(self)
    }
}

impl AsHttp for Ctx {
    fn as_http(&self) -> &Http {
        self.http()
    }

    fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
        self.outgoing_chain()
    }

    #[cfg(feature = "cache")]
    fn preflighter(&self) -> Option<crate::helpers::preflight::Preflighter> {
        preflighter_in(self.states())
    }
}

impl AsHttp for ComponentCtx {
    fn as_http(&self) -> &Http {
        self.http()
    }

    fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
        self.interaction().responder.outgoing_chain()
    }

    #[cfg(feature = "cache")]
    fn preflighter(&self) -> Option<crate::helpers::preflight::Preflighter> {
        preflighter_in(&self.interaction().states)
    }
}

impl AsHttp for ModalCtx {
    fn as_http(&self) -> &Http {
        self.http()
    }

    fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
        self.interaction().responder.outgoing_chain()
    }

    #[cfg(feature = "cache")]
    fn preflighter(&self) -> Option<crate::helpers::preflight::Preflighter> {
        preflighter_in(&self.interaction().states)
    }
}

impl AsHttp for AutocompleteCtx {
    fn as_http(&self) -> &Http {
        self.interaction().responder.http()
    }

    fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
        self.interaction().responder.outgoing_chain()
    }

    #[cfg(feature = "cache")]
    fn preflighter(&self) -> Option<crate::helpers::preflight::Preflighter> {
        preflighter_in(&self.interaction().states)
    }
}

impl AsHttp for crate::interaction::router::ErrorCtx {
    fn as_http(&self) -> &Http {
        self.http()
    }

    fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
        self.outgoing_chain()
    }

    #[cfg(feature = "cache")]
    fn preflighter(&self) -> Option<crate::helpers::preflight::Preflighter> {
        self.state::<crate::helpers::preflight::Preflighter>()
            .ok()
            .map(|state| crate::helpers::preflight::Preflighter::clone(&state.0))
    }
}

#[cfg(all(feature = "flows", not(target_arch = "wasm32")))]
impl AsHttp for crate::flow::Flow {
    fn as_http(&self) -> &Http {
        self.http()
    }

    fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
        self.interaction().responder.outgoing_chain()
    }

    #[cfg(feature = "cache")]
    fn preflighter(&self) -> Option<crate::helpers::preflight::Preflighter> {
        preflighter_in(&self.interaction().states)
    }
}

#[cfg(feature = "gateway")]
impl AsHttp for EventCtx {
    fn as_http(&self) -> &Http {
        self.http()
    }

    fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
        self.outgoing()
    }

    #[cfg(feature = "cache")]
    fn preflighter(&self) -> Option<crate::helpers::preflight::Preflighter> {
        preflighter_in(self.states())
    }
}

/// The preflighter the client stored in `states`, if preflight is on.
#[cfg(feature = "cache")]
fn preflighter_in(
    states: &crate::interaction::ctx::States,
) -> Option<crate::helpers::preflight::Preflighter> {
    states
        .get::<crate::helpers::preflight::Preflighter>()
        .ok()
        .map(|state| crate::helpers::preflight::Preflighter::clone(&state.0))
}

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

/// The outgoing middleware of `via`, owned, for a helper's future.
pub(crate) fn outgoing_of(via: &impl AsHttp) -> Option<Chain<point::Outgoing>> {
    via.outgoing_middleware()
        .filter(|chain| !chain.is_empty())
        .cloned()
}

/// `reply` as the outgoing middleware in `chain` leave it.
pub(crate) async fn run_outgoing(
    chain: Option<&Chain<point::Outgoing>>,
    kind: OutgoingKind,
    reply: Reply,
) -> Result<Reply> {
    match chain {
        Some(chain) => chain.transform(kind, reply).await,
        None => Ok(reply),
    }
}

/// Methods on [`ChannelId`].
///
/// Only RDA implements this trait.
pub trait ChannelIdExt: crate::sealed::Sealed {
    /// Sends a new message to the channel. Like every outgoing message it
    /// pings nobody unless the [`Reply`] says so. Await it for the sent
    /// message.
    ///
    /// Sent through a context, the message passes the client's outgoing
    /// middleware first (as [`OutgoingKind::ChannelMessage`]); see the
    /// [module docs](self).
    ///
    /// # Errors
    ///
    /// Awaiting it fails with the middleware's error when an outgoing
    /// middleware stopped the message (nothing is sent then), with a
    /// validation error when the message breaks one of Discord's limits,
    /// and otherwise when Discord rejects it, for example without the Send
    /// Messages permission.
    /// While the bot is [gateway-only](crate::http::circuit#gateway-only-mode),
    /// the request waits for the REST circuit breakers to close (within
    /// its `max_wait`, at most 30 seconds) before failing with
    /// [`HttpError::CircuitOpen`](crate::http::error::HttpError::CircuitOpen).
    fn send(self, via: &impl AsHttp, reply: impl Into<Reply>) -> SendMessage;

    /// Fetches the channel or thread from Discord, past the cache: for a
    /// value that must be current, or a DM, which no cache keeps.
    ///
    /// Where a slightly old answer will do, `Resolver::channel` (feature
    /// `cache`) asks the cache first.
    ///
    /// Low-level equivalent: [`Api::get_channel`](rda_http::client::Api::get_channel).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request: `404` (error code 10003) for a
    /// channel that does not exist, `403` for one the bot does not see.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::model::channel::Channel;
    /// use rda::prelude::*;
    ///
    /// if let Channel::Guild(channel) = ctx.channel_id().fetch(&ctx).await? {
    ///     ctx.reply(channel.topic.as_deref().unwrap_or("No topic.")).await?;
    /// }
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "Get Channel".
    fn fetch(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Channel>>
    where
        Self: Sized + Into<ChannelId>,
    {
        let (http, channel) = (via.as_http().clone(), self.into());
        Box::pin(async move { Ok(http.api().get_channel(channel).await?) })
    }

    /// Deletes `messages` from the channel, with as few requests as
    /// possible: repeated IDs are dropped, a single message is deleted on
    /// its own, and more are deleted in bulk 100 at a time. Needs the
    /// Manage Messages permission.
    ///
    /// Discord deletes nothing in bulk that is older than two weeks, so
    /// messages older than that (by their ID's
    /// [`created_at`](rda_model::id::Id::created_at), on the client's
    /// clock) are deleted one at a time first. Each costs a request: leave
    /// them out when you only want the recent ones gone.
    ///
    /// With the [preflight](self#permission-preflight) on, more than one
    /// message is not deleted when the bot is known to lack Manage
    /// Messages.
    ///
    /// # Errors
    ///
    /// When Discord rejects a request (batches before it stay deleted;
    /// [`BulkDelete::outcome`] tells which), or a `MissingPermissions` user
    /// error from the preflight. A message that somebody deleted already is
    /// no error.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, spam: Vec<rda::model::id::MessageId>) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.channel_id().bulk_delete(&ctx, spam).reason("Spam wave").await?;
    /// # Ok(()) }
    /// ```
    fn bulk_delete(
        self,
        via: &impl AsHttp,
        messages: impl IntoIterator<Item = MessageId>,
    ) -> BulkDelete;

    /// The message the thread was started from: in a forum or media channel
    /// the post's first message, else the message in the parent channel.
    /// `None` when it was deleted, or when the thread was made without a
    /// message.
    ///
    /// One request for a post of a forum, up to three for other threads.
    /// Needs the Read Message History permission in the channel the message
    /// is in.
    ///
    /// # Errors
    ///
    /// A user error when the channel is no thread; otherwise when Discord
    /// rejects a request.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// if let Some(message) = ctx.channel_id().starter_message(&ctx).await? {
    ///     ctx.reply(format!("{} started this thread.", message.author.username)).await?;
    /// }
    /// # Ok(()) }
    /// ```
    // discord: developers/topics/threads.mdx, "Thread Fields" and "Forums"
    // (the thread has the ID of the message it was made from).
    fn starter_message(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Option<Message>>>
    where
        Self: Sized + Into<ChannelId>,
    {
        let (http, thread) = (via.as_http().clone(), self.into());
        Box::pin(async move {
            // The first message of a post is in the post itself.
            let own = message_if_there(&http, thread, thread.cast()).await?;
            if let Some(message) = own.filter(|message| !message.kind.is_system()) {
                return Ok(Some(message));
            }
            let Channel::Thread(found) = http.api().get_channel(thread).await? else {
                return Err(Error::user("Only a thread is started from a message."));
            };
            let Some(parent) = found.parent_id else {
                return Ok(None);
            };
            let message = message_if_there(&http, parent, thread.cast()).await?;
            // A thread made without a message can have the ID of the system
            // message that announces it.
            Ok(message.filter(|message| message.kind != MessageType::ThreadCreated))
        })
    }

    /// The channel's pinned messages, newest pin first, as a lazy pager
    /// (see [`Pins`](rda_http::paginate::Pins)).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use rda::prelude::*;
    /// # async fn run(ctx: Ctx, channel: ChannelId) -> Result {
    /// let pins = channel.pinned_messages(&ctx).limit(10).collect().await?;
    /// # let _ = pins;
    /// # Ok(())
    /// # }
    /// ```
    fn pinned_messages(self, via: &impl AsHttp) -> rda_http::paginate::Pins;

    /// Moves the channel within its group: above or below another channel
    /// of the same category and kind, to an index, or by an offset (see
    /// [`Placement`](crate::helpers::positions::Placement)). Needs the
    /// Manage Channels permission. Set an audit log reason on the returned
    /// [`SetChannelPosition`], then await it.
    ///
    /// The current order is fetched over REST (two requests: the channel,
    /// then the guild's channels), or read from the cache with
    /// [`SetChannelPosition::cached`], which also knows the channels the
    /// bot cannot view. Only the channels whose position has to change
    /// are sent, in one bulk update; nothing is sent when the channel is
    /// already in place. To move a channel to another category, use
    /// [`Api::bulk_update_guild_channels`](rda_http::client::Api::bulk_update_guild_channels) with
    /// [`ChannelPosition::parent`](rda_http::positions::ChannelPosition::parent).
    ///
    /// Low-level equivalent: [`Api::bulk_update_guild_channels`](rda_http::client::Api::bulk_update_guild_channels).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, rules: rda::model::id::ChannelId, news: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::helpers::positions::Placement;
    /// use rda::prelude::*;
    ///
    /// news.set_position(&ctx, Placement::Below(rules)).reason("Reorder").await?;
    /// # Ok(()) }
    /// ```
    ///
    #[cfg_attr(
        not(feature = "cache"),
        doc = "[`SetChannelPosition::cached`]: crate#feature-flags"
    )]
    fn set_position(
        self,
        via: &impl AsHttp,
        placement: crate::helpers::positions::Placement<rda_model::id::marker::ChannelMarker>,
    ) -> SetChannelPosition;

    /// Edits `target`'s permission overwrite in the channel, keeping what
    /// the edit does not mention: `edit` gets an empty
    /// [`OverwriteEdit`](crate::helpers::overwrites::OverwriteEdit) and
    /// returns it with the permissions to allow, deny and reset to
    /// inherited. Needs the Manage Roles permission, and the bot can only
    /// allow or deny permissions it has itself. Set an audit log reason on
    /// the returned [`EditOverwrite`], then await it.
    ///
    /// The current overwrite is read over REST (the channel), or from the
    /// cache with [`EditOverwrite::cached`]. Discord replaces the whole
    /// overwrite, so an edit made by someone else between the read and
    /// the write is lost; only edits to the same target race. When the
    /// merged overwrite allows and denies nothing it is removed, and when
    /// it does not change nothing is sent.
    ///
    /// Low-level equivalent: [`Api::set_channel_permission_overwrite`](rda_http::client::Api::set_channel_permission_overwrite)
    /// and [`Api::delete_channel_permission_overwrite`](rda_http::client::Api::delete_channel_permission_overwrite).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId, muted: rda::model::id::RoleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// channel
    ///     .edit_overwrite(&ctx, muted, |p| {
    ///         p.deny(Permissions::SEND_MESSAGES | Permissions::ADD_REACTIONS)
    ///             .inherit(Permissions::ATTACH_FILES)
    ///     })
    ///     .reason("Muted role")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    #[cfg_attr(
        not(feature = "cache"),
        doc = "[`EditOverwrite::cached`]: crate#feature-flags"
    )]
    fn edit_overwrite(
        self,
        via: &impl AsHttp,
        target: impl Into<crate::helpers::overwrites::OverwriteTarget>,
        edit: impl FnOnce(
            crate::helpers::overwrites::OverwriteEdit,
        ) -> crate::helpers::overwrites::OverwriteEdit,
    ) -> EditOverwrite;

    /// The channel's messages, newest first, as a lazy pager that fetches
    /// up to 100 per request while it is read. Bound it with
    /// [`limit`](ChannelMessages::limit),
    /// [`before`](ChannelMessages::before) and
    /// [`after`](ChannelMessages::after), or walk
    /// [`oldest_first`](ChannelMessages::oldest_first). Needs the View
    /// Channel and Read Message History permissions.
    ///
    /// Low-level equivalent: [`Api::list_messages`](rda_http::client::Api::list_messages).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let last_50 = channel.messages(&ctx).limit(50).collect().await?;
    /// let mut walk = channel.messages(&ctx);
    /// while let Some(message) = walk.next().await {
    ///     if message?.pinned {
    ///         break;
    ///     }
    /// }
    /// # let _ = last_50;
    /// # Ok(()) }
    /// ```
    fn messages(self, via: &impl AsHttp) -> ChannelMessages;

    /// Fetches the message `message` of the channel. Needs the View
    /// Channel and Read Message History permissions.
    ///
    /// # Errors
    ///
    /// When Discord rejects it: an unknown message (Discord error 10008)
    /// or missing permissions.
    fn message(self, via: &impl AsHttp, message: MessageId) -> BoxFuture<'static, Result<Message>>;

    /// Deletes the channel's `count` most recent messages, as a moderator's
    /// purge command does. Set an audit log reason on the returned
    /// [`Purge`], then await it for how many messages were deleted. Needs
    /// the Manage Messages and Read Message History permissions.
    ///
    /// The messages are fetched newest first and deleted with Discord's
    /// bulk endpoint, 100 per request (a single message with the normal
    /// delete). Discord deletes nothing in bulk that is older than two
    /// weeks, so the purge stops at the first message that old (by its
    /// ID's creation time, on the client's clock) and leaves it and
    /// everything older: deleting those one at a time could take a
    /// request each. The count it returns says how many were deleted;
    /// fewer than `count` means the channel ran out of recent messages.
    /// To delete chosen messages, old ones included, use
    /// [`bulk_delete`](Self::bulk_delete).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let deleted = channel.purge(&ctx, 50).reason("Spam wave").await?;
    /// ctx.reply(format!("Deleted {deleted} messages.")).ephemeral().await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/message.mdx, "Bulk Delete Messages".
    fn purge(self, via: &impl AsHttp, count: usize) -> Purge;

    /// Shows "the bot is typing" in the channel for 10 seconds, or until
    /// the bot sends a message. Use it before a reply that takes a few
    /// seconds to compute; a slash command's
    /// [`defer`](crate::interaction::ctx::Ctx::defer) does this for
    /// interactions.
    ///
    /// # Errors
    ///
    /// When Discord rejects it, for example without the Send Messages
    /// permission.
    // discord: developers/resources/channel.mdx, "Trigger Typing Indicator"
    // (expires after 10 seconds).
    fn typing(self, via: &impl AsHttp) -> BoxFuture<'static, Result>;

    /// Creates a thread named `name` (1 to 100 characters) in the channel,
    /// without a starter message: a public thread unless set
    /// [`private`](CreateThread::private), and in an announcement channel an
    /// [announcement thread](CreateThread::announcement). Set its options and an audit
    /// log reason on the returned [`CreateThread`], then await it for the
    /// thread. Needs the Create Public Threads permission (Create Private
    /// Threads for a private thread).
    ///
    /// To start a thread from a message, use
    /// [`MessageExt::create_thread`]; for a post in a forum or media
    /// channel, use [`create_post`](Self::create_post).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::model::channel::ThreadAutoArchiveDuration;
    /// use rda::prelude::*;
    ///
    /// let thread = channel
    ///     .create_thread(&ctx, "ticket-1234")
    ///     .private()
    ///     .invitable(false)
    ///     .auto_archive(ThreadAutoArchiveDuration::OneDay)
    ///     .reason("Ticket opened")
    ///     .await?;
    /// thread.id.add_thread_member(&ctx, ctx.user_id()).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "Start Thread without
    // Message".
    fn create_thread(self, via: &impl AsHttp, name: impl Into<String>) -> CreateThread;

    /// Creates a post named `name` (1 to 100 characters) in the forum or
    /// media channel: a public thread with a first message. Set the
    /// message ([`content`](CreatePost::content),
    /// [`embed`](CreatePost::embed), [`file`](CreatePost::file), or a
    /// whole [`message`](CreatePost::message)), the forum
    /// [`tags`](CreatePost::tag) and an audit log reason on the returned
    /// [`CreatePost`], then await it for the post's thread. The message
    /// is required. Needs the Send Messages permission in the channel.
    ///
    /// Created through a context, the message passes the client's outgoing
    /// middleware first (as [`OutgoingKind::ChannelMessage`]), so also its
    /// default for mentions.
    ///
    /// To change the tags of an existing post, use
    /// [`edit_thread`](Self::edit_thread) and
    /// [`EditThread::tags`].
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, forum: rda::model::id::ChannelId, question: rda::model::id::TagId) -> rda::Result {
    /// use rda::model::channel::ThreadAutoArchiveDuration;
    /// use rda::prelude::*;
    ///
    /// let post = forum
    ///     .create_post(&ctx, "Bot does not answer")
    ///     .content("Since the update the bot ignores slash commands.")
    ///     .tag(question)
    ///     .auto_archive(ThreadAutoArchiveDuration::SevenDay)
    ///     .await?;
    /// ctx.reply(format!("Posted: <#{}>", post.id)).ephemeral().await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "Start Thread in Forum or
    // Media Channel".
    fn create_post(self, via: &impl AsHttp, name: impl Into<String>) -> CreatePost;

    /// Archives the thread: it leaves the channel list and takes no edits
    /// until it is unarchived; a member's new message unarchives it unless
    /// it is also [locked](EditThread::locked). Chain more changes and an
    /// audit log reason on the returned [`EditThread`], then await it.
    /// Archiving a thread the bot did not create needs the Manage Threads
    /// permission.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, thread: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// thread.archive(&ctx).locked(true).reason("Ticket closed").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "Modify Channel", "JSON
    // Params (Thread)".
    fn archive(self, via: &impl AsHttp) -> EditThread;

    /// Locks the thread: only members with the Manage Threads permission
    /// can write in it or unarchive it. Needs that permission. Chain more
    /// changes on the returned [`EditThread`], such as
    /// [`archived`](EditThread::archived), then await it.
    fn lock(self, via: &impl AsHttp) -> EditThread;

    /// Unarchives the thread. Unarchiving a thread that is not locked
    /// needs only the Send Messages In Threads permission; a locked one
    /// needs Manage Threads. Chain more changes on the returned
    /// [`EditThread`] (an archived thread takes changes only together with
    /// unarchiving), then await it.
    fn unarchive(self, via: &impl AsHttp) -> EditThread;

    /// Unlocks the thread, so members can write in it again. Needs the
    /// Manage Threads permission. A locked thread is often archived too;
    /// chain [`archived(false)`](EditThread::archived) then.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, thread: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// thread.unlock(&ctx).archived(false).reason("Ticket reopened").await?;
    /// # Ok(()) }
    /// ```
    fn unlock(self, via: &impl AsHttp) -> EditThread
    where
        Self: Sized,
    {
        self.edit_thread(via).locked(false)
    }

    /// Changes the thread: chain what to change (name, slowmode,
    /// auto-archive, archived, locked, a forum post's tags) on the
    /// returned [`EditThread`],
    /// then await it. For a channel that is not a thread, use
    /// [`edit`](Self::edit).
    fn edit_thread(self, via: &impl AsHttp) -> EditThread;

    /// Adds `user` to the thread, which for a private thread lets them see
    /// it. The bot needs to be able to send messages in the thread. Adding
    /// a member twice changes nothing. An archived thread stays archived;
    /// Discord recommends to unarchive it first.
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows the bot
    /// cannot send in the thread; otherwise when Discord rejects it.
    // discord: developers/resources/channel.mdx, "Add Thread Member";
    // developers/topics/threads.mdx, "Active & Archived Threads".
    fn add_thread_member(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
    ) -> BoxFuture<'static, Result>;

    /// Removes `user` from the thread. Needs the Manage Threads permission,
    /// unless the bot created the private thread. An archived thread stays
    /// archived.
    ///
    /// # Errors
    ///
    /// When Discord rejects it, for example without that permission.
    // discord: developers/resources/channel.mdx, "Remove Thread Member".
    fn remove_thread_member(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
    ) -> BoxFuture<'static, Result>;

    /// Makes the bot join the thread, so it receives the thread's member
    /// events and shows in its member list. Joining a thread twice changes
    /// nothing. An archived thread stays archived.
    ///
    /// Lower-level equivalent: [`Api::join_thread`](rda_http::client::Api::join_thread).
    ///
    /// # Errors
    ///
    /// When Discord rejects it, for example for a thread the bot cannot see.
    // discord: developers/resources/channel.mdx, "Join Thread".
    fn join_thread(self, via: &impl AsHttp) -> BoxFuture<'static, Result>;

    /// Makes the bot leave the thread. An archived thread stays archived.
    ///
    /// Lower-level equivalent: [`Api::leave_thread`](rda_http::client::Api::leave_thread).
    ///
    /// # Errors
    ///
    /// When Discord rejects it, for example for a thread the bot cannot see.
    // discord: developers/resources/channel.mdx, "Leave Thread".
    fn leave_thread(self, via: &impl AsHttp) -> BoxFuture<'static, Result>;

    /// Changes the guild channel: chain what to change (name, topic, age
    /// restriction, slowmode, category, position) and an audit log reason
    /// on the returned [`EditChannel`], then await it. Needs the Manage
    /// Channels permission. For threads, use [`edit_thread`](Self::edit_thread);
    /// for permission overwrites, [`edit_overwrite`](Self::edit_overwrite).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// channel
    ///     .edit(&ctx)
    ///     .topic("Questions about the bot")
    ///     .slowmode(secs(30))
    ///     .reason("Too busy")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    fn edit(self, via: &impl AsHttp) -> EditChannel;

    /// Deletes the channel, or the thread. Deleting a category keeps its
    /// channels, which move out of it. A deleted guild channel cannot be
    /// restored. Set an audit log reason on the returned
    /// [`DeleteChannel`], then await it. Needs the Manage Channels
    /// permission (Manage Threads for a thread).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// channel.delete(&ctx).reason("Event is over").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "Delete/Close Channel".
    fn delete(self, via: &impl AsHttp) -> DeleteChannel;

    /// Creates an invite to the channel. Set how long it lasts, how often
    /// it can be used, whether it grants temporary membership, whether it
    /// must be new and an audit log reason on the returned
    /// [`CreateInvite`], then await it for the invite: its link is
    /// `https://discord.gg/` and its
    /// [`code`](rda_model::invite::GuildInvite::code).
    /// Needs the Create Instant Invite permission (Create Invite in the Discord client) in the channel.
    ///
    /// With the client's permission preflight on, a bot known to lack the
    /// permission gets a `MissingPermissions` user error and nothing is
    /// sent.
    ///
    /// Low-level equivalent: [`Api::create_channel_invite`](rda_http::client::Api::create_channel_invite).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, lobby: rda::model::id::ChannelId) -> rda::Result {
    /// use std::time::Duration;
    /// use rda::prelude::*;
    ///
    /// let invite = lobby
    ///     .create_invite(&ctx)
    ///     .max_age(Duration::from_secs(60 * 60))
    ///     .max_uses(1)
    ///     .unique()
    ///     .reason("Invite for a new member")
    ///     .await?;
    /// ctx.reply(format!("https://discord.gg/{}", invite.code)).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "Create Channel Invite".
    fn create_invite(self, via: &impl AsHttp) -> CreateInvite;

    /// Fetches the invites to the channel, with who made them and how often
    /// they were used. Needs the Manage Channels permission.
    ///
    /// For those of the whole server, use
    /// [`GuildIdExt::fetch_invites`].
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error from the preflight; otherwise when
    /// Discord rejects the request.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let invites = ctx.channel_id().fetch_invites(&ctx).await?;
    /// ctx.reply(format!("This channel has {} invites.", invites.len())).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "Get Channel Invites".
    fn fetch_invites(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Invite>>>
    where
        Self: Sized + Into<ChannelId>,
    {
        let (http, gate, channel) = (via.as_http().clone(), Gate::of(via), self.into());
        Box::pin(async move {
            let required = ChannelAction::Require(Permissions::MANAGE_CHANNELS);
            gate.channel(channel, required)?;
            Ok(http.api().list_channel_invites(channel).await?)
        })
    }

    /// The members of the thread this ID names, as a lazy
    /// [`ThreadMembers`](rda_http::paginate::ThreadMembers) pager: read it
    /// with `next` in a loop, or with `collect`. Each item has the server
    /// member too.
    ///
    /// Needs the `GUILD_MEMBERS` privileged intent to be enabled for the
    /// application in the Developer Portal, and access to the thread.
    ///
    /// Low-level equivalent: [`Api::list_thread_members`](rda_http::client::Api::list_thread_members).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, thread: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let members = thread.thread_members(&ctx).collect().await?;
    /// ctx.reply(format!("{} people are in this thread.", members.len())).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "List Thread Members".
    fn thread_members(self, via: &impl AsHttp) -> rda_http::paginate::ThreadMembers
    where
        Self: Sized + Into<ChannelId>,
    {
        via.as_http().thread_members(self.into())
    }

    /// Creates a webhook named `name` (1 to 80 characters, without
    /// `clyde` or `discord`) in the channel. Set its default avatar and an
    /// audit log reason on the returned [`CreateWebhook`], then await it
    /// for the webhook. Needs the Manage Webhooks permission in the channel.
    ///
    /// To post through it, turn it into
    /// [`WebhookCredentials`](rda_http::webhook::WebhookCredentials) for a
    /// [`WebhookHttp`](rda_http::webhook::WebhookHttp), as below. Keep the
    /// credentials (they are a secret) and use them again: a channel can have
    /// 15 webhooks.
    ///
    /// The bot receives what it posts this way as a `MessageCreate` event
    /// whose `webhook_id` is set; skip those in a handler that answers or
    /// copies messages.
    ///
    /// With the client's permission preflight on, a bot known to lack the
    /// permission gets a `MissingPermissions` user error and nothing is
    /// sent.
    ///
    /// Low-level equivalent: [`Api::create_webhook`](rda_http::client::Api::create_webhook).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, alerts: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// use rda::http::webhook::WebhookCredentials;
    ///
    /// let created = alerts.create_webhook(&ctx, "Alerts").reason("Monitoring").await?;
    /// let credentials = WebhookCredentials::try_from(&created)?;
    /// let webhook = WebhookHttp::with_http(ctx.http(), credentials);
    /// webhook.send("The disk is full.").username("Monitoring").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/webhook.mdx, "Create Webhook".
    fn create_webhook(self, via: &impl AsHttp, name: impl Into<String>) -> CreateWebhook;

    /// Fetches the channel's webhooks. Needs the Manage Webhooks
    /// permission in the channel.
    ///
    /// Low-level equivalent: [`Api::list_channel_webhooks`](rda_http::client::Api::list_channel_webhooks).
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the client's permission
    /// preflight knows the bot lacks Manage Webhooks; otherwise when
    /// Discord rejects the request.
    // discord: developers/resources/webhook.mdx, "Get Channel Webhooks".
    fn fetch_webhooks(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Webhook>>>;

    /// Starts a live stage in this stage channel with the topic `topic`
    /// (1 to 120 characters). Notify `@everyone`, link a scheduled event
    /// and set an audit log reason on the returned
    /// [`CreateStageInstance`], then await it for the stage instance. The
    /// bot must be a moderator of the stage: Manage Channels, Mute
    /// Members and Move Members in the channel (checked by the
    /// preflight). Discord ends a stage by itself some minutes after its
    /// last speaker left.
    ///
    /// Low-level equivalent: [`Api::create_stage_instance`](rda_http::client::Api::create_stage_instance).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, stage: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// stage.create_stage_instance(&ctx, "Weekly Q&A").notify_everyone().await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/stage-instance.mdx, "Create Stage
    // Instance" and "Auto Closing".
    fn create_stage_instance(
        self,
        via: &impl AsHttp,
        topic: impl Into<String>,
    ) -> CreateStageInstance;

    /// Fetches the live stage of this stage channel.
    ///
    /// Low-level equivalent: [`Api::get_stage_instance`](rda_http::client::Api::get_stage_instance).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example with an unknown stage
    /// instance error when the stage is not live.
    // discord: developers/resources/stage-instance.mdx, "Get Stage
    // Instance".
    fn fetch_stage_instance(self, via: &impl AsHttp) -> BoxFuture<'static, Result<StageInstance>>;

    /// Changes the topic of the live stage in this channel on the
    /// returned [`EditStageInstance`], then await it for the stage
    /// instance. Needs the same moderator permissions as
    /// [`create_stage_instance`](Self::create_stage_instance).
    ///
    /// Low-level equivalent: [`Api::update_stage_instance`](rda_http::client::Api::update_stage_instance).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, stage: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// stage.edit_stage_instance(&ctx).topic("Open questions").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/stage-instance.mdx, "Modify Stage
    // Instance".
    fn edit_stage_instance(self, via: &impl AsHttp) -> EditStageInstance;

    /// Ends the live stage in this channel. Set an audit log reason on the
    /// returned [`DeleteStageInstance`], then await it. Needs the same
    /// moderator permissions as
    /// [`create_stage_instance`](Self::create_stage_instance).
    ///
    /// Low-level equivalent: [`Api::delete_stage_instance`](rda_http::client::Api::delete_stage_instance).
    // discord: developers/resources/stage-instance.mdx, "Delete Stage
    // Instance".
    fn delete_stage_instance(self, via: &impl AsHttp) -> DeleteStageInstance;

    /// Plays the soundboard sound `sound` in this voice channel, for
    /// everyone connected to it. The bot must be connected to the channel
    /// (`rda::voice` joins it) and not be muted, deafened or
    /// suppressed, and needs Speak and Use Soundboard (checked by the
    /// preflight). For a sound of another guild, name that guild with
    /// [`from_guild`](SendSoundboardSound::from_guild); it needs Use
    /// External Sounds too. Default sounds come from
    /// [`default_soundboard_sounds`].
    ///
    /// Low-level equivalent: [`Api::send_soundboard_sound`](rda_http::client::Api::send_soundboard_sound).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, voice: rda::model::id::ChannelId,
    /// # sound: rda::model::id::SoundboardSoundId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// voice.send_soundboard_sound(&ctx, sound).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/soundboard.mdx, "Send Soundboard
    // Sound".
    fn send_soundboard_sound(
        self,
        via: &impl AsHttp,
        sound: SoundboardSoundId,
    ) -> SendSoundboardSound;

    /// Removes the permission overwrite of `target` (a role or a member)
    /// from the channel, so the guild's own permissions count again. Set an
    /// audit log reason on the returned [`DeleteOverwrite`], then await it.
    /// Needs the Manage Roles permission. To change single permissions, use
    /// [`edit_overwrite`](Self::edit_overwrite).
    ///
    /// Low-level equivalent: [`Api::delete_channel_permission_overwrite`](rda_http::client::Api::delete_channel_permission_overwrite).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId, muted: rda::model::id::RoleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// channel.delete_overwrite(&ctx, muted).reason("No longer needed").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "Delete Channel Permission".
    fn delete_overwrite(
        self,
        via: &impl AsHttp,
        target: impl Into<crate::helpers::overwrites::OverwriteTarget>,
    ) -> DeleteOverwrite
    where
        Self: Sized + Into<ChannelId>,
    {
        DeleteOverwrite::new(
            via.as_http().clone(),
            Gate::of(via),
            self.into(),
            target.into(),
        )
    }

    /// Follows this announcement channel: what is published in it is posted
    /// in the channel `target` too, through a webhook Discord makes there.
    /// Set an audit log reason on the returned [`FollowChannel`], then await
    /// it. Needs the Manage Webhooks permission in `target`. Deleting the
    /// webhook ends it.
    ///
    /// Low-level equivalent: [`Api::follow_channel`](rda_http::client::Api::follow_channel).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, news: rda::model::id::ChannelId, updates: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// news.follow(&ctx, updates).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "Follow Announcement
    // Channel".
    fn follow(self, via: &impl AsHttp, target: impl Into<ChannelId>) -> FollowChannel
    where
        Self: Sized + Into<ChannelId>,
    {
        FollowChannel::new(
            via.as_http().clone(),
            Gate::of(via),
            self.into(),
            target.into(),
        )
    }

    /// Sets the status shown under this voice channel's name, such as the
    /// song that plays (up to 500 characters); an empty one removes it. Set
    /// an audit log reason on the returned [`SetVoiceStatus`], then await
    /// it. Needs the Set Voice Channel Status permission, and Manage
    /// Channels too while the bot is not connected to the channel.
    ///
    /// Low-level equivalent: [`Api::update_voice_channel_status`](rda_http::client::Api::update_voice_channel_status).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, voice: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// voice.set_voice_status(&ctx, "Playing Ode to Joy").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "Set Voice Channel Status".
    fn set_voice_status(self, via: &impl AsHttp, status: impl Into<String>) -> SetVoiceStatus
    where
        Self: Sized + Into<ChannelId>,
    {
        SetVoiceStatus::new(
            via.as_http().clone(),
            Gate::of(via),
            self.into(),
            status.into(),
        )
    }

    /// Creates a channel like this one, in the same guild: its kind, topic,
    /// category, permission overwrites, tags and other settings, but not
    /// its messages, threads, webhooks and invites. Choose another name or
    /// category on the returned [`CloneChannel`], then await it for the new
    /// channel. Needs the Manage Channels permission.
    ///
    /// Clone a channel and delete the original to clear it completely.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::ext::ChannelIdExt as _;
    ///
    /// let copy = ctx.channel_id().clone_channel(&ctx).name("round-2").await?;
    /// copy.id.send(&ctx, "Here we go again!").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Create Guild Channel".
    fn clone_channel(self, via: &impl AsHttp) -> CloneChannel
    where
        Self: Sized + Into<ChannelId>,
    {
        CloneChannel::new(via.as_http().clone(), Gate::of(via), self.into())
    }

    /// Gives the channel the permission overwrites of its category, like the
    /// "Sync Now" button of the client: its own overwrites are replaced.
    /// Changing the category later does not change the channel again. Set an
    /// audit log reason on the returned [`SyncOverwrites`], then await it.
    /// Needs the Manage Channels and Manage Roles permissions in the channel.
    ///
    /// To sync a channel while moving it into a category, use
    /// [`ChannelPosition::lock_permissions`](rda_http::positions::ChannelPosition::lock_permissions).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::ext::ChannelIdExt as _;
    ///
    /// ctx.channel_id().sync_overwrites(&ctx).reason("Reset permissions").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "Modify Channel".
    fn sync_overwrites(self, via: &impl AsHttp) -> SyncOverwrites
    where
        Self: Sized + Into<ChannelId>,
    {
        SyncOverwrites::new(via.as_http().clone(), Gate::of(via), self.into())
    }
}

/// `duration` in whole seconds, as Discord takes it. A part of a second
/// counts as one, so a short duration does not become 0, which often means
/// "none" or "forever".
fn whole_seconds(duration: Duration) -> i64 {
    let seconds = duration
        .as_secs()
        .saturating_add(u64::from(duration.subsec_nanos() > 0));
    i64::try_from(seconds).unwrap_or(i64::MAX)
}

/// The newest creation time, in Unix milliseconds on `http`'s clock, of a
/// message too old to be deleted in bulk. A small margin keeps a message
/// that ages during the request out of the batch.
fn bulk_delete_cutoff(http: &Http) -> i64 {
    http.clock().wall().as_unix_millis() - BULK_DELETE_MAX_AGE_MILLIS
        + BULK_DELETE_AGE_MARGIN_MILLIS
}

// discord: developers/resources/message.mdx, "Bulk Delete Messages": 2 to
// 100 IDs per request, no duplicates, none older than two weeks.
const BULK_DELETE_MAX: usize = rda_model::limits::BULK_DELETE_MESSAGES;
const BULK_DELETE_MAX_AGE_MILLIS: i64 = 14 * 24 * 60 * 60 * 1000;
const BULK_DELETE_AGE_MARGIN_MILLIS: i64 = 60 * 1000;

impl ChannelIdExt for ChannelId {
    fn send(self, via: &impl AsHttp, reply: impl Into<Reply>) -> SendMessage {
        SendMessage::new(via, To::Channel(self), reply.into())
    }

    fn bulk_delete(
        self,
        via: &impl AsHttp,
        messages: impl IntoIterator<Item = MessageId>,
    ) -> BulkDelete {
        let mut seen = std::collections::HashSet::new();
        let messages = messages.into_iter().filter(|id| seen.insert(*id));
        let messages = messages.collect();
        BulkDelete::new(via.as_http().clone(), Gate::of(via), self, messages)
    }

    fn pinned_messages(self, via: &impl AsHttp) -> rda_http::paginate::Pins {
        via.as_http().pinned_messages(self)
    }

    fn set_position(
        self,
        via: &impl AsHttp,
        placement: crate::helpers::positions::Placement<rda_model::id::marker::ChannelMarker>,
    ) -> SetChannelPosition {
        SetChannelPosition::new(via.as_http().clone(), self, placement)
    }

    fn edit_overwrite(
        self,
        via: &impl AsHttp,
        target: impl Into<crate::helpers::overwrites::OverwriteTarget>,
        edit: impl FnOnce(
            crate::helpers::overwrites::OverwriteEdit,
        ) -> crate::helpers::overwrites::OverwriteEdit,
    ) -> EditOverwrite {
        let edit = edit(crate::helpers::overwrites::OverwriteEdit::new());
        EditOverwrite::new(
            via.as_http().clone(),
            Gate::of(via),
            self,
            target.into(),
            edit,
        )
    }

    fn messages(self, via: &impl AsHttp) -> ChannelMessages {
        via.as_http().channel_messages(self)
    }

    fn message(self, via: &impl AsHttp, message: MessageId) -> BoxFuture<'static, Result<Message>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().get_message(self, message).await?) })
    }

    fn purge(self, via: &impl AsHttp, count: usize) -> Purge {
        Purge::new(via.as_http().clone(), Gate::of(via), self, count)
    }

    fn typing(self, via: &impl AsHttp) -> BoxFuture<'static, Result> {
        let http = via.as_http().clone();
        Box::pin(async move {
            http.api().trigger_typing_indicator(self).await?;
            Ok(())
        })
    }

    fn create_thread(self, via: &impl AsHttp, name: impl Into<String>) -> CreateThread {
        CreateThread::new(via.as_http().clone(), Gate::of(via), self, name.into())
    }

    fn create_post(self, via: &impl AsHttp, name: impl Into<String>) -> CreatePost {
        CreatePost::new(via, self, name.into())
    }

    fn archive(self, via: &impl AsHttp) -> EditThread {
        self.edit_thread(via).archived(true)
    }

    fn lock(self, via: &impl AsHttp) -> EditThread {
        self.edit_thread(via).locked(true)
    }

    fn unarchive(self, via: &impl AsHttp) -> EditThread {
        self.edit_thread(via).archived(false)
    }

    fn edit_thread(self, via: &impl AsHttp) -> EditThread {
        EditThread::new(via.as_http().clone(), Gate::of(via), self)
    }

    fn add_thread_member(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
    ) -> BoxFuture<'static, Result> {
        let user = user.into();
        let (http, gate) = (via.as_http().clone(), Gate::of(via));
        Box::pin(async move {
            gate.channel(self, ChannelAction::SendMessage)?;
            Ok(http.api().add_thread_member(self, user).await?)
        })
    }

    fn remove_thread_member(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
    ) -> BoxFuture<'static, Result> {
        let user = user.into();
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().delete_thread_member(self, user).await?) })
    }

    fn join_thread(self, via: &impl AsHttp) -> BoxFuture<'static, Result> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().join_thread(self).await?) })
    }

    fn leave_thread(self, via: &impl AsHttp) -> BoxFuture<'static, Result> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().leave_thread(self).await?) })
    }

    fn edit(self, via: &impl AsHttp) -> EditChannel {
        EditChannel::new(via.as_http().clone(), Gate::of(via), self)
    }

    fn delete(self, via: &impl AsHttp) -> DeleteChannel {
        DeleteChannel::new(via.as_http().clone(), self)
    }

    fn create_invite(self, via: &impl AsHttp) -> CreateInvite {
        CreateInvite::new(via.as_http().clone(), Gate::of(via), self)
    }

    fn create_webhook(self, via: &impl AsHttp, name: impl Into<String>) -> CreateWebhook {
        CreateWebhook::new(via.as_http().clone(), Gate::of(via), self, name.into())
    }

    fn fetch_webhooks(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Webhook>>> {
        let (http, gate) = (via.as_http().clone(), Gate::of(via));
        Box::pin(async move {
            // discord: developers/resources/webhook.mdx, "Get Channel
            // Webhooks" (MANAGE_WEBHOOKS).
            gate.channel(self, ChannelAction::Require(Permissions::MANAGE_WEBHOOKS))?;
            Ok(http.api().list_channel_webhooks(self).await?)
        })
    }

    fn create_stage_instance(
        self,
        via: &impl AsHttp,
        topic: impl Into<String>,
    ) -> CreateStageInstance {
        CreateStageInstance::new(via.as_http().clone(), Gate::of(via), self, topic.into())
    }

    fn fetch_stage_instance(self, via: &impl AsHttp) -> BoxFuture<'static, Result<StageInstance>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().get_stage_instance(self).await?) })
    }

    fn edit_stage_instance(self, via: &impl AsHttp) -> EditStageInstance {
        EditStageInstance::new(via.as_http().clone(), Gate::of(via), self)
    }

    fn delete_stage_instance(self, via: &impl AsHttp) -> DeleteStageInstance {
        DeleteStageInstance::new(via.as_http().clone(), Gate::of(via), self)
    }

    fn send_soundboard_sound(
        self,
        via: &impl AsHttp,
        sound: SoundboardSoundId,
    ) -> SendSoundboardSound {
        SendSoundboardSound::new(via.as_http().clone(), Gate::of(via), self, sound)
    }
}

/// Methods on [`UserId`].
///
/// Only RDA implements this trait.
pub trait UserIdExt: crate::sealed::Sealed {
    /// Sends the user a direct message, opening the DM channel first.
    /// Fails when the user does not accept DMs from the bot or shares no
    /// server with it, which is common: handle that error (see
    /// [`Error::is_dm_closed`]) rather than relying on DMs.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let sent = ctx.user_id().send(&ctx, "Here is your invite code.").await;
    /// if let Err(error) = sent {
    ///     if !error.is_dm_closed() {
    ///         return Err(error);
    ///     }
    ///     ctx.reply("Your DMs are closed; open them and try again.")
    ///         .ephemeral()
    ///         .await?;
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// Sent through a context, the message passes the client's outgoing
    /// middleware first (as [`OutgoingKind::ChannelMessage`]), before the
    /// DM channel is opened; see the [module docs](self).
    fn send(self, via: &impl AsHttp, reply: impl Into<Reply>) -> SendMessage;

    /// Fetches the user from Discord, always with a request: their
    /// username, display name, avatar and banner as they are now. To take
    /// a cached copy when there is one, use the context's resolver,
    /// `ctx.resolve().user(id)` (`Resolver::user`, feature `cache`).
    ///
    /// Lower-level equivalent: [`Api::get_user`](rda_http::client::Api::get_user).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, id: rda::model::id::UserId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let user = id.fetch(&ctx).await?;
    /// ctx.reply(format!("That is {}.", user.display_name())).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// When Discord rejects the request: `404` (error code 10013) for an
    /// unknown user.
    // discord: developers/resources/user.mdx, "Get User".
    fn fetch(self, via: &impl AsHttp) -> BoxFuture<'static, Result<User>>;
}

impl UserIdExt for UserId {
    fn fetch(self, via: &impl AsHttp) -> BoxFuture<'static, Result<User>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().get_user(self).await?) })
    }

    fn send(self, via: &impl AsHttp, reply: impl Into<Reply>) -> SendMessage {
        SendMessage::new(via, To::User(self), reply.into())
    }
}

#[derive(Clone, Copy, Debug)]
enum To {
    Channel(ChannelId),
    User(UserId),
}

/// A new message, from [`ChannelIdExt::send`], [`UserIdExt::send`] or
/// [`MessageExt::reply_to`]. Await it to send.
#[must_use = "a message is sent only when it is awaited"]
pub struct SendMessage {
    http: Http,
    outgoing: Option<Chain<point::Outgoing>>,
    gate: Gate,
    to: To,
    /// The message this one replies to.
    answers: Option<MessageId>,
    ping_reply: bool,
    reply: Reply,
}

impl SendMessage {
    fn new(via: &impl AsHttp, to: To, reply: Reply) -> Self {
        Self {
            http: via.as_http().clone(),
            outgoing: outgoing_of(via),
            gate: Gate::of(via),
            to,
            answers: None,
            ping_reply: false,
            reply,
        }
    }

    /// Makes it a reply to `message`.
    fn answering(mut self, message: MessageId) -> Self {
        self.answers = Some(message);
        self
    }

    /// Lets a reply ([`MessageExt::reply_to`]) ping the author of the
    /// message it answers; by default it does not. It changes nothing for
    /// a message that is not a reply.
    pub fn ping_reply(self) -> Self {
        self.ping_reply_if(true)
    }

    /// Lets a reply ping the author of the message it answers if
    /// `condition` is true and leaves them unpinged if it is false; see
    /// [`ping_reply`](Self::ping_reply).
    pub fn ping_reply_if(mut self, condition: bool) -> Self {
        self.ping_reply = condition;
        self
    }

    /// Changes the message with `change`, for example to add a file to a
    /// text: `channel.send(&ctx, "Here it is.").with(|reply|
    /// reply.file(upload))`.
    pub fn with(mut self, change: impl FnOnce(Reply) -> Reply) -> Self {
        self.reply = change(self.reply);
        self
    }
}

impl fmt::Debug for SendMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SendMessage")
            .field("to", &self.to)
            .field("answers", &self.answers)
            .field("reply", &self.reply)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for SendMessage {
    type Output = Result<Message>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the message.
    ///
    /// # Errors
    ///
    /// The middleware's error when an outgoing middleware stopped the
    /// message (nothing is sent then); a validation error when the message
    /// breaks one of Discord's limits; a
    /// [`MissingPermissions`](crate::error::ErrorKind::MissingPermissions)
    /// user error when the [preflight](self#permission-preflight) knows the
    /// bot cannot send in the channel (View Channel and Send Messages, or
    /// Send Messages In Threads in a thread, Send Polls for a message
    /// with a [poll](Reply::poll), Send Voice Messages for a
    /// [voice message](Reply::voice_message), and Read Message History for
    /// a reply to a message); otherwise when Discord rejects it:
    /// missing permissions in the channel, or a user who does not accept
    /// DMs. After a network error or a server error the message is tried
    /// again: Discord posts it once, by its [nonce](Reply::nonce), or by one
    /// it gets if it has none. With
    /// [`message_nonces`](rda_http::client::HttpBuilder::message_nonces) off
    /// a message without a nonce is not, since it may have arrived.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut reply = run_outgoing(
                self.outgoing.as_ref(),
                OutgoingKind::ChannelMessage,
                self.reply,
            )
            .await?;
            reply.validate_new_for(&self.http)?;
            let channel = match self.to {
                To::Channel(channel) => {
                    self.gate.channel(channel, ChannelAction::SendMessage)?;
                    if reply.has_poll() {
                        // discord: developers/topics/permissions.mdx,
                        // "Bitwise Permission Flags" (SEND_POLLS).
                        let required = ChannelAction::Require(Permissions::SEND_POLLS);
                        self.gate.channel(channel, required)?;
                    }
                    if reply.is_voice_message() {
                        // discord: developers/topics/permissions.mdx,
                        // "Bitwise Permission Flags" (SEND_VOICE_MESSAGES).
                        let required = ChannelAction::Require(Permissions::SEND_VOICE_MESSAGES);
                        self.gate.channel(channel, required)?;
                    }
                    if self.answers.is_some() {
                        // discord: developers/resources/message.mdx, "Create
                        // Message", "Limitations".
                        let required = ChannelAction::Require(Permissions::READ_MESSAGE_HISTORY);
                        self.gate.channel(channel, required)?;
                    }
                    channel
                }
                To::User(user) => dm_channel(&self.http, user).await?,
            };
            let files = reply.take_files();
            let reply = repeatable(&self.http, reply);
            let safe_to_repeat = reply.has_nonce();
            let reference = self
                .answers
                .map(|message| MessageReferenceRequest::new(message).fail_if_not_exists(false));
            let body = reply.into_message(reference, self.ping_reply);
            let create = |channel, body| {
                self.http
                    .api()
                    .create_message(channel, body)
                    .files(&files)
                    .idempotent_if(safe_to_repeat)
            };
            let To::User(user) = self.to else {
                return Ok(create(channel, body).await?);
            };
            match create(channel, body.clone()).await {
                // The remembered channel is no longer the DM with the user.
                Err(error) if error.code() == Some(codes::UNKNOWN_CHANNEL) => {
                    self.http.dm_channels().remove(user);
                    let channel = dm_channel(&self.http, user).await?;
                    Ok(create(channel, body).await?)
                }
                sent => Ok(sent?),
            }
        })
    }
}

/// The new channel message `reply` with a nonce, unless the client makes
/// none, so that sending it twice posts it once.
pub(crate) fn repeatable(http: &Http, reply: Reply) -> Reply {
    if http.message_nonces() {
        reply.random_nonce()
    } else {
        reply
    }
}

/// The bot's DM channel with `user`: the one the client remembers, else the
/// one Discord opens.
async fn dm_channel(http: &Http, user: UserId) -> Result<ChannelId> {
    if let Some(channel) = http.dm_channels().get(user) {
        return Ok(channel);
    }
    let body = CreateDmRequest::new().recipient_id(user);
    // discord: developers/resources/user.mdx, "Create DM": a channel that
    // exists already is returned.
    let DmChannel::Dm(dm) = http.api().create_dm(body).idempotent().await? else {
        return Err(Error::internal(
            "Discord answered a DM request with a channel that is not a DM",
        ));
    };
    http.dm_channels().insert(user, dm.id);
    Ok(dm.id)
}

/// Methods on a message: a [`Message`] such as one
/// [`ChannelIdExt::send`] returned, a received message (the
/// [`MessageCreate`] event or its gateway payload), a cached message, or a
/// [`MessageRef`] built from two IDs; every [`AsMessage`] type.
///
/// Every one of them takes the same shape, `message.react(&ctx, "👍")`,
/// whatever the message type; in an event handler, take an `EventCtx`
/// next to the [`MessageCreate`] event and pass that.
///
#[cfg_attr(
    feature = "gateway",
    doc = "[`MessageCreate`]: crate::event::MessageCreate"
)]
#[cfg_attr(
    not(feature = "gateway"),
    doc = "[`MessageCreate`]: rda_model::gateway::MessageCreate"
)]
///
/// With the [preflight](self#permission-preflight) on, the methods that
/// need a permission check it first (deleting, suppressing embeds or
/// crossposting another user's message: Manage Messages; clearing
/// reactions: Manage Messages; reacting: Read Message History; pinning and
/// unpinning: Pin Messages; starting a thread: Create Public Threads;
/// forwarding: sending in the target channel) and fail with a
/// [`MissingPermissions`](crate::error::ErrorKind::MissingPermissions)
/// user error, sending nothing, when the bot is known to lack it.
///
/// A message type of your own gets all of these methods by implementing
/// [`AsMessage`].
pub trait MessageExt: AsMessage {
    /// Edits the message; only what `reply` sets changes. The bot can edit
    /// only its own messages. Files in `reply` replace the message's
    /// attachments; without files they are kept. To keep some of them next
    /// to new ones use [`Reply::keep_file`], to remove them all
    /// [`Reply::clear_files`].
    ///
    /// Through a context, the edit passes the client's outgoing middleware
    /// first (as [`OutgoingKind::MessageEdit`]); see the
    /// [module docs](self).
    ///
    /// # Errors
    ///
    /// The middleware's error when an outgoing middleware stopped the edit
    /// (nothing is sent then); a validation error when the message breaks
    /// one of Discord's limits or carries a poll (a sent message cannot
    /// get one); otherwise when Discord rejects the edit,
    /// for example on another user's message.
    /// While the bot is [gateway-only](crate::http::circuit#gateway-only-mode),
    /// the request waits for the REST circuit breakers to close (within
    /// its `max_wait`, at most 30 seconds) before failing with
    /// [`HttpError::CircuitOpen`](crate::http::error::HttpError::CircuitOpen).
    fn edit(
        &self,
        via: &impl AsHttp,
        reply: impl Into<Reply>,
    ) -> BoxFuture<'static, Result<Message>>;

    /// Replies to the message with `reply`, in its channel. Await the
    /// returned [`SendMessage`] to send it.
    ///
    /// It works on every message the bot knows the IDs of: one it sent or
    /// fetched, the target of a message command, or a stored
    /// [`MessageRef`]. In a handler of a new message,
    /// `message.reply("..")` on the event is shorter and does the same.
    /// The answer of a command is [`Ctx::reply`](crate::interaction::ctx::Ctx::reply).
    ///
    /// The author of the message is not pinged unless
    /// [`ping_reply`](SendMessage::ping_reply) asks for it. When the
    /// message is deleted already, the reply is sent as a plain message.
    /// Through a context, it passes the client's outgoing middleware first
    /// (as [`OutgoingKind::ChannelMessage`]).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::ext::MessageRef;
    /// use rda::prelude::*;
    ///
    /// # async fn remind(ctx: Ctx, channel: ChannelId, message: MessageId) -> rda::Result {
    /// MessageRef::new(channel, message)
    ///     .reply_to(&ctx, "Here is your reminder!")
    ///     .ping_reply()
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Awaiting it fails as for [`ChannelIdExt::send`]; the bot also needs
    /// the Read Message History permission in a server. Discord does not
    /// allow replies to system messages, such as "a user joined".
    fn reply_to(&self, via: &impl AsHttp, reply: impl Into<Reply>) -> SendMessage
    where
        Self: AsMessage,
    {
        let message = self.message_ref();
        SendMessage::new(via, To::Channel(message.channel_id), reply.into()).answering(message.id)
    }

    /// Deletes the message. Deleting another user's message needs the
    /// Manage Messages permission in the channel.
    ///
    /// # Errors
    ///
    /// When Discord rejects it, for example without that permission.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, message: rda::model::message::Message) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// message.delete(&ctx).reason("Spam").await?;
    /// # Ok(()) }
    /// ```
    fn delete(&self, via: &impl AsHttp) -> DeleteMessage;

    /// Deletes the message after the time `after`, in the background: the
    /// call returns at once. Meant for short notes that clean themselves up.
    /// Deleting another user's message needs the Manage Messages permission.
    ///
    /// The wait is kept in memory. A bot that shuts down deletes the message
    /// right away, and one that crashes leaves it; for hours or days, use a
    /// durable job (`rda::jobs`). A failed deletion is logged, since the message is
    /// often gone already.
    ///
    /// For the answer to a command, set
    /// [`delete_after`](crate::interaction::reply::ReplyBuilder::delete_after)
    /// on the reply, which works for ephemeral answers too.
    ///
    /// # Errors
    ///
    /// An internal error when `via` belongs to no client (a task runner or
    /// job worker started by hand), so there is nothing to wait in.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let note = channel.send(&ctx, "The channel is open again.").await?;
    /// note.delete_after(&ctx, secs(10))?;
    /// # Ok(()) }
    /// ```
    fn delete_after(&self, via: &impl crate::context::Context, after: Duration) -> Result
    where
        Self: Sized + AsMessage,
    {
        let message = self.message_ref();
        let http = via.http().clone();
        crate::helpers::later::later(via, after, async move {
            http.api()
                .delete_message(message.channel_id, message.id)
                .await?;
            Ok(())
        })
    }

    /// Reacts to the message with `emoji`: a Unicode emoji such as `"👍"`,
    /// a custom one as `"name:id"` or `"<:name:id>"`, a guild
    /// [`Emoji`], an [`EmojiId`] (with its name as
    /// `(id, "name")`) or a received reaction's emoji; see
    /// [`ReactionEmoji`].
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, message: rda::model::message::Message, party: rda::model::guild::Emoji) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// message.react(&ctx, "👍").await?;
    /// message.react(&ctx, &party).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// When Discord rejects it: an unknown emoji, or missing the Add
    /// Reactions or Read Message History permission.
    /// While the bot is [gateway-only](crate::http::circuit#gateway-only-mode),
    /// the request waits for the REST circuit breakers to close (within
    /// its `max_wait`, at most 30 seconds) before failing with
    /// [`HttpError::CircuitOpen`](crate::http::error::HttpError::CircuitOpen).
    fn react(
        &self,
        via: &impl AsHttp,
        emoji: impl Into<ReactionEmoji>,
    ) -> BoxFuture<'static, Result>;

    /// Removes the bot's own `emoji` reaction (any emoji
    /// [`react`](Self::react) takes).
    ///
    /// # Errors
    ///
    /// When Discord rejects it, for example for an unknown emoji.
    /// While the bot is [gateway-only](crate::http::circuit#gateway-only-mode),
    /// the request waits for the REST circuit breakers to close (within
    /// its `max_wait`, at most 30 seconds) before failing with
    /// [`HttpError::CircuitOpen`](crate::http::error::HttpError::CircuitOpen).
    fn unreact(
        &self,
        via: &impl AsHttp,
        emoji: impl Into<ReactionEmoji>,
    ) -> BoxFuture<'static, Result>;

    /// Removes the `emoji` reaction of `user` (any emoji
    /// [`react`](Self::react) takes), for example so a reaction menu can be
    /// clicked again. Needs the Manage Messages permission; for the bot's
    /// own reaction use [`unreact`](Self::unreact).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, message: rda::model::message::Message) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// message.remove_reaction(&ctx, "👍", ctx.user_id()).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// When Discord rejects it: an unknown emoji, missing that permission,
    /// or a message in a DM.
    // discord: developers/resources/message.mdx, "Delete User Reaction".
    fn remove_reaction(
        &self,
        via: &impl AsHttp,
        emoji: impl Into<ReactionEmoji>,
        user: impl Into<UserId>,
    ) -> BoxFuture<'static, Result>
    where
        Self: AsMessage,
    {
        let user = user.into();
        let (http, gate, message) = (via.as_http().clone(), Gate::of(via), self.message_ref());
        let emoji = emoji.into().to_string();
        Box::pin(async move {
            gate.channel(message.channel_id, CLEAR_REACTIONS)?;
            Ok(http
                .api()
                .delete_user_message_reaction(message.channel_id, message.id, &emoji, user)
                .await?)
        })
    }

    /// The link that opens the message in Discord. Give the server the
    /// message is in, or `None` for a DM: Discord does not send it with
    /// every message.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::ext::{MessageExt, MessageRef};
    /// use rda::model::id::{ChannelId, GuildId, MessageId};
    ///
    /// let message = MessageRef::new(ChannelId::new(2).unwrap(), MessageId::new(3).unwrap());
    /// assert_eq!(
    ///     message.link(GuildId::new(1).unwrap()),
    ///     "https://discord.com/channels/1/2/3"
    /// );
    /// ```
    fn link(&self, guild: impl Into<Option<GuildId>>) -> String
    where
        Self: AsMessage,
    {
        let message = self.message_ref();
        rda_model::format::message_link(guild.into(), message.channel_id, message.id)
    }

    /// Removes every reaction from the message, everyone's and every
    /// emoji's. Needs the Manage Messages permission. To remove only one
    /// emoji's reactions, use [`clear_reaction`](Self::clear_reaction).
    ///
    /// # Errors
    ///
    /// When Discord rejects it, for example without that permission.
    fn clear_reactions(&self, via: &impl AsHttp) -> BoxFuture<'static, Result>;

    /// Removes everyone's `emoji` reactions from the message (any emoji
    /// [`react`](Self::react) takes); the other emoji's stay. Needs the
    /// Manage Messages permission.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, message: rda::model::message::Message) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// message.clear_reaction(&ctx, "👍").await?; // only the thumbs up
    /// message.clear_reactions(&ctx).await?;     // all that is left
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// When Discord rejects it: an unknown emoji, or missing that
    /// permission.
    fn clear_reaction(
        &self,
        via: &impl AsHttp,
        emoji: impl Into<ReactionEmoji>,
    ) -> BoxFuture<'static, Result>;

    /// Pins the message in its channel. Needs the Pin Messages permission.
    ///
    /// # Errors
    ///
    /// When Discord rejects it: missing the permission, or the channel
    /// already has the most pins Discord allows.
    fn pin(&self, via: &impl AsHttp) -> PinMessage;

    /// Unpins the message.
    ///
    /// # Errors
    ///
    /// When Discord rejects it, for example without the Pin Messages
    /// permission.
    fn unpin(&self, via: &impl AsHttp) -> PinMessage;

    /// Publishes a message in an announcement channel to the channels that
    /// follow it. Returns the published message.
    ///
    /// # Errors
    ///
    /// When Discord rejects it: not an announcement channel, already
    /// published, or missing permissions (Send Messages for the bot's own
    /// messages, Manage Messages for others').
    fn crosspost(&self, via: &impl AsHttp) -> BoxFuture<'static, Result<Message>>;

    /// Forwards the message to the channel `to`, the way the client's
    /// "Forward" does: a new message in `to` that carries a snapshot of
    /// this one (its [`message_snapshots`](Message::message_snapshots)).
    /// Returns the forwarding message.
    ///
    /// The snapshot is taken when the forward is sent; later edits of the
    /// original do not reach it. Only plain messages can be forwarded
    /// (default messages, replies and command responses, without a poll,
    /// call or activity), and the bot needs the View Channel permission in
    /// the original's channel as well as permission to send in `to`.
    ///
    /// A forward carries no [`Reply`] of its own, so it does not pass the
    /// outgoing middleware.
    ///
    /// # Errors
    ///
    /// A [user error](crate::Error::is_user) when the bot cannot read the
    /// message's content (Discord error 160014): in a server, enable the
    /// Message Content intent for the bot or forward only messages that
    /// mention it or that it sent. Otherwise an error when Discord rejects
    /// the forward: a kind of message that cannot be forwarded, or missing
    /// permissions.
    fn forward(
        &self,
        via: &impl AsHttp,
        to: impl Into<ChannelId>,
    ) -> BoxFuture<'static, Result<Message>>;

    /// Starts a thread named `name` (1 to 100 characters) from the message.
    /// Set its options and an audit log reason on the returned
    /// [`CreateMessageThread`], then await it for the thread. Needs the
    /// Create Public Threads permission.
    ///
    /// # Errors
    ///
    /// When awaited: a user error, before anything is sent, for a name that
    /// is empty or longer than 100 characters; otherwise when Discord rejects
    /// it: the message already has a thread, or the permission is missing.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, message: rda::model::message::Message) -> rda::Result {
    /// use rda::model::channel::ThreadAutoArchiveDuration;
    /// use rda::prelude::*;
    ///
    /// let thread = message
    ///     .create_thread(&ctx, "Discussion")
    ///     .auto_archive(ThreadAutoArchiveDuration::SevenDay)
    ///     .reason("New suggestion")
    ///     .await?;
    /// thread.id.send(&ctx, "What do you think?").await?;
    /// # Ok(()) }
    /// ```
    fn create_thread(&self, via: &impl AsHttp, name: impl Into<String>) -> CreateMessageThread
    where
        Self: AsMessage,
    {
        let message = self.message_ref();
        CreateMessageThread::new(
            via.as_http().clone(),
            Gate::of(via),
            message.channel_id,
            message.id,
            name.into(),
        )
    }

    /// Hides (`true`) or shows again (`false`) the link previews of the
    /// message. On another user's message this needs the Manage Messages
    /// permission. Returns the edited message.
    ///
    /// Only a flag changes, not the message's content, so the edit does not
    /// pass the outgoing middleware.
    ///
    /// # Errors
    ///
    /// When Discord rejects the edit, for example without that permission.
    fn suppress_embeds(
        &self,
        via: &impl AsHttp,
        suppress: bool,
    ) -> BoxFuture<'static, Result<Message>>;

    /// Ends the message's poll now, instead of when its duration runs out.
    /// Returns the message with the closed poll. Discord then counts the
    /// final votes and posts a poll result message, which arrives as a
    /// [`PollEnded`] event.
    ///
    /// The bot can end only the polls it sent itself.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use rda::prelude::*;
    /// # use rda::builders::poll::Poll;
    /// # async fn run(ctx: Ctx, channel: ChannelId) -> Result {
    /// let poll = Poll::new("Ship it today?").answer("Yes").answer("No");
    /// let message = channel.send(&ctx, Reply::new().poll(poll)).await?;
    /// // .. later, once enough people have voted:
    /// message.end_poll(&ctx).await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// It is checked before sending: a message without a poll, a poll that
    /// has already ended, and (when the client's cache knows the bot's own
    /// user) a poll another user sent fail without a request.
    ///
    /// # Errors
    ///
    /// A [user error](Error::is_user) for the checks above, or when Discord
    /// rejects it for the same reasons.
    ///
    #[cfg_attr(feature = "gateway", doc = "[`PollEnded`]: crate::event::PollEnded")]
    #[cfg_attr(not(feature = "gateway"), doc = "[`PollEnded`]: crate#feature-flags")]
    fn end_poll(&self, via: &impl AsHttp) -> BoxFuture<'static, Result<Message>>;

    /// The users who voted for answer `answer` of the message's poll, as a
    /// lazy pager that fetches up to 100 voters per request while it is
    /// read; see [`AnswerVoters`] for limits, order and page size.
    ///
    /// Answer IDs are numbered from 1 in the order the answers were added;
    /// a received poll lists them in its answers' `answer_id`.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use rda::prelude::*;
    /// # async fn run(ctx: Ctx, message: Message) -> Result {
    /// let mut voters = message.poll_voters(&ctx, 1);
    /// while let Some(user) = voters.next().await {
    ///     println!("{} picked the first answer", user?.username);
    /// }
    /// let everyone = message.poll_voters(&ctx, 2).collect().await?;
    /// # let _ = everyone;
    /// # Ok(())
    /// # }
    /// ```
    fn poll_voters(&self, via: &impl AsHttp, answer: u32) -> AnswerVoters;

    /// The users who reacted with `emoji` (any emoji
    /// [`react`](Self::react) takes), as a lazy pager (see
    /// [`ReactionUsers`](rda_http::paginate::ReactionUsers)).
    fn reaction_users(
        &self,
        via: &impl AsHttp,
        emoji: impl Into<ReactionEmoji>,
    ) -> rda_http::paginate::ReactionUsers;

    /// The message this one refers to: the original of a reply, the
    /// source of a crosspost, the forwarded message of a forward, the
    /// first message of a thread's starter notice. `None` when it refers
    /// to no message, or the referenced message was deleted.
    ///
    /// Discord sends a reply's original along when it can load it; that
    /// copy is used, with no request. Otherwise the referenced message is
    /// fetched. A message type that does not carry its reference (a
    /// [`MessageRef`]) is fetched first to learn it.
    ///
    /// Lower-level equivalent: [`Api::get_message`](rda_http::client::Api::get_message)
    /// with the IDs of the message's `message_reference`.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, message: rda::model::message::Message) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// if let Some(original) = message.fetch_reference(&ctx).await? {
    ///     ctx.reply(format!("That replies to: {}", original.content)).await?;
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// When a request fails; for a message in a channel the bot cannot
    /// read (a crosspost's source in another guild, for example), Discord
    /// answers `403`.
    // discord: developers/resources/message.mdx, "Message Object", note
    // [4] on `referenced_message` (sent for types 19, 21 and 23; null when
    // the message was deleted, absent when not loaded).
    fn fetch_reference(&self, via: &impl AsHttp) -> BoxFuture<'static, Result<Option<Message>>>;
}

// discord: developers/resources/message.mdx, "Pin Message", "Unpin
// Message".
const PIN: ChannelAction = ChannelAction::Require(Permissions::PIN_MESSAGES);

// discord: developers/resources/message.mdx, "Delete All Reactions",
// "Delete All Reactions for Emoji".
const CLEAR_REACTIONS: ChannelAction = ChannelAction::Require(Permissions::MANAGE_MESSAGES);

// discord: developers/resources/message.mdx, "Edit Message": only these
// flags can be set on an edit.
const EDITABLE_FLAGS: MessageFlags = MessageFlags::SUPPRESS_EMBEDS
    .union(MessageFlags::SUPPRESS_NOTIFICATIONS)
    .union(MessageFlags::IS_VOICE_MESSAGE)
    .union(MessageFlags::IS_COMPONENTS_V2);

impl<T: AsMessage + ?Sized> MessageExt for T {
    fn edit(
        &self,
        via: &impl AsHttp,
        reply: impl Into<Reply>,
    ) -> BoxFuture<'static, Result<Message>> {
        let message = self.message_ref();
        edit_message(
            via.as_http().clone(),
            outgoing_of(via),
            message.channel_id,
            message.id,
            reply.into(),
        )
    }

    fn delete(&self, via: &impl AsHttp) -> DeleteMessage {
        DeleteMessage::new(via.as_http().clone(), Gate::of(via), self.message_ref())
    }

    fn react(
        &self,
        via: &impl AsHttp,
        emoji: impl Into<ReactionEmoji>,
    ) -> BoxFuture<'static, Result> {
        let (gate, message) = (Gate::of(via), self.message_ref());
        let react = react(
            via.as_http().clone(),
            message.channel_id,
            message.id,
            emoji.into().to_string(),
        );
        Box::pin(async move {
            // discord: developers/resources/message.mdx, "Create Reaction"
            // (Add Reactions only matters for a new emoji, which this does
            // not know)
            let required = ChannelAction::Require(Permissions::READ_MESSAGE_HISTORY);
            gate.channel(message.channel_id, required)?;
            react.await
        })
    }

    fn unreact(
        &self,
        via: &impl AsHttp,
        emoji: impl Into<ReactionEmoji>,
    ) -> BoxFuture<'static, Result> {
        let (http, message) = (via.as_http().clone(), self.message_ref());
        let emoji = emoji.into().to_string();
        Box::pin(async move {
            Ok(http
                .api()
                .delete_my_message_reaction(message.channel_id, message.id, &emoji)
                .await?)
        })
    }

    fn clear_reactions(&self, via: &impl AsHttp) -> BoxFuture<'static, Result> {
        let (http, gate, message) = (via.as_http().clone(), Gate::of(via), self.message_ref());
        Box::pin(async move {
            gate.channel(message.channel_id, CLEAR_REACTIONS)?;
            Ok(http
                .api()
                .delete_all_message_reactions(message.channel_id, message.id)
                .await?)
        })
    }

    fn clear_reaction(
        &self,
        via: &impl AsHttp,
        emoji: impl Into<ReactionEmoji>,
    ) -> BoxFuture<'static, Result> {
        let (http, gate, message) = (via.as_http().clone(), Gate::of(via), self.message_ref());
        let emoji = emoji.into().to_string();
        Box::pin(async move {
            gate.channel(message.channel_id, CLEAR_REACTIONS)?;
            Ok(http
                .api()
                .delete_all_message_reactions_by_emoji(message.channel_id, message.id, &emoji)
                .await?)
        })
    }

    fn pin(&self, via: &impl AsHttp) -> PinMessage {
        PinMessage::new(
            via.as_http().clone(),
            Gate::of(via),
            self.message_ref(),
            true,
        )
    }

    fn unpin(&self, via: &impl AsHttp) -> PinMessage {
        PinMessage::new(
            via.as_http().clone(),
            Gate::of(via),
            self.message_ref(),
            false,
        )
    }

    fn crosspost(&self, via: &impl AsHttp) -> BoxFuture<'static, Result<Message>> {
        let (http, message) = (via.as_http().clone(), self.message_ref());
        let gate = Gate::of(via);
        Box::pin(async move {
            let channel = message.channel_id;
            // discord: developers/resources/message.mdx, "Crosspost Message"
            let required = ChannelAction::Require(Permissions::SEND_MESSAGES);
            gate.channel(channel, required)?;
            if let Some(author) = message.author_id {
                gate.others_message(channel, author, Permissions::MANAGE_MESSAGES)?;
            }
            Ok(http.api().crosspost_message(channel, message.id).await?)
        })
    }

    fn forward(
        &self,
        via: &impl AsHttp,
        to: impl Into<ChannelId>,
    ) -> BoxFuture<'static, Result<Message>> {
        let to = to.into();
        let (http, gate, message) = (via.as_http().clone(), Gate::of(via), self.message_ref());
        let body = forward_body(message.channel_id, message.id);
        Box::pin(async move {
            gate.channel(to, ChannelAction::SendMessage)?;
            Ok(http.api().create_message(to, body).await?)
        })
    }

    fn suppress_embeds(
        &self,
        via: &impl AsHttp,
        suppress: bool,
    ) -> BoxFuture<'static, Result<Message>> {
        let (http, message) = (via.as_http().clone(), self.message_ref());
        let kept = message
            .flags
            .unwrap_or_default()
            .intersection(EDITABLE_FLAGS)
            .difference(MessageFlags::SUPPRESS_EMBEDS);
        let flags = if suppress {
            kept | MessageFlags::SUPPRESS_EMBEDS
        } else {
            kept
        };
        let body = UpdateMessageRequest::new().flags(flags);
        let gate = Gate::of(via);
        Box::pin(async move {
            let channel = message.channel_id;
            if let Some(author) = message.author_id {
                gate.others_message(channel, author, Permissions::MANAGE_MESSAGES)?;
            }
            Ok(http
                .api()
                .update_message(channel, message.id, body)
                .idempotent()
                .await?)
        })
    }

    fn end_poll(&self, via: &impl AsHttp) -> BoxFuture<'static, Result<Message>> {
        let (http, message) = (via.as_http().clone(), self.message_ref());
        // discord: developers/resources/poll.mdx, "End Poll": only polls the
        // current user created can be ended, and only before they end.
        let check = match message.poll {
            PollState::None => Err(Error::user("This message has no poll to end.")),
            PollState::Ended => Err(Error::user("This poll has already ended.")),
            _ => match message.author_id {
                Some(author) => Gate::of(via).own_message(author),
                None => Ok(()),
            },
        };
        Box::pin(async move {
            check?;
            Ok(http.api().end_poll(message.channel_id, message.id).await?)
        })
    }

    fn poll_voters(&self, via: &impl AsHttp, answer: u32) -> AnswerVoters {
        let message = self.message_ref();
        via.as_http()
            .answer_voters(message.channel_id, message.id, answer)
    }

    fn reaction_users(
        &self,
        via: &impl AsHttp,
        emoji: impl Into<ReactionEmoji>,
    ) -> rda_http::paginate::ReactionUsers {
        let message = self.message_ref();
        via.as_http()
            .reaction_users(message.channel_id, message.id, emoji)
    }

    fn fetch_reference(&self, via: &impl AsHttp) -> BoxFuture<'static, Result<Option<Message>>> {
        let (http, message, reference) =
            (via.as_http().clone(), self.message_ref(), self.reference());
        Box::pin(async move {
            let reference = match reference {
                Reference::Unknown => http
                    .api()
                    .get_message(message.channel_id, message.id)
                    .await?
                    .reference(),
                known => known,
            };
            let Reference::Message {
                channel_id,
                message_id,
                included,
            } = reference
            else {
                return Ok(None);
            };
            if let Some(included) = included {
                return Ok(Some(*included));
            }
            message_if_there(&http, channel_id, message_id).await
        })
    }
}

/// Fetches a message; `None` when it was deleted or never there.
async fn message_if_there(
    http: &Http,
    channel: ChannelId,
    message: MessageId,
) -> Result<Option<Message>> {
    match http.api().get_message(channel, message).await {
        Ok(found) => Ok(Some(found)),
        // discord: developers/topics/opcodes-and-status-codes.mdx, 10008
        // "Unknown message".
        Err(error) if error.code() == Some(rda_http::error::codes::UNKNOWN_MESSAGE) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

// discord: developers/resources/message.mdx, "Forwards": a forward is a new
// message whose reference has type FORWARD and names the original's
// message and channel; it carries no content of its own.
/// The body of a message that forwards `message` from `channel`.
fn forward_body(channel: ChannelId, message: MessageId) -> CreateMessageRequest {
    let reference = MessageReferenceRequest::new(message)
        .channel_id(channel)
        .kind(MessageReferenceType::Forward);
    CreateMessageRequest::new().message_reference(reference)
}

pub(crate) fn edit_message(
    http: Http,
    outgoing: Option<Chain<point::Outgoing>>,
    channel: ChannelId,
    message: MessageId,
    reply: Reply,
) -> BoxFuture<'static, Result<Message>> {
    Box::pin(async move {
        let mut reply = run_outgoing(outgoing.as_ref(), OutgoingKind::MessageEdit, reply).await?;
        reply.validate_edit_for(&http)?;
        let files = reply.take_files();
        Ok(http
            .api()
            .update_message(channel, message, reply.into())
            .idempotent()
            .files(&files)
            .await?)
    })
}

pub(crate) fn react(
    http: Http,
    channel: ChannelId,
    message: MessageId,
    emoji: String,
) -> BoxFuture<'static, Result> {
    Box::pin(async move {
        Ok(http
            .api()
            .add_my_message_reaction(channel, message, &emoji)
            .await?)
    })
}

/// Methods on [`GuildId`].
///
/// Only RDA implements this trait.
pub trait GuildIdExt: crate::sealed::Sealed {
    /// Bans `users` from the guild with Discord's bulk endpoint, 200 at a
    /// time. Repeated IDs are dropped. Needs the Ban Members and Manage
    /// Guild permissions. Set how much of their recent messages to delete
    /// and an audit log reason on the returned [`BulkBan`], then await it.
    ///
    /// Users Discord could not ban, including those already banned, are
    /// listed in [`BulkOutcome::failed`] rather than failing the call.
    ///
    /// With the client's permission preflight on, a bot known to lack
    /// either permission gets a `MissingPermissions` user error and
    /// nothing is sent. The role hierarchy is not checked per user:
    /// Discord lists users above the bot in `failed`.
    ///
    /// Banning more than 3 users and more than 20% of the guild's members
    /// needs [`BulkBan::confirm`].
    fn bulk_ban(self, via: &impl AsHttp, users: impl IntoIterator<Item = UserId>) -> BulkBan;

    /// Bans `user` from the guild, member or not. Needs the Ban Members
    /// permission and, for a member, a highest role above theirs. Set how
    /// much of their recent messages to delete and an audit log reason on
    /// the returned [`Ban`], then await it.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, user: rda::model::id::UserId) -> rda::Result {
    /// use std::time::Duration;
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .ban(&ctx, user)
    ///     .delete_messages(Duration::from_secs(24 * 60 * 60))
    ///     .reason("Spam")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    fn ban(self, via: &impl AsHttp, user: impl Into<UserId>) -> Ban;

    /// Lifts `user`'s ban, so they can join again with an invite. Needs
    /// the Ban Members permission. Set an audit log reason on the returned
    /// [`Moderation`], then await it.
    fn unban(self, via: &impl AsHttp, user: impl Into<UserId>) -> Moderation;

    /// Kicks member `user` from the guild; they can join again with an
    /// invite. Needs the Kick Members permission and a highest role above
    /// theirs. Set an audit log reason on the returned [`Moderation`],
    /// then await it.
    fn kick(self, via: &impl AsHttp, user: impl Into<UserId>) -> Moderation;

    /// Times member `user` out for `duration` (more than zero, at most 28
    /// days): they cannot send messages, react or speak until it ends.
    /// Needs the Timeout Members permission (shown as Timeout Members);
    /// the owner and administrators cannot be timed out. A new timeout
    /// replaces a running one.
    fn timeout(self, via: &impl AsHttp, user: impl Into<UserId>, duration: Duration) -> Moderation;

    /// Ends member `user`'s timeout now. Needs the Timeout Members
    /// permission.
    fn remove_timeout(self, via: &impl AsHttp, user: impl Into<UserId>) -> Moderation;

    /// Gives member `user` the role `role`. Needs the Manage Roles
    /// permission, and the role must be below the bot's highest role.
    /// Roles managed by an integration (a bot's own role, the booster
    /// role) and `@everyone` cannot be given. Giving a role the member
    /// already has changes nothing. Set an audit log reason on the
    /// returned [`Moderation`], then await it.
    ///
    /// With the client's permission preflight on, a bot known to lack the
    /// permission or to rank too low gets a `MissingPermissions` user
    /// error and nothing is sent.
    ///
    /// Low-level equivalent: [`Api::add_guild_member_role`](rda_http::client::Api::add_guild_member_role).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, verified: rda::model::id::RoleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .add_role(&ctx, ctx.user_id(), verified)
    ///     .reason("Passed verification")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Add Guild Member Role"
    // (MANAGE_ROLES, X-Audit-Log-Reason); developers/topics/permissions.mdx,
    // "Permission Hierarchy".
    fn add_role(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        role: impl Into<RoleId>,
    ) -> Moderation;

    /// Takes the role `role` from member `user`. Needs the Manage Roles
    /// permission, and the role must be below the bot's highest role.
    /// Removing a role the member does not have changes nothing. Set an
    /// audit log reason on the returned [`Moderation`], then await it.
    ///
    /// With the client's permission preflight on, a bot known to lack the
    /// permission or to rank too low gets a `MissingPermissions` user
    /// error and nothing is sent.
    ///
    /// Low-level equivalent: [`Api::delete_guild_member_role`](rda_http::client::Api::delete_guild_member_role).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, muted: rda::model::id::RoleId, user: rda::model::id::UserId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?.remove_role(&ctx, user, muted).reason("Unmuted").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Remove Guild Member Role"
    // (MANAGE_ROLES, X-Audit-Log-Reason).
    fn remove_role(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        role: impl Into<RoleId>,
    ) -> Moderation;

    /// Sets member `user`'s server nickname to `nick` (1 to 32
    /// characters), or removes it with `None` (an empty `nick` also
    /// removes it), so the member shows under their display name again.
    /// Needs the Manage Nicknames permission and a highest role above
    /// theirs; nobody can rename the server owner. Set an audit log reason
    /// on the returned [`Moderation`], then await it.
    ///
    /// For the bot's own nickname, use
    /// [`set_my_nickname`](Self::set_my_nickname), which needs only the
    /// Change Nickname permission. When the client's permission preflight
    /// knows the bot's user ID, `set_nickname` with the bot as `user`
    /// does the same.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, user: rda::model::id::UserId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let guild = ctx.guild_id()?;
    /// guild.set_nickname(&ctx, user, Some("Moderated name")).reason("Offensive name").await?;
    /// guild.set_nickname(&ctx, user, None).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Modify Guild Member" (nick:
    // MANAGE_NICKNAMES); developers/resources/user.mdx, "Usernames and
    // Nicknames" (1 to 32 characters).
    fn set_nickname(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        nick: Option<&str>,
    ) -> Moderation;

    /// Sets the bot's own nickname in the guild to `nick` (1 to 32
    /// characters), or removes it with `None` (or an empty `nick`). Needs
    /// the Change Nickname permission. Set an audit log reason on the
    /// returned [`Moderation`], then await it.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?.set_my_nickname(&ctx, Some("Helper")).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Modify Current Member"
    // (nick: CHANGE_NICKNAME, X-Audit-Log-Reason).
    fn set_my_nickname(self, via: &impl AsHttp, nick: Option<&str>) -> Moderation;

    /// Changes member `user` in one request: chain the nickname, roles,
    /// voice mute, deafen and channel, and timeout to change on the
    /// returned [`EditMember`], add an audit log reason, then await it
    /// for the updated member. Its docs list the permission each change
    /// needs; with the client's permission preflight on, a change the bot
    /// is known to be unable to make fails with a `MissingPermissions`
    /// user error and nothing is sent.
    ///
    /// For a single change, the shortcuts read better:
    /// [`set_nickname`](Self::set_nickname), [`timeout`](Self::timeout),
    /// [`add_role`](Self::add_role).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, user: rda::model::id::UserId, member: rda::model::id::RoleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let updated = ctx
    ///     .guild_id()?
    ///     .edit_member(&ctx, user)
    ///     .roles([member])
    ///     .clear_nickname()
    ///     .clear_timeout()
    ///     .reason("Appeal accepted")
    ///     .await?;
    /// ctx.reply(format!("They have {} roles now.", updated.roles.len())).await?;
    /// # Ok(()) }
    /// ```
    fn edit_member(self, via: &impl AsHttp, user: impl Into<UserId>) -> EditMember;

    /// Lists the guild's active threads, public and private, newest
    /// first, with the bot's thread membership for each thread it has
    /// joined ([`Threads::members`]). One request; archived threads are
    /// listed per channel with
    /// [`Http::public_archived_threads`](rda_http::client::Http::public_archived_threads).
    ///
    /// Lower-level equivalent: [`Api::list_guild_active_threads`](rda_http::client::Api::list_guild_active_threads).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let active = ctx.guild_id()?.fetch_active_threads(&ctx).await?;
    /// ctx.reply(format!("{} threads are active.", active.threads.len())).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example when the bot is not
    /// in the guild.
    // discord: developers/resources/guild.mdx, "List Active Guild Threads".
    fn fetch_active_threads(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Threads>>;

    /// Moves member `user` to voice or stage channel `channel`; they must
    /// be in a voice channel already. Needs the Move Members permission
    /// and Connect in `channel` (with preflight, checked in both the
    /// member's cached voice channel and `channel`). A shortcut for
    /// [`edit_member`](Self::edit_member)`(..).move_to(channel)`; chain an
    /// audit log reason, then await it for the updated member.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, user: rda::model::id::UserId, stage: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?.move_member(&ctx, user, stage).reason("Event starts").await?;
    /// # Ok(()) }
    /// ```
    fn move_member(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        channel: impl Into<ChannelId>,
    ) -> EditMember;

    /// Disconnects member `user` from voice. Needs the Move Members
    /// permission. A shortcut for
    /// [`edit_member`](Self::edit_member)`(..).disconnect()`.
    fn disconnect_member(self, via: &impl AsHttp, user: impl Into<UserId>) -> EditMember;

    /// Server-mutes member `user` in voice (`true`) or lifts it
    /// (`false`); they must be in a voice channel. Needs the Mute Members
    /// permission. A shortcut for
    /// [`edit_member`](Self::edit_member)`(..).mute(mute)`.
    fn server_mute(self, via: &impl AsHttp, user: impl Into<UserId>, mute: bool) -> EditMember;

    /// Server-deafens member `user` in voice (`true`) or lifts it
    /// (`false`); they must be in a voice channel. Needs the Deafen
    /// Members permission. A shortcut for
    /// [`edit_member`](Self::edit_member)`(..).deafen(deafen)`.
    fn server_deafen(self, via: &impl AsHttp, user: impl Into<UserId>, deafen: bool) -> EditMember;

    /// Replaces all of member `user`'s roles with `roles`, in one
    /// request. Needs the Manage Roles permission, and every role added
    /// or removed must be below the bot's highest role. A shortcut for
    /// [`edit_member`](Self::edit_member)`(..).roles(roles)`; to add
    /// roles instead, use [`add_roles`](Self::add_roles).
    fn set_roles(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        roles: impl IntoIterator<Item = RoleId>,
    ) -> EditMember;

    /// Gives member `user` the roles `roles`, keeping the ones they have.
    /// Needs the Manage Roles permission, and every role must be below
    /// the bot's highest role. This is one request when the cache has the
    /// member and the bot has the `GUILD_MEMBERS` intent; otherwise one per
    /// role (see [`AddRoles`]). Chain an audit log reason, then await it.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, verified: rda::model::id::RoleId, member: rda::model::id::RoleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .add_roles(&ctx, ctx.user_id(), [verified, member])
    ///     .reason("Passed verification")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Add Guild Member Role" and
    // "Modify Guild Member" (roles: MANAGE_ROLES).
    fn add_roles(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        roles: impl IntoIterator<Item = RoleId>,
    ) -> AddRoles;

    /// Adds `user` to the guild with the access token of their login, for a
    /// website with "log in and join our server". Set roles or a nickname on
    /// the returned [`AddMember`], then await it for the new member, or
    /// `None` when the user is in the guild already.
    ///
    /// The user must have granted the `guilds.join` scope to the bot's own
    /// application, and the bot must be in the guild with the Create Invite
    /// permission.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(http: rda::http::client::Http, grant: rda::http::oauth::TokenGrant, guild: rda::model::id::GuildId, user: rda::model::id::UserId, verified: rda::model::id::RoleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let joined = guild
    ///     .add_member(&http, user, grant.access_token())
    ///     .roles([verified])
    ///     .await?;
    /// if joined.is_none() {
    ///     // They were here before the login.
    ///     guild.add_roles(&http, user, [verified]).await?;
    /// }
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Add Guild Member".
    fn add_member(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        token: &rda_http::oauth::AccessToken,
    ) -> AddMember
    where
        Self: Sized + Into<GuildId>,
    {
        let user = user.into();
        let http = via.as_http().clone();
        AddMember::new(http, Gate::of(via), self.into(), user, token.clone())
    }

    /// Takes the roles `roles` from member `user`, keeping the others.
    /// Works like [`add_roles`](Self::add_roles), in one request or one per
    /// role; the same permissions are needed. Chain an audit log reason, then
    /// await it.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, muted: rda::model::id::RoleId, new: rda::model::id::RoleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?.remove_roles(&ctx, ctx.user_id(), [muted, new]).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Remove Guild Member Role"
    // and "Modify Guild Member" (roles: MANAGE_ROLES).
    fn remove_roles(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        roles: impl IntoIterator<Item = RoleId>,
    ) -> RemoveRoles
    where
        Self: Sized + Into<GuildId>,
    {
        let user = user.into();
        RemoveRoles::new(
            via.as_http().clone(),
            Gate::of(via),
            self.into(),
            user,
            roles,
        )
    }

    /// Makes the bot leave the guild. It needs a new invite to come back,
    /// and its guild commands there stay registered until removed.
    ///
    /// # Errors
    ///
    /// When Discord rejects the request; a bot cannot leave a guild it
    /// owns.
    fn leave(self, via: &impl AsHttp) -> BoxFuture<'static, Result>;

    /// Changes member `user`'s roles in one step: gives them `add` and takes
    /// `remove`, keeping the others. They never have both or neither, as they
    /// would between [`add_roles`](Self::add_roles) and
    /// [`remove_roles`](Self::remove_roles). A role in both lists is given.
    ///
    /// Reads the member's roles from Discord first, not from the cache, then
    /// sends the change in one request (none when nothing changes). Needs
    /// the Manage Roles permission, and every role that changes must be below
    /// the bot's highest role. Chain an audit log reason, then await it for
    /// the member.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, red: rda::model::id::RoleId, blue: rda::model::id::RoleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .change_roles(&ctx, ctx.user_id(), [blue], [red])
    ///     .reason("Picked another color")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    fn change_roles(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        add: impl IntoIterator<Item = RoleId>,
        remove: impl IntoIterator<Item = RoleId>,
    ) -> ChangeRoles
    where
        Self: Sized + Into<GuildId>,
    {
        let user = user.into();
        let http = via.as_http().clone();
        ChangeRoles::new(http, Gate::of(via), self.into(), user, add, remove)
    }

    /// Moves `users` to voice or stage channel `channel`, one after the
    /// other: everybody back from the breakout rooms, or a whole team at
    /// once. Returns those who were moved; who left voice meanwhile is
    /// passed over. Needs the Move Members permission and Connect in
    /// `channel`.
    ///
    /// Who is in a channel is in the cache: `GuildCache::voice_channel_states`.
    ///
    /// # Errors
    ///
    /// The first other failure, such as a missing permission; who was moved
    /// before stays moved. [`MoveMembers::outcome`] tells who that is.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, team: Vec<rda::model::id::UserId>, stage: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let moved = ctx.guild_id()?.move_members(&ctx, team, stage).await?;
    /// ctx.reply(format!("Moved {} people.", moved.len())).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Modify Guild Member"
    // (`channel_id`: MOVE_MEMBERS).
    fn move_members(
        self,
        via: &impl AsHttp,
        users: impl IntoIterator<Item = UserId>,
        channel: impl Into<ChannelId>,
    ) -> MoveMembers
    where
        Self: Sized + Into<GuildId>,
    {
        let users = users.into_iter().collect();
        MoveMembers::new(
            via.as_http().clone(),
            Gate::of(via),
            self.into(),
            users,
            channel.into(),
        )
    }

    /// Fetches the guild from Discord, past the cache: for a value that must
    /// be current, or what the cache does not keep, such as the approximate
    /// number of members who are online.
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example when the bot is not in
    /// the guild.
    // discord: developers/resources/guild.mdx, "Get Guild".
    fn fetch(self, via: &impl AsHttp) -> BoxFuture<'static, Result<GuildWithCounts>>
    where
        Self: Sized + Into<GuildId>,
    {
        let http = via.as_http().clone();
        let guild = self.into();
        Box::pin(async move { Ok(http.api().get_guild(guild).with_counts(true).await?) })
    }

    /// Fetches the guild's channels from Discord, past the cache, in no
    /// particular order. Threads are not among them; see
    /// [`fetch_active_threads`](Self::fetch_active_threads).
    ///
    /// With the feature `cache`, the guild's cached structure has the
    /// channels without a request, also sorted as the client shows them.
    ///
    /// Low-level equivalent: [`Api::list_guild_channels`](rda_http::client::Api::list_guild_channels).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example when the bot is not in
    /// the guild.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let channels = ctx.guild_id()?.fetch_channels(&ctx).await?;
    /// let voice = channels.iter().filter(|channel| channel.kind.is_voice_based());
    /// ctx.reply(format!("{} voice channels", voice.count())).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Get Guild Channels" ("Does
    // not include threads").
    fn fetch_channels(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<GuildChannel>>>
    where
        Self: Sized + Into<GuildId>,
    {
        let (http, guild) = (via.as_http().clone(), self.into());
        Box::pin(async move {
            let found = http.api().list_guild_channels(guild).await?;
            let channels = found.into_iter().filter_map(|channel| match channel {
                Channel::Guild(channel) => Some(channel),
                _ => None,
            });
            Ok(channels.collect())
        })
    }

    /// Fetches the guild's roles from Discord, past the cache, `@everyone`
    /// among them. Their order is not the one the client shows; that is by
    /// `position`.
    ///
    /// Low-level equivalent: [`Api::list_guild_roles`](rda_http::client::Api::list_guild_roles).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example when the bot is not in
    /// the guild.
    // discord: developers/resources/guild.mdx, "Get Guild Roles".
    fn fetch_roles(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<GuildRole>>>
    where
        Self: Sized + Into<GuildId>,
    {
        let (http, guild) = (via.as_http().clone(), self.into());
        Box::pin(async move { Ok(http.api().list_guild_roles(guild).await?) })
    }

    /// Fetches one role from Discord, past the cache.
    ///
    /// Low-level equivalent: [`Api::get_guild_role`](rda_http::client::Api::get_guild_role).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request: `404` (error code 10011) for a role
    /// the guild does not have.
    // discord: developers/resources/guild.mdx, "Get Guild Role".
    fn fetch_role(
        self,
        via: &impl AsHttp,
        role: impl Into<RoleId>,
    ) -> BoxFuture<'static, Result<GuildRole>>
    where
        Self: Sized + Into<GuildId>,
    {
        let (http, guild, role) = (via.as_http().clone(), self.into(), role.into());
        Box::pin(async move { Ok(http.api().get_guild_role(guild, role).await?) })
    }

    /// Fetches member `user` from Discord, past the cache: whether they are
    /// (still) in the guild, and their roles as they are now. `None` when
    /// they are not a member.
    ///
    /// `Resolver::member` (feature `cache`) asks the cache
    /// first, which is faster where a slightly old answer will do.
    ///
    /// # Errors
    ///
    /// When Discord rejects the request for another reason, for example when
    /// the bot is not in the guild.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, winner: rda::model::id::UserId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// if ctx.guild_id()?.fetch_member(&ctx, winner).await?.is_none() {
    ///     ctx.reply("The winner left, drawing again.").await?;
    /// }
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Get Guild Member".
    fn fetch_member(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
    ) -> BoxFuture<'static, Result<Option<GuildMember>>>
    where
        Self: Sized + Into<GuildId>,
    {
        let user = user.into();
        let http = via.as_http().clone();
        let guild = self.into();
        Box::pin(async move {
            match http.api().get_guild_member(guild, user).await {
                Ok(member) => Ok(Some(member)),
                // discord: developers/topics/opcodes-and-status-codes.mdx,
                // 10007 "Unknown member" and 10013 "Unknown user".
                Err(error)
                    if matches!(
                        error.code(),
                        Some(codes::UNKNOWN_MEMBER | codes::UNKNOWN_USER)
                    ) =>
                {
                    Ok(None)
                }
                Err(error) => Err(error.into()),
            }
        })
    }

    /// Turns the guild's invites off, so that nobody can join with one, until
    /// [`enable_invites`](Self::enable_invites). Needs the Manage Guild
    /// permission. [`EditIncidentActions::pause_invites`] does so for a while
    /// only.
    ///
    /// Await it; it returns whether anything changed. Reads the guild first, as
    /// Discord takes its features only as a whole list.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?.disable_invites(&ctx).reason("Raid").await?;
    /// # Ok(()) }
    /// ```
    fn disable_invites(self, via: &impl AsHttp) -> SwitchInvites
    where
        Self: Sized + Into<GuildId>,
    {
        SwitchInvites::new(via.as_http().clone(), self.into(), false)
    }

    /// Turns the guild's invites on again after
    /// [`disable_invites`](Self::disable_invites). Needs the Manage Guild
    /// permission. Await it; it returns whether anything changed.
    fn enable_invites(self, via: &impl AsHttp) -> SwitchInvites
    where
        Self: Sized + Into<GuildId>,
    {
        SwitchInvites::new(via.as_http().clone(), self.into(), true)
    }

    /// Fetches the guild's owner as a member, with two requests: the guild
    /// (for its owner's ID), then the member.
    ///
    /// # Errors
    ///
    /// When either request fails, for example when the bot is not in the
    /// guild.
    fn fetch_owner(self, via: &impl AsHttp) -> BoxFuture<'static, Result<GuildMember>>;

    /// Fetches the bot's own member in the guild: its roles, nickname and
    /// timeout. Asks Discord for the bot's user ID first.
    ///
    /// # Errors
    ///
    /// When either request fails, for example when the bot is not in the
    /// guild.
    fn fetch_me(self, via: &impl AsHttp) -> BoxFuture<'static, Result<GuildMember>>;

    /// Prunes the guild: removes the members who have not been seen for a
    /// number of days (7 unless set with [`Prune::days`]) and have no
    /// roles (see [`Prune::include_roles`]). Await the returned [`Prune`]
    /// to prune, or turn it into a [`dry_run`](Prune::dry_run) that only
    /// counts. Needs the Manage Guild and Kick Members permissions, or
    /// Administrator in a guild with the `PRUNE_REQUIRES_ADMIN` feature.
    ///
    /// For large guilds, Discord advises
    /// [`compute_prune_count(false)`](Prune::compute_prune_count).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, member_role: rda::model::id::RoleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let guild = ctx.guild_id()?;
    /// let count = guild.prune(&ctx).days(14).include_roles([member_role]).dry_run().await?;
    /// guild.prune(&ctx).days(14).include_roles([member_role]).reason("Cleanup").await?;
    /// # Ok(()) }
    /// ```
    fn prune(self, via: &impl AsHttp) -> Prune;

    /// Searches the guild's members whose username or nickname starts with
    /// `query` (1 to 100 characters): up to 25 members, or up to a
    /// [`limit`](SearchMembers::limit) of 1 to 1000.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let members = ctx.guild_id()?.search_members(&ctx, "alex").limit(25).await?;
    /// # Ok(()) }
    /// ```
    fn search_members(self, via: &impl AsHttp, query: impl Into<String>) -> SearchMembers;

    /// Searches the guild's messages, newest first: set what to look for on
    /// the returned [`SearchMessages`] (text, authors, channels, "has an
    /// image"), then await it for up to 25 messages and the total count.
    /// Needs the Read Message History permission.
    ///
    /// The first search in a server makes Discord build an index. The
    /// search waits for it, up to 30 seconds
    /// ([`index_wait`](SearchMessages::index_wait)), so
    /// [defer](crate::interaction::ctx::Ctx::defer) a command before
    /// searching.
    ///
    /// Without the Message Content intent enabled for the application,
    /// Discord restricts what a search returns.
    ///
    /// Low-level equivalent: [`Api::search_guild_messages`](rda_http::client::Api::search_guild_messages).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::model::message::SearchHasOption;
    /// use rda::prelude::*;
    ///
    /// ctx.defer().await?;
    /// let found = ctx
    ///     .guild_id()?
    ///     .search_messages(&ctx)
    ///     .content("release")
    ///     .has([SearchHasOption::Link])
    ///     .limit(5)
    ///     .await?;
    /// ctx.reply(format!("{} messages match", found.total)).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/message.mdx, "Search Guild Messages".
    // The default body is there for the reason given at `create_sticker`.
    fn search_messages(self, via: &impl AsHttp) -> SearchMessages
    where
        Self: Sized + Into<GuildId>,
    {
        SearchMessages::new(via.as_http().clone(), self.into())
    }

    /// Changes the guild's settings, such as its name, icon and system
    /// channel: set them on the returned [`EditGuild`], then await it. Needs
    /// the Manage Guild permission.
    ///
    /// Low-level equivalent: [`Api::update_guild`](rda_http::client::Api::update_guild).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, welcome: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .edit(&ctx)
    ///     .name("Crab Club")
    ///     .icon(std::fs::read("icon.png")?)
    ///     .system_channel(welcome)
    ///     .reason("New season")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Modify Guild".
    fn edit(self, via: &impl AsHttp) -> EditGuild
    where
        Self: Sized + Into<GuildId>,
    {
        EditGuild::new(via.as_http().clone(), Gate::of(via), self.into())
    }

    /// Changes how the bot itself looks in the guild: its nickname, avatar,
    /// banner and "about me" text. Set them on the returned
    /// [`EditGuildProfile`], then await it. For every guild at once, use
    /// [`edit_profile`].
    ///
    /// Low-level equivalent: [`Api::update_my_guild_member`](rda_http::client::Api::update_my_guild_member).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .edit_my_profile(&ctx)
    ///     .nickname("Helper")
    ///     .bio("Use /help to start")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Modify Current Member".
    fn edit_my_profile(self, via: &impl AsHttp) -> EditGuildProfile
    where
        Self: Sized + Into<GuildId>,
    {
        EditGuildProfile::new(via.as_http().clone(), Gate::of(via), self.into())
    }

    /// Looks up the ban of `user`: who is banned and why, or `None` when
    /// they are not banned. Needs the Ban Members or View Audit Log
    /// permission. To read all bans, use [`bans`](Self::bans).
    ///
    /// Low-level equivalent: [`Api::get_guild_ban`](rda_http::client::Api::get_guild_ban).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example for missing
    /// permissions.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, user: rda::model::id::UserId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let text = match ctx.guild_id()?.fetch_ban(&ctx, user).await? {
    ///     Some(ban) => format!("Banned: {}", ban.reason.as_deref().unwrap_or("no reason given")),
    ///     None => "Not banned.".to_owned(),
    /// };
    /// ctx.reply(text).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Get Guild Ban".
    fn fetch_ban(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
    ) -> BoxFuture<'static, Result<Option<GuildBan>>>
    where
        Self: Sized + Into<GuildId>,
    {
        let user = user.into();
        let http = via.as_http().clone();
        let guild = self.into();
        Box::pin(async move {
            match http.api().get_guild_ban(guild, user).await {
                Ok(ban) => Ok(Some(ban)),
                Err(error) if error.code() == Some(codes::UNKNOWN_BAN) => Ok(None),
                Err(error) => Err(error.into()),
            }
        })
    }

    /// Fetches the guild's stickers. Each sticker's
    /// [`user`](GuildSticker::user), who uploaded it, is filled in only when
    /// the bot has the Create Expressions or Manage Expressions permission.
    ///
    /// Low-level equivalent: [`Api::list_guild_stickers`](rda_http::client::Api::list_guild_stickers).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example when the bot is not
    /// in the guild.
    // discord: developers/resources/sticker.mdx, "List Guild Stickers".
    fn fetch_stickers(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<GuildSticker>>>
    where
        Self: Sized + Into<GuildId>,
    {
        let http = via.as_http().clone();
        let guild = self.into();
        Box::pin(async move { Ok(http.api().list_guild_stickers(guild).await?) })
    }

    /// Changes the name, tags or description of the sticker `sticker`: set
    /// them on the returned [`EditSticker`], then await it. Needs Manage
    /// Expressions, or Create Expressions for a sticker the bot uploaded.
    ///
    /// Low-level equivalent: [`Api::update_guild_sticker`](rda_http::client::Api::update_guild_sticker).
    // discord: developers/resources/sticker.mdx, "Modify Guild Sticker".
    fn edit_sticker(self, via: &impl AsHttp, sticker: StickerId) -> EditSticker
    where
        Self: Sized + Into<GuildId>,
    {
        EditSticker::new(via.as_http().clone(), self.into(), sticker)
    }

    /// Deletes the sticker `sticker`. Set an audit log reason on the
    /// returned [`DeleteSticker`], then await it. Needs Manage Expressions,
    /// or Create Expressions for a sticker the bot uploaded.
    ///
    /// Low-level equivalent: [`Api::delete_guild_sticker`](rda_http::client::Api::delete_guild_sticker).
    // discord: developers/resources/sticker.mdx, "Delete Guild Sticker".
    fn delete_sticker(self, via: &impl AsHttp, sticker: StickerId) -> DeleteSticker
    where
        Self: Sized + Into<GuildId>,
    {
        DeleteSticker::new(via.as_http().clone(), self.into(), sticker)
    }

    /// Fetches the guild's templates, with their usage counts. A template
    /// is a copy of the guild's settings, roles and channels that others
    /// create a guild from. Needs the Manage Guild permission.
    ///
    /// Low-level equivalent: [`Api::list_guild_templates`](rda_http::client::Api::list_guild_templates).
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the client's permission
    /// preflight knows the bot lacks Manage Guild; otherwise when Discord
    /// rejects the request.
    // discord: developers/resources/guild-template.mdx, "Get Guild Templates".
    fn fetch_templates(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<GuildTemplate>>>
    where
        Self: Sized + Into<GuildId>,
    {
        templates::list(via.as_http().clone(), Gate::of(via), self.into())
    }

    /// Makes a template called `name` (1 to 100 characters) from the guild
    /// as it is now. Set a description on the returned [`CreateTemplate`],
    /// then await it for the template. Needs the Manage Guild permission.
    ///
    /// Low-level equivalent: [`Api::create_guild_template`](rda_http::client::Api::create_guild_template).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let template = ctx
    ///     .guild_id()?
    ///     .create_template(&ctx, "Study group")
    ///     .description("Channels and roles for a course")
    ///     .await?;
    /// ctx.reply(format!("https://discord.new/{}", template.code)).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild-template.mdx, "Create Guild Template".
    fn create_template(self, via: &impl AsHttp, name: impl Into<String>) -> CreateTemplate
    where
        Self: Sized + Into<GuildId>,
    {
        CreateTemplate::new(
            via.as_http().clone(),
            Gate::of(via),
            self.into(),
            name.into(),
        )
    }

    /// Changes the name or description of the guild's template `template`,
    /// given as its code or link (`https://discord.new/abc`): set them on
    /// the returned [`EditTemplate`], then await it. Needs the Manage Guild
    /// permission.
    ///
    /// Low-level equivalent: [`Api::update_guild_template`](rda_http::client::Api::update_guild_template).
    // discord: developers/resources/guild-template.mdx, "Modify Guild Template".
    fn edit_template(self, via: &impl AsHttp, template: impl Into<String>) -> EditTemplate
    where
        Self: Sized + Into<GuildId>,
    {
        EditTemplate::new(
            via.as_http().clone(),
            Gate::of(via),
            self.into(),
            template.into(),
        )
    }

    /// Updates the guild's template `template`, given as its code or link,
    /// to the guild as it is now. A template does not follow its guild by
    /// itself; [`is_dirty`](GuildTemplate::is_dirty) tells that they
    /// differ. Needs the Manage Guild permission.
    ///
    /// Low-level equivalent: [`Api::sync_guild_template`](rda_http::client::Api::sync_guild_template).
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, when `template` is neither a
    /// code nor a link, and a `MissingPermissions` one when the preflight
    /// knows the bot lacks Manage Guild; otherwise when Discord rejects the
    /// request.
    // discord: developers/resources/guild-template.mdx, "Sync Guild Template".
    fn sync_template(
        self,
        via: &impl AsHttp,
        template: impl Into<String>,
    ) -> BoxFuture<'static, Result<GuildTemplate>>
    where
        Self: Sized + Into<GuildId>,
    {
        templates::sync(
            via.as_http().clone(),
            Gate::of(via),
            self.into(),
            template.into(),
        )
    }

    /// Deletes the guild's template `template`, given as its code or link,
    /// and returns it. Guilds made from it stay as they are. Needs the
    /// Manage Guild permission.
    ///
    /// Low-level equivalent: [`Api::delete_guild_template`](rda_http::client::Api::delete_guild_template).
    ///
    /// # Errors
    ///
    /// The same as [`sync_template`](Self::sync_template).
    // discord: developers/resources/guild-template.mdx, "Delete Guild Template".
    fn delete_template(
        self,
        via: &impl AsHttp,
        template: impl Into<String>,
    ) -> BoxFuture<'static, Result<GuildTemplate>>
    where
        Self: Sized + Into<GuildId>,
    {
        templates::delete(
            via.as_http().clone(),
            Gate::of(via),
            self.into(),
            template.into(),
        )
    }

    /// Reads the guild's audit log, newest entry first, a page at a time
    /// as the returned [`AuditLog`] is read. Narrow it by
    /// [`user`](AuditLog::user), [`target`](AuditLog::target) and
    /// [`action`](AuditLog::action) type and bound it with
    /// [`before`](AuditLog::before), [`after`](AuditLog::after) and
    /// [`limit`](AuditLog::limit). Needs the View Audit Log permission.
    fn audit_log(self, via: &impl AsHttp) -> AuditLog;

    /// Moves `role` above or below another role, to an index or by an
    /// offset, counted top first as the Discord client lists roles (see
    /// [`Placement`](crate::helpers::positions::Placement)). Needs the
    /// Manage Roles permission, and the bot can only sort roles below its
    /// own highest role. Set an audit log reason on the returned
    /// [`SetRolePosition`], then await it.
    ///
    /// The roles, the owner and the bot's roles are fetched over REST
    /// (three requests), or read from the cache with
    /// [`SetRolePosition::cached`]. Only the roles whose position has to
    /// change are sent, in one bulk update; nothing is sent when the role
    /// is already in place. A move that would change a role at or above
    /// the bot's highest role is refused before anything is sent (unless
    /// the bot owns the guild).
    ///
    /// Low-level equivalent: [`Api::bulk_update_guild_roles`](rda_http::client::Api::bulk_update_guild_roles).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, moderator: rda::model::id::RoleId, helper: rda::model::id::RoleId) -> rda::Result {
    /// use rda::helpers::positions::Placement;
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .set_role_position(&ctx, moderator, Placement::Above(helper))
    ///     .reason("Moderators rank above helpers")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    #[cfg_attr(
        not(feature = "cache"),
        doc = "[`SetRolePosition::cached`]: crate#feature-flags"
    )]
    fn set_role_position(
        self,
        via: &impl AsHttp,
        role: impl Into<RoleId>,
        placement: crate::helpers::positions::Placement<rda_model::id::marker::RoleMarker>,
    ) -> SetRolePosition;

    /// Creates a channel named `name` (1 to 100 characters) in the guild:
    /// a text channel unless another kind is set on the returned
    /// [`CreateChannel`] ([`voice`](CreateChannel::voice),
    /// [`category`](CreateChannel::category),
    /// [`forum`](CreateChannel::forum), ...), with its category, topic,
    /// permission overwrites and an audit log reason, then await it for
    /// the channel. Needs the Manage Channels permission.
    ///
    /// Discord lowercases text channel names and replaces spaces with
    /// dashes.
    ///
    /// Low-level equivalent: [`Api::create_guild_channel`](rda_http::client::Api::create_guild_channel).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, staff: rda::model::id::RoleId, support: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let guild = ctx.guild_id()?;
    /// let channel = guild
    ///     .create_channel(&ctx, "staff-room")
    ///     .parent(support)
    ///     .topic("Staff only")
    ///     .overwrite(guild.everyone_role(), |p| p.deny(Permissions::VIEW_CHANNEL))
    ///     .overwrite(staff, |p| p.allow(Permissions::VIEW_CHANNEL))
    ///     .reason("Staff channel")
    ///     .await?;
    /// # let _ = channel;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Create Guild Channel".
    fn create_channel(self, via: &impl AsHttp, name: impl Into<String>) -> CreateChannel;

    /// Creates a role named `name` (1 to 100 characters) in the guild.
    /// Set its permissions, color, whether it is hoisted or mentionable,
    /// its emoji and an audit log reason on the returned [`CreateRole`],
    /// then await it for the role. Needs the Manage Roles permission, and
    /// the bot can only grant permissions it has itself.
    ///
    /// Discord puts the new role at the bottom, just above `@everyone`;
    /// move it with [`set_role_position`](Self::set_role_position).
    ///
    /// With the client's permission preflight on, a bot known to lack
    /// Manage Roles or a permission the role would grant gets a
    /// `MissingPermissions` user error and nothing is sent.
    ///
    /// Low-level equivalent: [`Api::create_guild_role`](rda_http::client::Api::create_guild_role).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let role = ctx
    ///     .guild_id()?
    ///     .create_role(&ctx, "Helper")
    ///     .permissions(Permissions::MANAGE_MESSAGES)
    ///     .color(Color::GREEN)
    ///     .hoist(true)
    ///     .reason("New helper team")
    ///     .await?;
    /// # let _ = role;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Create Guild Role".
    fn create_role(self, via: &impl AsHttp, name: impl Into<String>) -> CreateRole;

    /// Changes the role `role`: set what changes (name, permissions,
    /// color, ...) and an audit log reason on the returned [`EditRole`],
    /// then await it for the role as it is afterwards. Needs the Manage
    /// Roles permission; the bot can only edit roles below its own highest
    /// role and grant permissions it has itself. To move the role, use
    /// [`set_role_position`](Self::set_role_position).
    ///
    /// With the client's permission preflight on, a bot known to lack the
    /// permission or to rank too low gets a `MissingPermissions` user
    /// error and nothing is sent.
    ///
    /// Low-level equivalent: [`Api::update_guild_role`](rda_http::client::Api::update_guild_role).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, helper: rda::model::id::RoleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .edit_role(&ctx, helper)
    ///     .name("Moderator")
    ///     .mentionable(true)
    ///     .reason("Helpers became moderators")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Modify Guild Role".
    fn edit_role(self, via: &impl AsHttp, role: impl Into<RoleId>) -> EditRole;

    /// Deletes the role `role`; its members lose it. Needs the Manage
    /// Roles permission, and the role must be below the bot's highest
    /// role. `@everyone` and roles managed by an integration cannot be
    /// deleted. Set an audit log reason on the returned [`DeleteRole`],
    /// then await it.
    ///
    /// With the client's permission preflight on, a bot known to lack the
    /// permission or to rank too low gets a `MissingPermissions` user
    /// error and nothing is sent.
    ///
    /// Low-level equivalent: [`Api::delete_guild_role`](rda_http::client::Api::delete_guild_role).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, old: rda::model::id::RoleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?.delete_role(&ctx, old).reason("No longer used").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Delete Guild Role".
    fn delete_role(self, via: &impl AsHttp, role: impl Into<RoleId>) -> DeleteRole;

    /// Fetches the guild's custom emojis. Each emoji's
    /// [`user`](Emoji::user), who uploaded it, is filled in only when the
    /// bot has the Create Expressions or Manage Expressions permission.
    ///
    /// Low-level equivalent: [`Api::list_guild_emojis`](rda_http::client::Api::list_guild_emojis).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example when the bot is not
    /// in the guild.
    // discord: developers/resources/emoji.mdx, "List Guild Emojis".
    fn fetch_emojis(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Emoji>>>;

    /// Uploads `image`, the bytes of a PNG, JPEG, GIF, WebP or AVIF file
    /// of at most 256 KiB (128x128 pixels shows best; a GIF makes an
    /// animated emoji), as a custom emoji named `name` (2 to 32
    /// characters, the text between the colons in `:name:`). Limit it to
    /// some roles and set an audit log reason on the returned
    /// [`CreateEmoji`], then await it for the emoji. Needs the Create
    /// Expressions permission.
    ///
    /// The image's type is read from its first bytes, so the file name
    /// does not matter. Emoji routes have a per-guild rate limit of their
    /// own, stricter than the usual one.
    ///
    /// Low-level equivalent: [`Api::create_guild_emoji`](rda_http::client::Api::create_guild_emoji).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let image = std::fs::read("assets/party.png")?;
    /// let emoji = ctx
    ///     .guild_id()?
    ///     .create_emoji(&ctx, "party", image)
    ///     .reason("Event emoji")
    ///     .await?;
    /// ctx.reply(format!("Added <:{}:{}>", emoji.name, emoji.id)).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/emoji.mdx, "Create Guild Emoji"
    // (CREATE_GUILD_EXPRESSIONS, 256 KiB, X-Audit-Log-Reason) and "Emoji
    // Object" (a per-guild rate limit for emoji routes).
    fn create_emoji(
        self,
        via: &impl AsHttp,
        name: impl Into<String>,
        image: impl Into<Vec<u8>>,
    ) -> CreateEmoji;

    /// Uploads `file` as a sticker named `name` (2 to 30 characters). The
    /// file is a PNG, APNG or GIF of at most 512 KiB, 320x320 pixels and 5
    /// seconds; verified and partnered servers can also upload Lottie JSON
    /// files. Add a description and an audit log reason on the returned
    /// [`CreateSticker`], then await it for the sticker. Needs the Create
    /// Expressions permission.
    ///
    /// `tags` is what Discord suggests the sticker for while someone
    /// types: the name of a Unicode emoji, such as `wave`.
    ///
    /// Low-level equivalent: [`Api::create_guild_sticker`](rda_http::client::Api::create_guild_sticker).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let file = std::fs::read("assets/hello.png")?;
    /// let sticker = ctx
    ///     .guild_id()?
    ///     .create_sticker(&ctx, "hello", "wave", file)
    ///     .description("A waving crab")
    ///     .await?;
    /// ctx.reply(format!("Added the sticker {}", sticker.name)).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/sticker.mdx, "Create Guild Sticker".
    fn create_sticker(
        self,
        via: &impl AsHttp,
        name: impl Into<String>,
        tags: impl Into<String>,
        file: impl Into<Vec<u8>>,
    ) -> CreateSticker
    where
        Self: Sized + Into<GuildId>,
    {
        CreateSticker::new(
            via.as_http().clone(),
            self.into(),
            name.into(),
            tags.into(),
            file.into(),
        )
    }

    /// Changes the custom emoji `emoji`: rename it or change which roles
    /// can use it on the returned [`EditEmoji`], with an audit log reason,
    /// then await it for the emoji as it is afterwards. The image cannot
    /// be changed. Needs the Manage Expressions permission, or Create
    /// Expressions for an emoji the bot uploaded itself.
    ///
    /// Low-level equivalent: [`Api::update_guild_emoji`](rda_http::client::Api::update_guild_emoji).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, emoji: rda::model::id::EmojiId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?.edit_emoji(&ctx, emoji).name("celebrate").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/emoji.mdx, "Modify Guild Emoji".
    fn edit_emoji(self, via: &impl AsHttp, emoji: EmojiId) -> EditEmoji;

    /// Deletes the custom emoji `emoji`. Needs the Manage Expressions
    /// permission, or Create Expressions for an emoji the bot uploaded
    /// itself. Set an audit log reason on the returned [`DeleteEmoji`],
    /// then await it.
    ///
    /// Low-level equivalent: [`Api::delete_guild_emoji`](rda_http::client::Api::delete_guild_emoji).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, emoji: rda::model::id::EmojiId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?.delete_emoji(&ctx, emoji).reason("Event over").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/emoji.mdx, "Delete Guild Emoji".
    fn delete_emoji(self, via: &impl AsHttp, emoji: EmojiId) -> DeleteEmoji;

    /// The guild's bans, in ascending order of the banned user's ID, as a
    /// lazy [`GuildBans`] pager: start it [`after`](GuildBans::after) a
    /// user, bound it with [`limit`](GuildBans::limit), then read it with
    /// `next` or `collect`. Pages hold up to 1000 bans. Needs the Ban
    /// Members permission.
    ///
    /// Low-level equivalent: [`Api::list_guild_bans`](rda_http::client::Api::list_guild_bans).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let mut bans = ctx.guild_id()?.bans(&ctx);
    /// while let Some(ban) = bans.next().await {
    ///     let ban = ban?;
    ///     println!("{}: {:?}", ban.user.username, ban.reason);
    /// }
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Get Guild Bans".
    fn bans(self, via: &impl AsHttp) -> GuildBans;

    /// Fetches the guild's invites, with their uses and creators. Needs
    /// the Manage Guild permission; with only View Audit Log, Discord
    /// leaves out the invites' metadata (uses, limits, creation time).
    ///
    /// Low-level equivalent: [`Api::list_guild_invites`](rda_http::client::Api::list_guild_invites).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example for missing
    /// permissions.
    // discord: developers/resources/guild.mdx, "Get Guild Invites"
    // (MANAGE_GUILD or VIEW_AUDIT_LOG; metadata with MANAGE_GUILD).
    fn fetch_invites(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Invite>>>;

    /// Deletes the invite `invite`, given as its code (`abc`) or link
    /// (`https://discord.gg/abc`), so it no longer works. Set an audit log
    /// reason on the returned [`DeleteInvite`], then await it for the
    /// deleted invite. Needs the Manage Guild permission, or Manage
    /// Channels in the invite's channel.
    ///
    /// The invite is identified by its code alone: Discord does not check
    /// that it belongs to this guild.
    ///
    /// Low-level equivalent: [`Api::delete_invite`](rda_http::client::Api::delete_invite).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .delete_invite(&ctx, "https://discord.gg/abc")
    ///     .reason("Leaked invite")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/invite.mdx, "Delete Invite".
    fn delete_invite(self, via: &impl AsHttp, invite: impl Into<String>) -> DeleteInvite;

    /// Fetches the webhooks of all the guild's channels. Needs the Manage
    /// Webhooks permission.
    ///
    /// Low-level equivalent: [`Api::list_guild_webhooks`](rda_http::client::Api::list_guild_webhooks).
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the client's permission
    /// preflight knows the bot lacks Manage Webhooks; otherwise when
    /// Discord rejects the request.
    // discord: developers/resources/webhook.mdx, "Get Guild Webhooks".
    fn fetch_webhooks(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Webhook>>>;

    /// The guild's scheduled events. Ask for each event's subscriber count
    /// with [`with_user_count`](FetchScheduledEvents::with_user_count) on
    /// the returned [`FetchScheduledEvents`], then await it.
    ///
    /// Low-level equivalent: [`Api::list_guild_scheduled_events`](rda_http::client::Api::list_guild_scheduled_events).
    // discord: developers/resources/guild-scheduled-event.mdx, "List
    // Scheduled Events for Guild".
    fn fetch_scheduled_events(self, via: &impl AsHttp) -> FetchScheduledEvents;

    /// The scheduled event `event`. Ask for its subscriber count with
    /// [`with_user_count`](FetchScheduledEvent::with_user_count) on the
    /// returned [`FetchScheduledEvent`], then await it.
    ///
    /// Low-level equivalent: [`Api::get_guild_scheduled_event`](rda_http::client::Api::get_guild_scheduled_event).
    // discord: developers/resources/guild-scheduled-event.mdx, "Get Guild
    // Scheduled Event".
    fn fetch_scheduled_event(
        self,
        via: &impl AsHttp,
        event: ScheduledEventId,
    ) -> FetchScheduledEvent;

    /// Schedules an event named `name` (1 to 100 characters) starting at
    /// `start`, in a stage or voice channel or at an
    /// [external](EventLocation::External) place. Set an end time,
    /// description, cover image, recurrence and audit log reason on the
    /// returned [`CreateScheduledEvent`], then await it for the event.
    ///
    /// An external event needs an [`end_time`](CreateScheduledEvent::end_time).
    /// Creating the event needs Create Events, plus Manage Channels, Mute
    /// Members and Move Members in a stage channel, or View Channel and
    /// Connect in a voice channel; with the permission preflight on, these
    /// are checked first. A guild can have at most 100 events that are
    /// scheduled or active.
    ///
    /// Low-level equivalent: [`Api::create_guild_scheduled_event`](rda_http::client::Api::create_guild_scheduled_event).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, start: rda::model::timestamp::Timestamp,
    /// # end: rda::model::timestamp::Timestamp) -> rda::Result {
    /// use rda::ext::EventLocation;
    /// use rda::prelude::*;
    ///
    /// let event = ctx
    ///     .guild_id()?
    ///     .create_scheduled_event(&ctx, "Meetup", start, EventLocation::external("Town hall"))
    ///     .end_time(end)
    ///     .description("Snacks provided")
    ///     .await?;
    /// # let _ = event;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild-scheduled-event.mdx, "Create
    // Guild Scheduled Event" (100 SCHEDULED or ACTIVE events,
    // X-Audit-Log-Reason) and "Guild Scheduled Event Permissions
    // Requirements".
    fn create_scheduled_event(
        self,
        via: &impl AsHttp,
        name: impl Into<String>,
        start: Timestamp,
        location: EventLocation,
    ) -> CreateScheduledEvent;

    /// Changes the scheduled event `event`: its name, description, times,
    /// location or cover image, or its status. Set the changes and an
    /// audit log reason on the returned [`EditScheduledEvent`], then await
    /// it for the event as it is afterwards.
    ///
    /// The status moves one way: a scheduled event can be
    /// [started](EditScheduledEvent::start) or
    /// [canceled](EditScheduledEvent::cancel), an active one
    /// [completed](EditScheduledEvent::complete); a completed or canceled
    /// event cannot change status again. Discord also changes it by
    /// itself: an external event starts and ends at its planned times, a
    /// channel event ends some minutes after everyone left the channel,
    /// and an event that never started is canceled some hours after its
    /// start time.
    ///
    /// Needs Manage Events, or Create Events for an event the bot
    /// created, plus the channel permissions of
    /// [`create_scheduled_event`](Self::create_scheduled_event) for an
    /// event in a channel. The preflight checks these for an event the
    /// cache has; it counts Create Events as enough unless the cache knows
    /// that someone else created the event.
    ///
    /// Low-level equivalent: [`Api::update_guild_scheduled_event`](rda_http::client::Api::update_guild_scheduled_event).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, event: rda::model::id::ScheduledEventId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?.edit_scheduled_event(&ctx, event).start().await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild-scheduled-event.mdx, "Modify
    // Guild Scheduled Event", "Valid Guild Scheduled Event Status
    // Transitions" and "Guild Scheduled Event Status Update Automation".
    fn edit_scheduled_event(self, via: &impl AsHttp, event: ScheduledEventId)
    -> EditScheduledEvent;

    /// Deletes the scheduled event `event`. Needs Manage Events, or Create
    /// Events for an event the bot created, plus the channel permissions
    /// of [`create_scheduled_event`](Self::create_scheduled_event) for an
    /// event in a channel, preflighted like
    /// [`edit_scheduled_event`](Self::edit_scheduled_event).
    ///
    /// Low-level equivalent: [`Api::delete_guild_scheduled_event`](rda_http::client::Api::delete_guild_scheduled_event).
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows the bot
    /// lacks these permissions; otherwise when Discord rejects the
    /// request, for example for an unknown event.
    // discord: developers/resources/guild-scheduled-event.mdx, "Delete
    // Guild Scheduled Event".
    fn delete_scheduled_event(
        self,
        via: &impl AsHttp,
        event: ScheduledEventId,
    ) -> BoxFuture<'static, Result>;

    /// The users subscribed to the scheduled event `event`, in ascending
    /// order of user ID, as a lazy [`ScheduledEventUsers`] pager: add
    /// their member objects with
    /// [`with_member`](ScheduledEventUsers::with_member), bound it with
    /// [`limit`](ScheduledEventUsers::limit), then read it with `next` or
    /// `collect`. Pages hold up to 100 users.
    ///
    /// Low-level equivalent: [`Api::list_guild_scheduled_event_users`](rda_http::client::Api::list_guild_scheduled_event_users).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, event: rda::model::id::ScheduledEventId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let users = ctx.guild_id()?.scheduled_event_users(&ctx, event).collect().await?;
    /// ctx.reply(format!("{} people are interested", users.len())).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild-scheduled-event.mdx, "Get Guild
    // Scheduled Event Users".
    fn scheduled_event_users(
        self,
        via: &impl AsHttp,
        event: ScheduledEventId,
    ) -> ScheduledEventUsers;

    /// Fetches the guild's auto moderation rules. Needs the Manage Guild
    /// permission.
    ///
    /// Low-level equivalent: [`Api::list_auto_moderation_rules`](rda_http::client::Api::list_auto_moderation_rules).
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the client's permission
    /// preflight knows the bot lacks Manage Guild; otherwise when Discord
    /// rejects the request.
    // discord: developers/resources/auto-moderation.mdx, "List Auto
    // Moderation Rules for Guild" (MANAGE_GUILD).
    fn fetch_automod_rules(
        self,
        via: &impl AsHttp,
    ) -> BoxFuture<'static, Result<Vec<AutoModerationRule>>>;

    /// Fetches the auto moderation rule `rule`. Needs the Manage Guild
    /// permission.
    ///
    /// Low-level equivalent: [`Api::get_auto_moderation_rule`](rda_http::client::Api::get_auto_moderation_rule).
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the client's permission
    /// preflight knows the bot lacks Manage Guild; otherwise when Discord
    /// rejects the request, for example for an unknown rule.
    // discord: developers/resources/auto-moderation.mdx, "Get Auto
    // Moderation Rule" (MANAGE_GUILD).
    fn fetch_automod_rule(
        self,
        via: &impl AsHttp,
        rule: AutoModerationRuleId,
    ) -> BoxFuture<'static, Result<AutoModerationRule>>;

    /// Creates an auto moderation rule named `name` (1 to 100 characters)
    /// that checks messages for `trigger`: keywords, spam, Discord's
    /// preset word lists or mention spam. Add 1 to 5
    /// [actions](CreateAutoModRule::action), turn it
    /// [on](CreateAutoModRule::enabled) (Discord creates rules disabled),
    /// exempt roles and channels and set an audit log reason on the
    /// returned [`CreateAutoModRule`], then await it for the rule.
    ///
    /// Needs the Manage Guild permission, and Timeout Members for a
    /// [timeout](AutoModAction::Timeout) action; with the permission
    /// preflight on, they are checked first. A guild can have up to 6
    /// keyword rules and one rule of each other kind.
    ///
    /// Low-level equivalent: [`Api::create_auto_moderation_rule`](rda_http::client::Api::create_auto_moderation_rule).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, log: rda::model::id::ChannelId) -> rda::Result {
    /// use std::time::Duration;
    ///
    /// use rda::ext::{AutoModAction, AutoModTrigger};
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .create_automod_rule(&ctx, "No invites", AutoModTrigger::keywords(["discord.gg/*"]))
    ///     .action(AutoModAction::block_with("Invites are not allowed here."))
    ///     .action(AutoModAction::alert(log))
    ///     .action(AutoModAction::timeout(Duration::from_secs(600)))
    ///     .enabled(true)
    ///     .await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/auto-moderation.mdx, "Create Auto
    // Moderation Rule" (MANAGE_GUILD, X-Audit-Log-Reason) and "Trigger
    // Types" (rules per guild).
    fn create_automod_rule(
        self,
        via: &impl AsHttp,
        name: impl Into<String>,
        trigger: AutoModTrigger,
    ) -> CreateAutoModRule;

    /// Changes the auto moderation rule `rule`: its name, trigger
    /// settings, actions, exempt roles and channels, or whether it is on.
    /// Set the changes and an audit log reason on the returned
    /// [`EditAutoModRule`], then await it for the rule as it is
    /// afterwards. The kind of trigger cannot change. Needs the Manage
    /// Guild permission (checked by the preflight).
    ///
    /// Low-level equivalent: [`Api::update_auto_moderation_rule`](rda_http::client::Api::update_auto_moderation_rule).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, rule: rda::model::id::AutoModerationRuleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?.edit_automod_rule(&ctx, rule).enabled(false).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/auto-moderation.mdx, "Modify Auto
    // Moderation Rule".
    fn edit_automod_rule(self, via: &impl AsHttp, rule: AutoModerationRuleId) -> EditAutoModRule;

    /// Deletes the auto moderation rule `rule`. Set an audit log reason on
    /// the returned [`DeleteAutoModRule`], then await it. Needs the Manage
    /// Guild permission (checked by the preflight).
    ///
    /// Low-level equivalent: [`Api::delete_auto_moderation_rule`](rda_http::client::Api::delete_auto_moderation_rule).
    // discord: developers/resources/auto-moderation.mdx, "Delete Auto
    // Moderation Rule".
    fn delete_automod_rule(
        self,
        via: &impl AsHttp,
        rule: AutoModerationRuleId,
    ) -> DeleteAutoModRule;

    /// Fetches the guild's soundboard sounds. Each sound's
    /// [`user`](SoundboardSound::user), who uploaded it, is filled in only
    /// when the bot has the Create Expressions or Manage Expressions
    /// permission.
    ///
    /// Low-level equivalent: [`Api::list_guild_soundboard_sounds`](rda_http::client::Api::list_guild_soundboard_sounds).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example when the bot is not
    /// in the guild.
    // discord: developers/resources/soundboard.mdx, "List Guild Soundboard
    // Sounds".
    fn fetch_soundboard_sounds(
        self,
        via: &impl AsHttp,
    ) -> BoxFuture<'static, Result<Vec<SoundboardSound>>>;

    /// Fetches the guild soundboard sound `sound`.
    ///
    /// Low-level equivalent: [`Api::get_guild_soundboard_sound`](rda_http::client::Api::get_guild_soundboard_sound).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example for an unknown sound.
    // discord: developers/resources/soundboard.mdx, "Get Guild Soundboard
    // Sound".
    fn fetch_soundboard_sound(
        self,
        via: &impl AsHttp,
        sound: SoundboardSoundId,
    ) -> BoxFuture<'static, Result<SoundboardSound>>;

    /// Uploads `sound`, the bytes of an MP3 or Ogg file of at most 512 KiB
    /// and 5.2 seconds, as a soundboard sound named `name` (2 to 32
    /// characters). Set its volume, an emoji and an audit log reason on
    /// the returned [`CreateSoundboardSound`], then await it for the
    /// sound. Needs the Create Expressions permission (checked by the
    /// preflight).
    ///
    /// The file type is read from its first bytes; the length is checked
    /// by Discord.
    ///
    /// Low-level equivalent: [`Api::create_guild_soundboard_sound`](rda_http::client::Api::create_guild_soundboard_sound).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let file = std::fs::read("assets/fanfare.mp3")?;
    /// let sound = ctx
    ///     .guild_id()?
    ///     .create_soundboard_sound(&ctx, "fanfare", file)
    ///     .volume(0.8)
    ///     .emoji("🎺")
    ///     .await?;
    /// # let _ = sound;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/soundboard.mdx, "Create Guild
    // Soundboard Sound" (CREATE_GUILD_EXPRESSIONS, 512kb, 5.2 seconds,
    // X-Audit-Log-Reason).
    fn create_soundboard_sound(
        self,
        via: &impl AsHttp,
        name: impl Into<String>,
        sound: impl Into<Vec<u8>>,
    ) -> CreateSoundboardSound;

    /// Changes the soundboard sound `sound`: its name, volume or emoji.
    /// Set the changes and an audit log reason on the returned
    /// [`EditSoundboardSound`], then await it for the sound as it is
    /// afterwards. Needs the Manage Expressions permission, or Create
    /// Expressions for a sound the bot uploaded itself. The preflight
    /// counts Create Expressions as enough unless the cached sound shows
    /// that someone else uploaded it.
    ///
    /// Low-level equivalent: [`Api::update_guild_soundboard_sound`](rda_http::client::Api::update_guild_soundboard_sound).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, sound: rda::model::id::SoundboardSoundId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?.edit_soundboard_sound(&ctx, sound).volume(0.5).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/soundboard.mdx, "Modify Guild
    // Soundboard Sound".
    fn edit_soundboard_sound(
        self,
        via: &impl AsHttp,
        sound: SoundboardSoundId,
    ) -> EditSoundboardSound;

    /// Deletes the soundboard sound `sound`. Set an audit log reason on
    /// the returned [`DeleteSoundboardSound`], then await it. Needs the
    /// Manage Expressions permission, or Create Expressions for a sound
    /// the bot uploaded itself, preflighted like
    /// [`edit_soundboard_sound`](Self::edit_soundboard_sound).
    ///
    /// Low-level equivalent: [`Api::delete_guild_soundboard_sound`](rda_http::client::Api::delete_guild_soundboard_sound).
    // discord: developers/resources/soundboard.mdx, "Delete Guild
    // Soundboard Sound".
    fn delete_soundboard_sound(
        self,
        via: &impl AsHttp,
        sound: SoundboardSoundId,
    ) -> DeleteSoundboardSound;

    /// Fetches the guild's onboarding: its prompts, default channels,
    /// mode and whether it is on.
    ///
    /// Low-level equivalent: [`Api::get_guild_onboarding`](rda_http::client::Api::get_guild_onboarding).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request.
    // discord: developers/resources/guild.mdx, "Get Guild Onboarding".
    fn fetch_onboarding(
        self,
        via: &impl AsHttp,
    ) -> BoxFuture<'static, Result<rda_model::guild::GuildOnboarding>>;

    /// Changes the guild's onboarding: turn it on or off, set its mode,
    /// default channels and prompts on the returned [`EditOnboarding`],
    /// then await it for the onboarding as it is afterwards. Prompts are
    /// replaced as a whole: fetch them first and pass the ones to keep
    /// through [`PromptDraft::from`]. Needs the Manage Guild and Manage
    /// Roles permissions (checked by the preflight).
    ///
    /// Low-level equivalent: [`Api::update_guild_onboarding`](rda_http::client::Api::update_guild_onboarding).
    ///
    /// # Examples
    ///
    /// Adding a prompt and keeping the existing ones:
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, gaming: rda::model::id::ChannelId,
    /// # gamer: rda::model::id::RoleId) -> rda::Result {
    /// use rda::ext::{PromptDraft, PromptOptionDraft};
    /// use rda::prelude::*;
    ///
    /// let guild = ctx.guild_id()?;
    /// let current = guild.fetch_onboarding(&ctx).await?;
    /// let mut prompts: Vec<PromptDraft> = current.prompts.iter().map(PromptDraft::from).collect();
    /// prompts.push(
    ///     PromptDraft::new("What do you play?").option(
    ///         PromptOptionDraft::new("Games").emoji("🎮").channels([gaming]).roles([gamer]),
    ///     ),
    /// );
    /// guild.edit_onboarding(&ctx).prompts(prompts).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Modify Guild Onboarding".
    fn edit_onboarding(self, via: &impl AsHttp) -> EditOnboarding;

    /// Fetches the guild's welcome screen. When it is off, this needs the
    /// Manage Guild permission.
    ///
    /// Low-level equivalent: [`Api::get_guild_welcome_screen`](rda_http::client::Api::get_guild_welcome_screen).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request.
    // discord: developers/resources/guild.mdx, "Get Guild Welcome Screen".
    fn fetch_welcome_screen(
        self,
        via: &impl AsHttp,
    ) -> BoxFuture<'static, Result<GuildWelcomeScreen>>;

    /// Changes the guild's welcome screen, shown to new members of a
    /// Community guild: turn it on or off, set its description and up to
    /// 5 [channels](WelcomeChannel) on the returned [`EditWelcomeScreen`],
    /// then await it for the welcome screen as it is afterwards. Needs the
    /// Manage Guild permission (checked by the preflight).
    ///
    /// Low-level equivalent: [`Api::update_guild_welcome_screen`](rda_http::client::Api::update_guild_welcome_screen).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, rules: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::ext::WelcomeChannel;
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .edit_welcome_screen(&ctx)
    ///     .enabled(true)
    ///     .description("A place for Rust bots")
    ///     .channels([WelcomeChannel::new(rules, "Read the rules").emoji("📜")])
    ///     .await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Modify Guild Welcome
    // Screen".
    fn edit_welcome_screen(self, via: &impl AsHttp) -> EditWelcomeScreen;

    /// Fetches requests to join the guild, those waiting for a decision
    /// unless you choose another
    /// [`status`](FetchJoinRequests::status). Await the returned
    /// [`FetchJoinRequests`] for a page of them.
    ///
    /// Guilds have such requests when people must apply to join. Discord
    /// does not document which permission the bot needs.
    ///
    /// Low-level equivalent: [`Api::list_guild_join_requests`](rda_http::client::Api::list_guild_join_requests).
    // discord: discord-api-spec openapi.json, `get_guild_join_requests`.
    fn fetch_join_requests(self, via: &impl AsHttp) -> FetchJoinRequests
    where
        Self: Sized + Into<GuildId>,
    {
        FetchJoinRequests::new(via.as_http().clone(), self.into())
    }

    /// Approves the join request `request`, which lets the applicant in.
    ///
    /// Low-level equivalent: [`Api::update_guild_join_request`](rda_http::client::Api::update_guild_join_request).
    ///
    /// # Errors
    ///
    /// When Discord rejects it.
    // discord: discord-api-spec openapi.json, `action_guild_join_request`.
    fn approve_join_request(
        self,
        via: &impl AsHttp,
        request: JoinRequestId,
    ) -> BoxFuture<'static, Result<GuildJoinRequest>>
    where
        Self: Sized + Into<GuildId>,
    {
        join_requests::approve(via.as_http().clone(), self.into(), request)
    }

    /// Rejects the join request `request`. Say why on the returned
    /// [`RejectJoinRequest`], then await it.
    ///
    /// Low-level equivalent: [`Api::update_guild_join_request`](rda_http::client::Api::update_guild_join_request).
    // discord: discord-api-spec openapi.json, `action_guild_join_request`.
    fn reject_join_request(self, via: &impl AsHttp, request: JoinRequestId) -> RejectJoinRequest
    where
        Self: Sized + Into<GuildId>,
    {
        RejectJoinRequest::new(via.as_http().clone(), self.into(), request)
    }

    /// Moves or cancels one occurrence of a recurring event and leaves the
    /// others as they are. Name the occurrence by the time it would start,
    /// or by the exception an earlier change returned; then set what
    /// changes on the returned [`EditOccurrence`] and await it.
    ///
    /// Low-level equivalents: [`Api::create_guild_scheduled_event_exception`](rda_http::client::Api::create_guild_scheduled_event_exception)
    /// and [`Api::update_guild_scheduled_event_exception`](rda_http::client::Api::update_guild_scheduled_event_exception).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, event: rda::model::id::ScheduledEventId, next: rda::model::timestamp::Timestamp) -> rda::Result {
    /// use rda::ext::GuildIdExt as _;
    ///
    /// let guild = ctx.guild_id()?;
    /// let change = guild.edit_event_occurrence(&ctx, event, next).cancel().await?;
    /// // It takes place after all.
    /// guild.edit_event_occurrence(&ctx, event, &change).canceled(false).await?;
    /// # Ok(()) }
    /// ```
    // discord: discord-api-spec openapi.json,
    // `create_guild_scheduled_event_exception`.
    fn edit_event_occurrence(
        self,
        via: &impl AsHttp,
        event: ScheduledEventId,
        occurrence: impl Into<Occurrence>,
    ) -> EditOccurrence
    where
        Self: Sized + Into<GuildId>,
    {
        EditOccurrence::new(via.as_http().clone(), self.into(), event, occurrence.into())
    }

    /// Undoes every change to one occurrence of a recurring event.
    /// `exception` is the ID an earlier change returned as
    /// `event_exception_id`.
    ///
    /// Low-level equivalent: [`Api::delete_guild_scheduled_event_exception`](rda_http::client::Api::delete_guild_scheduled_event_exception).
    ///
    /// # Errors
    ///
    /// When Discord rejects it.
    // discord: discord-api-spec openapi.json,
    // `delete_guild_scheduled_event_exception`.
    fn restore_event_occurrence(
        self,
        via: &impl AsHttp,
        event: ScheduledEventId,
        exception: ScheduledEventExceptionId,
    ) -> BoxFuture<'static, Result>
    where
        Self: Sized + Into<GuildId>,
    {
        occurrences::restore(via.as_http().clone(), self.into(), event, exception)
    }

    /// Counts the members of each role, without `@everyone`. It needs no
    /// permission and no intent.
    ///
    /// Low-level equivalent: [`Api::get_guild_role_member_counts`](rda_http::client::Api::get_guild_role_member_counts).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request.
    // discord: developers/resources/guild.mdx, "Get Guild Role Member Counts".
    fn fetch_role_member_counts(
        self,
        via: &impl AsHttp,
    ) -> BoxFuture<'static, Result<std::collections::HashMap<RoleId, u64>>>
    where
        Self: Sized + Into<GuildId>,
    {
        guild_info::role_member_counts(via.as_http().clone(), self.into())
    }

    /// Fetches the guild's vanity invite (`discord.gg/your-name`) and how
    /// often it was used; its code is `None` when the guild has not set
    /// one. Only for guilds with the feature. Needs the Manage Guild
    /// permission.
    ///
    /// Low-level equivalent: [`Api::get_guild_vanity_url`](rda_http::client::Api::get_guild_vanity_url).
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows the bot
    /// lacks Manage Guild; otherwise when Discord rejects the request.
    // discord: developers/resources/guild.mdx, "Get Guild Vanity URL".
    fn fetch_vanity_url(self, via: &impl AsHttp) -> BoxFuture<'static, Result<VanityUrl>>
    where
        Self: Sized + Into<GuildId>,
    {
        guild_info::vanity_url(via.as_http().clone(), Gate::of(via), self.into())
    }

    /// Fetches whether the guild has a widget for websites and the channel
    /// it invites to. Needs the Manage Guild permission.
    ///
    /// Low-level equivalent: [`Api::get_guild_widget_settings`](rda_http::client::Api::get_guild_widget_settings).
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows the bot
    /// lacks Manage Guild; otherwise when Discord rejects the request.
    // discord: developers/resources/guild.mdx, "Get Guild Widget Settings".
    fn fetch_widget(self, via: &impl AsHttp) -> BoxFuture<'static, Result<WidgetSettings>>
    where
        Self: Sized + Into<GuildId>,
    {
        guild_info::widget(via.as_http().clone(), Gate::of(via), self.into())
    }

    /// Changes the guild's widget. Set what changes on the returned
    /// [`EditWidget`], then await it. Needs the Manage Guild permission.
    ///
    /// Low-level equivalent: [`Api::update_guild_widget_settings`](rda_http::client::Api::update_guild_widget_settings).
    // discord: developers/resources/guild.mdx, "Modify Guild Widget".
    fn edit_widget(self, via: &impl AsHttp) -> EditWidget
    where
        Self: Sized + Into<GuildId>,
    {
        EditWidget::new(via.as_http().clone(), Gate::of(via), self.into())
    }

    /// Fetches the guild's integrations, such as its bots; Discord returns
    /// at most 50. Needs the Manage Guild permission.
    ///
    /// Low-level equivalent: [`Api::list_guild_integrations`](rda_http::client::Api::list_guild_integrations).
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows the bot
    /// lacks Manage Guild; otherwise when Discord rejects the request.
    // discord: developers/resources/guild.mdx, "Get Guild Integrations".
    fn fetch_integrations(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Integration>>>
    where
        Self: Sized + Into<GuildId>,
    {
        guild_info::integrations(via.as_http().clone(), Gate::of(via), self.into())
    }

    /// Removes an integration from the guild. **This also deletes its
    /// webhooks and kicks its bot.** Set an audit log reason on the
    /// returned [`DeleteIntegration`], then await it. Needs the Manage
    /// Guild permission.
    ///
    /// Low-level equivalent: [`Api::delete_guild_integration`](rda_http::client::Api::delete_guild_integration).
    // discord: developers/resources/guild.mdx, "Delete Guild Integration".
    fn delete_integration(self, via: &impl AsHttp, integration: IntegrationId) -> DeleteIntegration
    where
        Self: Sized + Into<GuildId>,
    {
        DeleteIntegration::new(
            via.as_http().clone(),
            Gate::of(via),
            self.into(),
            integration,
        )
    }

    /// Pauses invites, direct messages between members, or both, during a
    /// raid; or ends a pause early. What you do not name stays as it is.
    /// Choose on the returned
    /// [`EditIncidentActions`], then await it. Needs the Manage Guild
    /// permission.
    ///
    /// [`Guild::invites_paused`](rda_model::guild::Guild::invites_paused) and
    /// [`Guild::dms_paused`](rda_model::guild::Guild::dms_paused) tell what is
    /// paused now.
    ///
    /// Low-level equivalent: [`Api::update_guild_incident_actions`](rda_http::client::Api::update_guild_incident_actions).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let guild = ctx.guild_id()?;
    /// guild
    ///     .edit_incident_actions(&ctx)
    ///     .pause_invites(hours(1))
    ///     .pause_dms(hours(1))
    ///     .await?;
    /// // The raid is over:
    /// guild.edit_incident_actions(&ctx).resume_invites().resume_dms().await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Modify Guild Incident
    // Actions" (MANAGE_GUILD).
    fn edit_incident_actions(self, via: &impl AsHttp) -> EditIncidentActions
    where
        Self: Sized + Into<GuildId>,
    {
        EditIncidentActions::new(via.as_http().clone(), Gate::of(via), self.into())
    }

    /// Makes `user` a speaker on the stage they are in (`true`), or moves
    /// them back to the audience (`false`). A person made a speaker is
    /// invited and still has to accept; a bot speaks at once. Needs the Mute
    /// Members permission in the stage channel.
    ///
    /// Low-level equivalent: [`Api::update_voice_state`](rda_http::client::Api::update_voice_state).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example because the user is in
    /// no stage channel or the bot lacks Mute Members there.
    // discord: developers/resources/voice.mdx, "Modify User Voice State".
    fn set_stage_speaker(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        speaker: bool,
    ) -> BoxFuture<'static, Result>
    where
        Self: Sized + Into<GuildId>,
    {
        let user = user.into();
        stage::set_speaker(via.as_http().clone(), self.into(), user, speaker)
    }

    /// Makes the bot a speaker on the stage it is in (`true`), or moves it
    /// back to the audience (`false`). A bot that joins a stage is in the
    /// audience and cannot be heard until then. Becoming a speaker needs the
    /// Mute Members permission in the stage channel; without it, use
    /// [`request_to_speak`](Self::request_to_speak).
    ///
    /// Low-level equivalent: [`Api::update_my_voice_state`](rda_http::client::Api::update_my_voice_state).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example because the bot is in
    /// no stage channel or lacks Mute Members there.
    // discord: developers/resources/voice.mdx, "Modify Current User Voice
    // State".
    fn set_my_stage_speaker(self, via: &impl AsHttp, speaker: bool) -> BoxFuture<'static, Result>
    where
        Self: Sized + Into<GuildId>,
    {
        stage::set_my_speaker(via.as_http().clone(), self.into(), speaker)
    }

    /// Raises the bot's hand on the stage it is in, so that a moderator can
    /// let it speak (`true`), or lowers it again (`false`). Raising it needs
    /// the Request to Speak permission in the stage channel.
    ///
    /// Low-level equivalent: [`Api::update_my_voice_state`](rda_http::client::Api::update_my_voice_state).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example because the bot is in
    /// no stage channel or lacks Request to Speak there.
    // discord: developers/resources/voice.mdx, "Modify Current User Voice
    // State".
    fn request_to_speak(self, via: &impl AsHttp, request: bool) -> BoxFuture<'static, Result>
    where
        Self: Sized + Into<GuildId>,
    {
        stage::request_to_speak(via.as_http().clone(), self.into(), request)
    }

    /// Fetches what everybody can see of the guild: its name, images,
    /// emojis, stickers and approximate member counts. The bot need not be
    /// in the guild if it is listed in Server Discovery.
    ///
    /// Low-level equivalent: [`Api::get_guild_preview`](rda_http::client::Api::get_guild_preview).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example because the guild is
    /// neither one of the bot's nor discoverable.
    // discord: developers/resources/guild.mdx, "Get Guild Preview".
    fn fetch_preview(self, via: &impl AsHttp) -> BoxFuture<'static, Result<GuildPreview>>
    where
        Self: Sized + Into<GuildId>,
    {
        guild_info::preview(via.as_http().clone(), self.into())
    }

    /// Fetches the voice regions the guild can choose for a voice channel
    /// (`rtc_region`), including those only it has.
    ///
    /// Low-level equivalent: [`Api::list_guild_voice_regions`](rda_http::client::Api::list_guild_voice_regions).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request.
    // discord: developers/resources/guild.mdx, "Get Guild Voice Regions".
    fn fetch_voice_regions(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<VoiceRegion>>>
    where
        Self: Sized + Into<GuildId>,
    {
        guild_info::voice_regions(via.as_http().clone(), self.into())
    }
}

impl GuildIdExt for GuildId {
    fn bulk_ban(self, via: &impl AsHttp, users: impl IntoIterator<Item = UserId>) -> BulkBan {
        let mut seen = std::collections::HashSet::new();
        let users = users.into_iter().filter(|id| seen.insert(*id)).collect();
        BulkBan::new(via, self, users)
    }

    fn ban(self, via: &impl AsHttp, user: impl Into<UserId>) -> Ban {
        Ban::new(via, self, user.into())
    }

    fn unban(self, via: &impl AsHttp, user: impl Into<UserId>) -> Moderation {
        let user = user.into();
        Moderation::new(via, self, Act::Unban(user))
    }

    fn kick(self, via: &impl AsHttp, user: impl Into<UserId>) -> Moderation {
        let user = user.into();
        Moderation::new(via, self, Act::Kick(user))
    }

    fn timeout(self, via: &impl AsHttp, user: impl Into<UserId>, duration: Duration) -> Moderation {
        let user = user.into();
        Moderation::new(via, self, Act::Timeout(user, Some(duration)))
    }

    fn remove_timeout(self, via: &impl AsHttp, user: impl Into<UserId>) -> Moderation {
        let user = user.into();
        Moderation::new(via, self, Act::Timeout(user, None))
    }

    fn add_role(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        role: impl Into<RoleId>,
    ) -> Moderation {
        let (user, role) = (user.into(), role.into());
        Moderation::new(via, self, Act::AddRole(user, role))
    }

    fn remove_role(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        role: impl Into<RoleId>,
    ) -> Moderation {
        let (user, role) = (user.into(), role.into());
        Moderation::new(via, self, Act::RemoveRole(user, role))
    }

    fn set_nickname(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        nick: Option<&str>,
    ) -> Moderation {
        let user = user.into();
        let nick = nick.map(str::to_owned);
        let mut moderation = Moderation::new(via, self, Act::Nickname(user, None));
        // The bot's own nickname has its own endpoint and permission.
        moderation.act = if moderation.gate.is_current_user(user) {
            Act::MyNickname(nick)
        } else {
            Act::Nickname(user, nick)
        };
        moderation
    }

    fn set_my_nickname(self, via: &impl AsHttp, nick: Option<&str>) -> Moderation {
        Moderation::new(via, self, Act::MyNickname(nick.map(str::to_owned)))
    }

    fn fetch_active_threads(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Threads>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().list_guild_active_threads(self).await?) })
    }

    fn edit_member(self, via: &impl AsHttp, user: impl Into<UserId>) -> EditMember {
        let user = user.into();
        EditMember::new(via.as_http().clone(), Gate::of(via), self, user)
    }

    fn move_member(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        channel: impl Into<ChannelId>,
    ) -> EditMember {
        let (user, channel) = (user.into(), channel.into());
        self.edit_member(via, user).move_to(channel)
    }

    fn disconnect_member(self, via: &impl AsHttp, user: impl Into<UserId>) -> EditMember {
        let user = user.into();
        self.edit_member(via, user).disconnect()
    }

    fn server_mute(self, via: &impl AsHttp, user: impl Into<UserId>, mute: bool) -> EditMember {
        let user = user.into();
        self.edit_member(via, user).mute(mute)
    }

    fn server_deafen(self, via: &impl AsHttp, user: impl Into<UserId>, deafen: bool) -> EditMember {
        let user = user.into();
        self.edit_member(via, user).deafen(deafen)
    }

    fn set_roles(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        roles: impl IntoIterator<Item = RoleId>,
    ) -> EditMember {
        let user = user.into();
        self.edit_member(via, user).roles(roles)
    }

    fn add_roles(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        roles: impl IntoIterator<Item = RoleId>,
    ) -> AddRoles {
        let user = user.into();
        AddRoles::new(via.as_http().clone(), Gate::of(via), self, user, roles)
    }

    // discord: developers/resources/user.mdx, "Leave Guild"
    fn leave(self, via: &impl AsHttp) -> BoxFuture<'static, Result> {
        let http = via.as_http().clone();
        Box::pin(async move {
            http.api().leave_guild(self).await?;
            Ok(())
        })
    }

    fn fetch_owner(self, via: &impl AsHttp) -> BoxFuture<'static, Result<GuildMember>> {
        let http = via.as_http().clone();
        Box::pin(async move {
            let owner = http.api().get_guild(self).await?.owner_id;
            Ok(http.api().get_guild_member(self, owner).await?)
        })
    }

    fn fetch_me(self, via: &impl AsHttp) -> BoxFuture<'static, Result<GuildMember>> {
        let http = via.as_http().clone();
        Box::pin(async move {
            let bot = http.api().get_my_user().await?.id;
            Ok(http.api().get_guild_member(self, bot).await?)
        })
    }

    fn prune(self, via: &impl AsHttp) -> Prune {
        Prune::new(via.as_http().clone(), Gate::of(via), self)
    }

    fn search_members(self, via: &impl AsHttp, query: impl Into<String>) -> SearchMembers {
        SearchMembers::new(via.as_http().clone(), self, query.into())
    }

    fn audit_log(self, via: &impl AsHttp) -> AuditLog {
        AuditLog::new(via.as_http().clone(), Gate::of(via), self)
    }

    fn set_role_position(
        self,
        via: &impl AsHttp,
        role: impl Into<RoleId>,
        placement: crate::helpers::positions::Placement<rda_model::id::marker::RoleMarker>,
    ) -> SetRolePosition {
        SetRolePosition::new(
            via.as_http().clone(),
            Gate::of(via),
            self,
            role.into(),
            placement,
        )
    }

    fn create_channel(self, via: &impl AsHttp, name: impl Into<String>) -> CreateChannel {
        CreateChannel::new(via.as_http().clone(), Gate::of(via), self, name.into())
    }

    fn create_role(self, via: &impl AsHttp, name: impl Into<String>) -> CreateRole {
        CreateRole::new(via.as_http().clone(), Gate::of(via), self, name.into())
    }

    fn edit_role(self, via: &impl AsHttp, role: impl Into<RoleId>) -> EditRole {
        EditRole::new(via.as_http().clone(), Gate::of(via), self, role.into())
    }

    fn delete_role(self, via: &impl AsHttp, role: impl Into<RoleId>) -> DeleteRole {
        DeleteRole::new(via.as_http().clone(), Gate::of(via), self, role.into())
    }

    fn fetch_emojis(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Emoji>>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().list_guild_emojis(self).await?) })
    }

    fn create_emoji(
        self,
        via: &impl AsHttp,
        name: impl Into<String>,
        image: impl Into<Vec<u8>>,
    ) -> CreateEmoji {
        CreateEmoji::new(via.as_http().clone(), self, name.into(), image.into())
    }

    fn edit_emoji(self, via: &impl AsHttp, emoji: EmojiId) -> EditEmoji {
        EditEmoji::new(via.as_http().clone(), self, emoji)
    }

    fn delete_emoji(self, via: &impl AsHttp, emoji: EmojiId) -> DeleteEmoji {
        DeleteEmoji::new(via.as_http().clone(), self, emoji)
    }

    fn bans(self, via: &impl AsHttp) -> GuildBans {
        via.as_http().guild_bans(self)
    }

    fn fetch_invites(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Invite>>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().list_guild_invites(self).await?) })
    }

    fn delete_invite(self, via: &impl AsHttp, invite: impl Into<String>) -> DeleteInvite {
        DeleteInvite::new(via.as_http().clone(), invite.into())
    }

    fn fetch_webhooks(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Webhook>>> {
        let (http, gate) = (via.as_http().clone(), Gate::of(via));
        Box::pin(async move {
            // discord: developers/resources/webhook.mdx, "Get Guild
            // Webhooks" (MANAGE_WEBHOOKS).
            gate.guild(self, Permissions::MANAGE_WEBHOOKS)?;
            Ok(http.api().list_guild_webhooks(self).await?)
        })
    }

    fn fetch_scheduled_events(self, via: &impl AsHttp) -> FetchScheduledEvents {
        FetchScheduledEvents::new(via.as_http().clone(), self)
    }

    fn fetch_scheduled_event(
        self,
        via: &impl AsHttp,
        event: ScheduledEventId,
    ) -> FetchScheduledEvent {
        FetchScheduledEvent::new(via.as_http().clone(), self, event)
    }

    fn create_scheduled_event(
        self,
        via: &impl AsHttp,
        name: impl Into<String>,
        start: Timestamp,
        location: EventLocation,
    ) -> CreateScheduledEvent {
        CreateScheduledEvent::new(
            via.as_http().clone(),
            Gate::of(via),
            self,
            name.into(),
            start,
            location,
        )
    }

    fn edit_scheduled_event(
        self,
        via: &impl AsHttp,
        event: ScheduledEventId,
    ) -> EditScheduledEvent {
        EditScheduledEvent::new(via.as_http().clone(), Gate::of(via), self, event)
    }

    fn delete_scheduled_event(
        self,
        via: &impl AsHttp,
        event: ScheduledEventId,
    ) -> BoxFuture<'static, Result> {
        let http = via.as_http().clone();
        let gate = Gate::of(via);
        Box::pin(async move {
            gate.edit_event(self, event)?;
            http.api().delete_guild_scheduled_event(self, event).await?;
            Ok(())
        })
    }

    fn scheduled_event_users(
        self,
        via: &impl AsHttp,
        event: ScheduledEventId,
    ) -> ScheduledEventUsers {
        via.as_http().scheduled_event_users(self, event)
    }

    fn fetch_automod_rules(
        self,
        via: &impl AsHttp,
    ) -> BoxFuture<'static, Result<Vec<AutoModerationRule>>> {
        let (http, gate) = (via.as_http().clone(), Gate::of(via));
        Box::pin(async move {
            gate.guild(self, Permissions::MANAGE_GUILD)?;
            Ok(http.api().list_auto_moderation_rules(self).await?)
        })
    }

    fn fetch_automod_rule(
        self,
        via: &impl AsHttp,
        rule: AutoModerationRuleId,
    ) -> BoxFuture<'static, Result<AutoModerationRule>> {
        let (http, gate) = (via.as_http().clone(), Gate::of(via));
        Box::pin(async move {
            gate.guild(self, Permissions::MANAGE_GUILD)?;
            Ok(http.api().get_auto_moderation_rule(self, rule).await?)
        })
    }

    fn create_automod_rule(
        self,
        via: &impl AsHttp,
        name: impl Into<String>,
        trigger: AutoModTrigger,
    ) -> CreateAutoModRule {
        CreateAutoModRule::new(
            via.as_http().clone(),
            Gate::of(via),
            self,
            name.into(),
            trigger,
        )
    }

    fn edit_automod_rule(self, via: &impl AsHttp, rule: AutoModerationRuleId) -> EditAutoModRule {
        EditAutoModRule::new(via.as_http().clone(), Gate::of(via), self, rule)
    }

    fn delete_automod_rule(
        self,
        via: &impl AsHttp,
        rule: AutoModerationRuleId,
    ) -> DeleteAutoModRule {
        DeleteAutoModRule::new(via.as_http().clone(), Gate::of(via), self, rule)
    }

    fn fetch_soundboard_sounds(
        self,
        via: &impl AsHttp,
    ) -> BoxFuture<'static, Result<Vec<SoundboardSound>>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().list_guild_soundboard_sounds(self).await?.items) })
    }

    fn fetch_soundboard_sound(
        self,
        via: &impl AsHttp,
        sound: SoundboardSoundId,
    ) -> BoxFuture<'static, Result<SoundboardSound>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().get_guild_soundboard_sound(self, sound).await?) })
    }

    fn create_soundboard_sound(
        self,
        via: &impl AsHttp,
        name: impl Into<String>,
        sound: impl Into<Vec<u8>>,
    ) -> CreateSoundboardSound {
        CreateSoundboardSound::new(
            via.as_http().clone(),
            Gate::of(via),
            self,
            name.into(),
            sound.into(),
        )
    }

    fn edit_soundboard_sound(
        self,
        via: &impl AsHttp,
        sound: SoundboardSoundId,
    ) -> EditSoundboardSound {
        EditSoundboardSound::new(via.as_http().clone(), Gate::of(via), self, sound)
    }

    fn delete_soundboard_sound(
        self,
        via: &impl AsHttp,
        sound: SoundboardSoundId,
    ) -> DeleteSoundboardSound {
        DeleteSoundboardSound::new(via.as_http().clone(), Gate::of(via), self, sound)
    }

    fn fetch_onboarding(
        self,
        via: &impl AsHttp,
    ) -> BoxFuture<'static, Result<rda_model::guild::GuildOnboarding>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().get_guild_onboarding(self).await?) })
    }

    fn edit_onboarding(self, via: &impl AsHttp) -> EditOnboarding {
        EditOnboarding::new(via.as_http().clone(), Gate::of(via), self)
    }

    fn fetch_welcome_screen(
        self,
        via: &impl AsHttp,
    ) -> BoxFuture<'static, Result<GuildWelcomeScreen>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().get_guild_welcome_screen(self).await?) })
    }

    fn edit_welcome_screen(self, via: &impl AsHttp) -> EditWelcomeScreen {
        EditWelcomeScreen::new(via.as_http().clone(), Gate::of(via), self)
    }
}

// discord: developers/resources/guild.mdx, "Modify Guild Member":
// communication_disabled_until is at most 28 days in the future.
const TIMEOUT_MAX: Duration = Duration::from_secs(28 * 24 * 60 * 60);

/// A ban from [`GuildIdExt::ban`]; await it to send.
#[must_use = "nobody is banned until it is awaited"]
pub struct Ban {
    http: Http,
    gate: Gate,
    guild: GuildId,
    user: UserId,
    delete_messages: Duration,
    reason: Option<String>,
}

impl Ban {
    fn new(via: &impl AsHttp, guild: GuildId, user: UserId) -> Self {
        Self {
            http: via.as_http().clone(),
            gate: Gate::of(via),
            guild,
            user,
            delete_messages: Duration::ZERO,
            reason: None,
        }
    }

    /// Also deletes the messages the user sent in the last `period`, at
    /// most 7 days (whole seconds; the default deletes none).
    pub fn delete_messages(mut self, period: Duration) -> Self {
        self.delete_messages = period;
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for Ban {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ban")
            .field("guild", &self.guild)
            .field("user", &self.user)
            .field("delete_messages", &self.delete_messages)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for Ban {
    type Output = Result;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the ban.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, when the message deletion
    /// period is longer than 7 days; a `MissingPermissions` user
    /// error when the preflight knows the bot cannot ban the user;
    /// otherwise when Discord rejects the request.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            if self.delete_messages > DELETE_MESSAGES_MAX {
                return Err(Error::user(DELETE_MESSAGES_TOO_LONG));
            }
            self.gate.member(self.guild, self.user, MemberAction::Ban)?;
            let mut body = BanUserFromGuildRequest::new();
            let seconds = whole_seconds(self.delete_messages);
            if seconds > 0 {
                body = body.delete_message_seconds(seconds);
            }
            let mut request = self
                .http
                .api()
                .ban_user_from_guild(self.guild, self.user, body);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            request.await?;
            Ok(())
        })
    }
}

/// What a [`Moderation`] does.
#[derive(Clone, Debug)]
enum Act {
    Unban(UserId),
    Kick(UserId),
    /// A timeout of this length, or `None` to end one.
    Timeout(UserId, Option<Duration>),
    AddRole(UserId, RoleId),
    RemoveRole(UserId, RoleId),
    /// A member's new nickname, or `None` to remove it.
    Nickname(UserId, Option<String>),
    /// The bot's own new nickname, or `None` to remove it.
    MyNickname(Option<String>),
}

/// The most characters a nickname can have.
// discord: developers/resources/user.mdx, "Usernames and Nicknames".
const NICKNAME_MAX: usize = rda_model::limits::NICKNAME;

/// An unban, a kick, a timeout change, a role change or a nickname change
/// from [`GuildIdExt`]; await it to send.
#[must_use = "nothing happens until it is awaited"]
pub struct Moderation {
    http: Http,
    gate: Gate,
    guild: GuildId,
    act: Act,
    reason: Option<String>,
}

impl Moderation {
    fn new(via: &impl AsHttp, guild: GuildId, act: Act) -> Self {
        Self {
            http: via.as_http().clone(),
            gate: Gate::of(via),
            guild,
            act,
            reason: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for Moderation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Moderation")
            .field("guild", &self.guild)
            .field("act", &self.act)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for Moderation {
    type Output = Result;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the request.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a timeout of zero or of
    /// more than 28 days, or a nickname of more than 32 characters (so a
    /// value the user typed can be passed through); a `MissingPermissions`
    /// user error when the preflight knows the bot cannot do it; otherwise
    /// when Discord rejects the request.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let Self {
                http,
                gate,
                guild,
                act,
                reason,
            } = self;
            let reason = reason.as_deref();
            match act {
                // discord: developers/resources/guild.mdx, "Remove Guild
                // Ban": needs BAN_MEMBERS.
                Act::Unban(user) => {
                    gate.guild(guild, Permissions::BAN_MEMBERS)?;
                    let mut request = http.api().unban_user_from_guild(guild, user);
                    if let Some(reason) = reason {
                        request = request.reason(reason);
                    }
                    request.await?;
                }
                Act::Kick(user) => {
                    gate.member(guild, user, MemberAction::Kick)?;
                    let mut request = http.api().delete_guild_member(guild, user);
                    if let Some(reason) = reason {
                        request = request.reason(reason);
                    }
                    request.await?;
                }
                Act::AddRole(user, role) => {
                    gate.role(guild, role, RoleAction::Assign)?;
                    let mut request = http.api().add_guild_member_role(guild, user, role);
                    if let Some(reason) = reason {
                        request = request.reason(reason);
                    }
                    request.await?;
                }
                Act::RemoveRole(user, role) => {
                    gate.role(guild, role, RoleAction::Remove)?;
                    let mut request = http.api().delete_guild_member_role(guild, user, role);
                    if let Some(reason) = reason {
                        request = request.reason(reason);
                    }
                    request.await?;
                }
                // A nickname or timeout is a member edit of one field.
                Act::Nickname(user, nick) => {
                    let edit = EditMember::new(http, gate, guild, user);
                    let edit = match nick {
                        Some(nick) => edit.nickname(nick),
                        None => edit.clear_nickname(),
                    };
                    with_reason(edit, reason).send().await?;
                }
                Act::Timeout(user, duration) => {
                    let edit = EditMember::new(http, gate, guild, user);
                    let edit = match duration {
                        Some(duration) => edit.timeout(duration),
                        None => edit.clear_timeout(),
                    };
                    with_reason(edit, reason).send().await?;
                }
                Act::MyNickname(nick) => {
                    let nick = checked_nickname(nick.as_deref())?;
                    gate.guild(guild, Permissions::CHANGE_NICKNAME)?;
                    let body = rda_http::api::UpdateMyGuildMemberRequest::new();
                    let body = match nick {
                        Some(nick) => body.nick(nick),
                        None => body.clear_nick(),
                    };
                    let mut request = http.api().update_my_guild_member(guild, body).idempotent();
                    if let Some(reason) = reason {
                        request = request.reason(reason);
                    }
                    request.await?;
                }
            }
            Ok(())
        })
    }
}

/// The nickname to send: `None` (removing it) for `None` or an empty
/// text.
///
/// # Errors
///
/// A user error for a nickname of more than 32 characters.
fn checked_nickname(nick: Option<&str>) -> Result<Option<&str>> {
    match nick.filter(|nick| !nick.is_empty()) {
        Some(nick) if nick.chars().count() > NICKNAME_MAX => Err(Error::user(
            "A nickname has at most 32 characters; choose a shorter one.",
        )),
        nick => Ok(nick),
    }
}

/// `edit` with the audit log reason `reason`, if any.
fn with_reason(edit: EditMember, reason: Option<&str>) -> EditMember {
    match reason {
        Some(reason) => edit.reason(reason),
        None => edit,
    }
}

/// A destructive bulk action needs confirmation when it affects more than
/// this many members...
const MASS_MIN: u64 = 3;
/// ...and more than one in this many of the guild's members (20%).
const MASS_SHARE: u64 = 5;

/// Fails with a user error when removing `affected` members of `guild` is
/// a mass action: more than 3 and more than 20% of its approximate member
/// count, which costs one request. `what` names the action in the error.
async fn guard_mass_action(http: &Http, guild: GuildId, affected: u64, what: &str) -> Result {
    if affected <= MASS_MIN {
        return Ok(());
    }
    let total = http
        .api()
        .get_guild(guild)
        .with_counts(true)
        .await?
        .approximate_member_count;
    let total = total
        .and_then(|total| u64::try_from(total).ok())
        .unwrap_or(0);
    if affected.saturating_mul(MASS_SHARE) > total {
        return Err(Error::user(format!(
            "This {what} would affect {affected} of about {total} members, more than 20%. \
             Nothing was done; confirm it to go ahead."
        )));
    }
    Ok(())
}

// discord: developers/resources/guild.mdx, "Bulk Guild Ban": up to 200
// users, messages deleted for 0 to 604800 seconds, error 500000 when none
// could be banned.
const BULK_BAN_MAX: usize = rda_model::limits::BULK_BAN_USERS;
const DELETE_MESSAGES_MAX: Duration = Duration::from_secs(604_800);

/// What the user reads when a ban should delete more than that.
const DELETE_MESSAGES_TOO_LONG: &str = "A ban deletes messages of at most the last 7 days.";

/// What a bulk operation did: the items it handled and those it could
/// not. Returned by [`GuildIdExt::bulk_ban`], [`Purge::outcome`],
/// [`BulkDelete::outcome`] and [`MoveMembers::outcome`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BulkOutcome<T> {
    /// The items the operation succeeded for.
    pub ok: Vec<T>,
    /// The items it failed for.
    pub failed: Vec<T>,
}

impl<T> Default for BulkOutcome<T> {
    fn default() -> Self {
        Self {
            ok: Vec::new(),
            failed: Vec::new(),
        }
    }
}

/// A bulk ban from [`GuildIdExt::bulk_ban`]; await it to send.
#[must_use = "nobody is banned until it is awaited"]
pub struct BulkBan {
    http: Http,
    gate: Gate,
    guild: GuildId,
    users: Vec<UserId>,
    delete_messages: Duration,
    reason: Option<String>,
    confirmed: bool,
}

impl BulkBan {
    /// `users` has nobody twice.
    fn new(via: &impl AsHttp, guild: GuildId, users: Vec<UserId>) -> Self {
        Self {
            http: via.as_http().clone(),
            gate: Gate::of(via),
            guild,
            users,
            delete_messages: Duration::ZERO,
            reason: None,
            confirmed: false,
        }
    }

    /// Confirms a mass ban. Without it, banning more than 3 users and more
    /// than 20% of the guild's approximate member count fails with a user
    /// error and bans nobody, so a bug or a mistyped list cannot empty the
    /// guild. Checking costs one extra request (the member count) when
    /// more than 3 users are banned. Call it once a moderator has
    /// confirmed, for example with a button.
    pub fn confirm(self) -> Self {
        self.confirm_if(true)
    }

    /// Confirms the ban like [`confirm`](Self::confirm) if `condition` is
    /// true and keeps the size check if it is false. Use it with the
    /// moderator's answer, such as whether the confirm button was pressed.
    pub fn confirm_if(mut self, condition: bool) -> Self {
        self.confirmed = condition;
        self
    }

    /// Also deletes the messages the users sent in the last `period`, at
    /// most 7 days (whole seconds; the default deletes none).
    pub fn delete_messages(mut self, period: Duration) -> Self {
        self.delete_messages = period;
        self
    }

    /// The reason shown in the guild's audit log, 1 to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for BulkBan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BulkBan")
            .field("guild", &self.guild)
            .field("users", &self.users.len())
            .field("delete_messages", &self.delete_messages)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for BulkBan {
    type Output = Result<BulkOutcome<UserId>>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the bans, one request per 200 users.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, when the message deletion
    /// period is longer than 7 days, and, before any ban, for an unconfirmed mass ban (see [`BulkBan::confirm`]); otherwise
    /// when Discord rejects the first request (for example for missing
    /// permissions). When a later one fails, earlier batches are banned
    /// already: the outcome then names them, the users that are left count
    /// as failed, and the error is logged.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            if self.delete_messages > DELETE_MESSAGES_MAX {
                return Err(Error::user(DELETE_MESSAGES_TOO_LONG));
            }
            // discord: developers/resources/guild.mdx, "Bulk Guild Ban":
            // needs both Ban Members and Manage Guild.
            self.gate.guild(
                self.guild,
                Permissions::BAN_MEMBERS | Permissions::MANAGE_GUILD,
            )?;
            if !self.confirmed {
                let affected = u64::try_from(self.users.len()).unwrap_or(u64::MAX);
                guard_mass_action(&self.http, self.guild, affected, "ban").await?;
            }
            let seconds = whole_seconds(self.delete_messages);
            let mut outcome = BulkOutcome::default();
            for (sent, batch) in self.users.chunks(BULK_BAN_MAX).enumerate() {
                let mut body = BulkBanUsersFromGuildRequest::new(batch.iter().copied());
                if seconds > 0 {
                    body = body.delete_message_seconds(seconds);
                }
                let mut request = self.http.api().bulk_ban_users_from_guild(self.guild, body);
                if let Some(reason) = &self.reason {
                    request = request.reason(reason);
                }
                match request.await {
                    Ok(result) => {
                        outcome.ok.extend(result.banned_users);
                        outcome.failed.extend(result.failed_users);
                    }
                    // Discord answers with this error when it banned no one.
                    Err(error)
                        if error.code() == Some(rda_http::error::codes::FAILED_TO_BAN_USERS) =>
                    {
                        outcome.failed.extend_from_slice(batch);
                    }
                    // An error would hide who is banned already.
                    Err(error) if !outcome.ok.is_empty() => {
                        let left = &self.users[sent * BULK_BAN_MAX..];
                        tracing::warn!(guild = %self.guild, left = left.len(), %error, "a bulk ban stopped before everyone was banned");
                        outcome.failed.extend_from_slice(left);
                        break;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            Ok(outcome)
        })
    }
}
