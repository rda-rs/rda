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
//! the helper then fails with the middleware's error. Through an [`Http`]
//! client they do not: `Http` is the transport layer, usable without a
//! client, so it knows no client's middleware. Pass the context, or the
//! `&ctx.http()` it lends ([`ContextHttp`](crate::context::ContextHttp)), to
//! keep the middleware in the path; a clone of `ctx.http()` loses it.
//!
//! # Permission preflight
//!
//! Unless [`ClientBuilder::without_preflight`] turns it
//! off, the helpers called through a handler context first check against
//! the cache whether Discord would refuse the request for lack of
//! permissions, and fail with a
//! [`MissingPermissions`](crate::error::ErrorKind::MissingPermissions)
//! user error instead of sending it. Each helper's docs name the
//! permissions it checks; when the cache cannot tell, the request is sent.
//! The check runs when the returned future is first polled. See
//! [`helpers::preflight`].
//!
//!
//! [`Http`]: rda_http::client::Http
#![cfg_attr(
    all(feature = "gateway", feature = "cache"),
    doc = "[`ClientBuilder::without_preflight`]: crate::client::ClientBuilder::without_preflight"
)]
#![cfg_attr(
    not(all(feature = "gateway", feature = "cache")),
    doc = "[`ClientBuilder::without_preflight`]: crate#feature-flags"
)]
#![cfg_attr(
    feature = "cache",
    doc = "[`helpers::preflight`]: crate::helpers::preflight"
)]
#![cfg_attr(
    not(feature = "cache"),
    doc = "[`helpers::preflight`]: crate#feature-flags"
)]

mod add_member;
mod application_edit;
mod attachments;
mod audit_log;
mod automod;
mod channel_actions;
mod channel_ext;
mod channels;
mod clone_channel;
pub(crate) mod emojis;
mod forum_tags;
mod gate;
mod guild_edit;
mod guild_ext;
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
mod message_ext;
mod message_ref;
mod message_search;
mod moderation;
mod occurrences;
mod onboarding;
mod permissions_ext;
mod profile;
mod purge;
mod roles;
mod scheduled_events;
mod send;
mod soundboard;
mod stage;
mod stickers;
mod templates;
mod threads;
mod transcript;
mod user_ext;
mod via;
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
pub use channel_ext::ChannelIdExt;
use channel_ext::{BULK_DELETE_MAX, bulk_delete_cutoff, whole_seconds};
pub use channels::{CreateChannel, DeleteChannel, EditChannel};
pub use clone_channel::{CloneChannel, SyncOverwrites};
pub use emojis::{CreateEmoji, DeleteEmoji, EditEmoji};
pub use forum_tags::ForumTagDraft;
pub(crate) use gate::Gate;
pub use guild_edit::EditGuild;
pub use guild_ext::GuildIdExt;
pub use guild_info::{DeleteIntegration, EditWidget};
pub use incidents::EditIncidentActions;
pub use invite_users::{InviteUsers, invite_users};
pub use invites::{CreateInvite, DeleteInvite, FetchInvite, fetch_invite};
pub use join_requests::{FetchJoinRequests, RejectJoinRequest};
pub use lobbies::{LobbyIdExt, SaveLobby, create_lobby};
pub use member_edit::{AddRoles, ChangeRoles, EditMember, RemoveRoles};
pub use members::{Prune, PruneDryRun, SearchMembers};
pub use message_actions::{BulkDelete, DeleteMessage, MoveMembers, PinMessage, SwitchInvites};
pub use message_ext::MessageExt;
pub(crate) use message_ext::edit_message;
use message_ext::{PIN, message_if_there};
pub use message_ref::{AsMessage, MessageRef, PollState, Reference};
pub use message_search::{FoundMessages, SearchMessages};
use moderation::{Act, TIMEOUT_MAX, checked_nickname, guard_mass_action};
pub use moderation::{Ban, BulkBan, BulkOutcome, Moderation};
pub use occurrences::{EditOccurrence, Occurrence};
pub use onboarding::{
    EditOnboarding, EditWelcomeScreen, PromptDraft, PromptOptionDraft, WelcomeChannel,
};
pub use permissions_ext::PermissionsExt;
pub use profile::{EditGuildProfile, EditProfile, edit_profile};
pub use purge::Purge;
pub use roles::{CreateRole, DeleteRole, EditRole};
pub use scheduled_events::{
    CreateScheduledEvent, EditScheduledEvent, EventLocation, FetchScheduledEvent,
    FetchScheduledEvents,
};
pub use send::SendMessage;
use send::To;
pub(crate) use send::repeatable;
pub use soundboard::{
    CreateSoundboardSound, DeleteSoundboardSound, EditSoundboardSound, SendSoundboardSound,
    default_soundboard_sounds,
};
pub use stage::{CreateStageInstance, DeleteStageInstance, EditStageInstance};
pub use stickers::{CreateSticker, DeleteSticker, EditSticker, fetch_sticker_packs};
pub use templates::{CreateTemplate, EditTemplate, fetch_template};
pub use threads::{CreateMessageThread, CreatePost, CreateThread, EditThread};
pub use transcript::{FetchTranscript, Transcript, transcript};
pub use user_ext::UserIdExt;
pub use via::AsHttp;
pub(crate) use via::{outgoing_of, run_outgoing};
pub use webhooks::{CreateWebhook, DeleteWebhook, EditWebhook, WebhookIdExt};
