//! Keeps the extension traits to the types RDA implements them for, so that a
//! later version can add methods to them.

use rda_model::id::{ApplicationId, ChannelId, GuildId, LobbyId, UserId, WebhookId};
use rda_model::message::{Attachment, MessageAttachment};
use rda_model::monetization::Entitlement;
use rda_model::permissions::Permissions;

/// The supertrait that nobody outside this crate can name.
pub trait Sealed {}

macro_rules! sealed {
    ($($ty:ty),+ $(,)?) => {
        $(impl Sealed for $ty {})+
    };
}

sealed!(
    ApplicationId,
    Attachment,
    ChannelId,
    Entitlement,
    GuildId,
    LobbyId,
    MessageAttachment,
    Permissions,
    UserId,
    WebhookId,
);

impl<T> Sealed for Option<T> {}
impl<T, E> Sealed for core::result::Result<T, E> {}
