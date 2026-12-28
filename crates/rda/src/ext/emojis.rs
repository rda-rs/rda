//! Custom emoji builders from [`GuildIdExt`](super::GuildIdExt), and the
//! requests behind the application emoji methods of
//! [`ApplicationIdExt`](crate::monetization::ApplicationIdExt).

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::{
    CreateApplicationEmojiRequest, CreateGuildEmojiRequest, UpdateApplicationEmojiRequest,
    UpdateGuildEmojiRequest,
};
use rda_http::client::Http;
use rda_model::guild::Emoji;
use rda_model::id::{ApplicationId, EmojiId, GuildId, RoleId};
use rda_model::limits;

use super::image::image_data;
use crate::error::{Error, Result};

// discord: discord-api-spec openapi.json, `POST /guilds/{guild_id}/emojis`
// and `POST /applications/{application_id}/emojis`: `name` is 2 to 32
// characters; developers/resources/emoji.mdx, "Create Guild Emoji": an
// emoji file is at most 256 KiB.
const NAME_MIN: usize = 2;
const NAME_MAX: usize = limits::EMOJI_NAME;
const IMAGE_MAX: usize = limits::EMOJI_FILE_BYTES;

/// Fails with a user error for an emoji name outside 2 to 32 characters.
fn check_name(name: &str) -> Result {
    let length = name.chars().count();
    if !(NAME_MIN..=NAME_MAX).contains(&length) {
        return Err(Error::user(
            "An emoji name has 2 to 32 characters; choose another one.",
        ));
    }
    Ok(())
}

/// The roles without repeats, in the order first given, as the request
/// bodies take them.
fn unique_roles(roles: Vec<RoleId>) -> Vec<RoleId> {
    let mut unique = Vec::with_capacity(roles.len());
    for role in roles {
        if !unique.contains(&role) {
            unique.push(role);
        }
    }
    unique
}

/// A new guild emoji, from
/// [`GuildIdExt::create_emoji`](super::GuildIdExt::create_emoji); await it
/// for the emoji.
#[must_use = "no emoji is created until it is awaited"]
pub struct CreateEmoji {
    http: Http,
    guild: GuildId,
    name: String,
    image: Vec<u8>,
    roles: Vec<RoleId>,
    reason: Option<String>,
}

impl CreateEmoji {
    pub(super) fn new(http: Http, guild: GuildId, name: String, image: Vec<u8>) -> Self {
        Self {
            http,
            guild,
            name,
            image,
            roles: Vec::new(),
            reason: None,
        }
    }

    /// Lets only members with one of `roles` use the emoji; without it
    /// everyone can. Repeated roles are sent once. An emoji limited to
    /// subscription roles is a premium emoji, and cannot be turned into a
    /// normal one later.
    pub fn roles(mut self, roles: impl IntoIterator<Item = RoleId>) -> Self {
        self.roles.extend(roles);
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for CreateEmoji {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateEmoji")
            .field("guild", &self.guild)
            .field("name", &self.name)
            .field("image", &self.image.len())
            .field("roles", &self.roles)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for CreateEmoji {
    type Output = Result<Emoji>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Uploads the emoji.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a name outside 2 to 32
    /// characters, an image larger than 256 KiB or one that is not a PNG,
    /// JPEG, GIF, WebP or AVIF file; otherwise when Discord rejects it,
    /// for example for missing Create Expressions or a full emoji list.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            check_name(&self.name)?;
            let image = image_data(&self.image, IMAGE_MAX, "emoji image")?;
            let mut body = CreateGuildEmojiRequest::new(self.name, image);
            if !self.roles.is_empty() {
                body = body.roles(unique_roles(self.roles));
            }
            let mut request = self.http.api().create_guild_emoji(self.guild, body);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// A change to a guild emoji, from
/// [`GuildIdExt::edit_emoji`](super::GuildIdExt::edit_emoji); await it for
/// the emoji as it is afterwards. Only what is set changes.
#[must_use = "nothing changes until it is awaited"]
pub struct EditEmoji {
    http: Http,
    guild: GuildId,
    emoji: EmojiId,
    name: Option<String>,
    /// The new role list; `Some` of an empty list lets everyone use it.
    roles: Option<Vec<RoleId>>,
    reason: Option<String>,
}

impl EditEmoji {
    pub(super) fn new(http: Http, guild: GuildId, emoji: EmojiId) -> Self {
        Self {
            http,
            guild,
            emoji,
            name: None,
            roles: None,
            reason: None,
        }
    }

    /// Renames the emoji (2 to 32 characters).
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Lets only members with one of `roles` use the emoji, replacing the
    /// roles it had. Overrides an earlier
    /// [`clear_roles`](Self::clear_roles).
    pub fn roles(mut self, roles: impl IntoIterator<Item = RoleId>) -> Self {
        self.roles = Some(roles.into_iter().collect());
        self
    }

    /// Lets everyone use the emoji again. Overrides an earlier
    /// [`roles`](Self::roles).
    pub fn clear_roles(mut self) -> Self {
        self.roles = Some(Vec::new());
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for EditEmoji {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditEmoji")
            .field("guild", &self.guild)
            .field("emoji", &self.emoji)
            .field("name", &self.name)
            .field("roles", &self.roles)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for EditEmoji {
    type Output = Result<Emoji>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the change.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a name outside 2 to 32
    /// characters; otherwise when Discord rejects it, for example for
    /// missing permissions or an unknown emoji.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut body = UpdateGuildEmojiRequest::new();
            if let Some(name) = self.name {
                check_name(&name)?;
                body = body.name(name);
            }
            // discord: developers/resources/emoji.mdx, "Modify Guild Emoji":
            // `roles` is a nullable array; an empty one lifts the limit.
            if let Some(roles) = self.roles {
                body = body.roles(unique_roles(roles));
            }
            let mut request = self
                .http
                .api()
                .update_guild_emoji(self.guild, self.emoji, body)
                .idempotent();
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// A guild emoji deletion, from
/// [`GuildIdExt::delete_emoji`](super::GuildIdExt::delete_emoji); await it
/// to delete.
#[must_use = "nothing is deleted until it is awaited"]
pub struct DeleteEmoji {
    http: Http,
    guild: GuildId,
    emoji: EmojiId,
    reason: Option<String>,
}

impl DeleteEmoji {
    pub(super) fn new(http: Http, guild: GuildId, emoji: EmojiId) -> Self {
        Self {
            http,
            guild,
            emoji,
            reason: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for DeleteEmoji {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeleteEmoji")
            .field("guild", &self.guild)
            .field("emoji", &self.emoji)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for DeleteEmoji {
    type Output = Result;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Deletes the emoji.
    ///
    /// # Errors
    ///
    /// When Discord rejects it, for example for missing permissions or an
    /// unknown emoji.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut request = self.http.api().delete_guild_emoji(self.guild, self.emoji);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            request.await?;
            Ok(())
        })
    }
}

/// Uploads an application emoji named `name` from the image `image`.
///
/// # Errors
///
/// A user error, before anything is sent, for a bad name or image (see
/// [`CreateEmoji`]); otherwise when Discord rejects it.
pub(crate) async fn create_application_emoji(
    http: Http,
    application: ApplicationId,
    name: String,
    image: Vec<u8>,
) -> Result<Emoji> {
    check_name(&name)?;
    let image = image_data(&image, IMAGE_MAX, "emoji image")?;
    let body = CreateApplicationEmojiRequest::new(name, image);
    Ok(http
        .api()
        .create_application_emoji(application, body)
        .await?)
}

/// Renames the application emoji `emoji` to `name`.
///
/// # Errors
///
/// A user error, before anything is sent, for a name outside 2 to 32
/// characters; otherwise when Discord rejects it.
pub(crate) async fn rename_application_emoji(
    http: Http,
    application: ApplicationId,
    emoji: EmojiId,
    name: String,
) -> Result<Emoji> {
    check_name(&name)?;
    let body = UpdateApplicationEmojiRequest::new().name(name);
    Ok(http
        .api()
        .update_application_emoji(application, emoji, body)
        .idempotent()
        .await?)
}
