//! The guild sticker builders from [`GuildIdExt`](super::GuildIdExt):
//! creating, changing and deleting stickers.

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::UpdateGuildStickerRequest;
use rda_http::builders::upload::Upload;
use rda_http::client::Http;
use rda_http::uploads::CreateGuildStickerRequest;
use rda_model::guild::GuildSticker;
use rda_model::id::{GuildId, StickerId};
use rda_model::limits;

use super::image::content_type;
use crate::error::{Error, Result};

// discord: developers/resources/sticker.mdx, "Create Guild Sticker": name
// 2 to 30 characters, description empty or 2 to 100, tags up to 200 (the
// spec wants at least 1), and a PNG, APNG, GIF or Lottie JSON file of at
// most 512 KiB.
const FILE_MAX: usize = limits::STICKER_FILE_BYTES;

fn check_name(name: &str) -> Result {
    if !(2..=limits::STICKER_NAME).contains(&name.chars().count()) {
        return Err(Error::user(
            "A sticker name has 2 to 30 characters; choose another one.",
        ));
    }
    Ok(())
}

fn check_tags(tags: &str) -> Result {
    if !(1..=limits::STICKER_TAGS).contains(&tags.chars().count()) {
        return Err(Error::user(
            "A sticker needs tags of 1 to 200 characters, such as the emoji name `wave`.",
        ));
    }
    Ok(())
}

fn check_description(description: &str) -> Result {
    if !(2..=limits::STICKER_DESCRIPTION).contains(&description.chars().count()) {
        return Err(Error::user(
            "A sticker description has 2 to 100 characters, or is left out.",
        ));
    }
    Ok(())
}

/// A new guild sticker, from
/// [`GuildIdExt::create_sticker`](super::GuildIdExt::create_sticker);
/// await it for the sticker.
#[must_use = "no sticker is created until it is awaited"]
pub struct CreateSticker {
    http: Http,
    guild: GuildId,
    name: String,
    tags: String,
    description: String,
    file: Vec<u8>,
    reason: Option<String>,
}

impl CreateSticker {
    pub(super) fn new(
        http: Http,
        guild: GuildId,
        name: String,
        tags: String,
        file: Vec<u8>,
    ) -> Self {
        Self {
            http,
            guild,
            name,
            tags,
            description: String::new(),
            file,
            reason: None,
        }
    }

    /// Describes the sticker (2 to 100 characters), for screen readers and
    /// the sticker picker. Without it the description is empty.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    /// Checks what Discord would reject, and names the file after its
    /// type.
    fn file_name(&self) -> Result<&'static str> {
        check_name(&self.name)?;
        check_tags(&self.tags)?;
        if !self.description.is_empty() {
            check_description(&self.description)?;
        }
        if self.file.len() > FILE_MAX {
            return Err(Error::user(format!(
                "The sticker file is {} KiB; it can be at most 512 KiB.",
                self.file.len().div_ceil(1024)
            )));
        }
        match content_type(&self.file) {
            Some("image/png") => Ok("sticker.png"),
            Some("image/gif") => Ok("sticker.gif"),
            _ if self.file.trim_ascii_start().starts_with(b"{") => Ok("sticker.json"),
            _ => Err(Error::user(
                "The sticker file must be a PNG, APNG, GIF or Lottie JSON file.",
            )),
        }
    }
}

impl fmt::Debug for CreateSticker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateSticker")
            .field("guild", &self.guild)
            .field("name", &self.name)
            .field("tags", &self.tags)
            .field("description", &self.description)
            .field("file", &self.file.len())
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for CreateSticker {
    type Output = Result<GuildSticker>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Uploads the sticker.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a name, tags or
    /// description of the wrong length, a file larger than 512 KiB or one
    /// that is not a PNG, APNG, GIF or JSON file; otherwise when Discord
    /// rejects it, for example for missing Create Expressions, an image
    /// that is too large in pixels or a full sticker list.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let file = Upload::bytes(self.file_name()?, self.file);
            let form = CreateGuildStickerRequest::new(self.name, self.tags, file)
                .description(self.description);
            let mut request = self.http.api().create_guild_sticker(self.guild, form);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// A change to a guild sticker, from
/// [`GuildIdExt::edit_sticker`](super::GuildIdExt::edit_sticker); await it
/// for the sticker as it is afterwards. Only what is set changes; the image
/// of a sticker cannot be changed.
#[must_use = "nothing changes until it is awaited"]
pub struct EditSticker {
    http: Http,
    guild: GuildId,
    sticker: StickerId,
    name: Option<String>,
    tags: Option<String>,
    description: Option<Option<String>>,
    reason: Option<String>,
}

impl EditSticker {
    pub(super) fn new(http: Http, guild: GuildId, sticker: StickerId) -> Self {
        Self {
            http,
            guild,
            sticker,
            name: None,
            tags: None,
            description: None,
            reason: None,
        }
    }

    /// Renames the sticker (2 to 30 characters).
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Changes the tags that suggest the sticker while typing (1 to 200
    /// characters), usually the name of an emoji such as `wave`.
    pub fn tags(mut self, tags: impl Into<String>) -> Self {
        self.tags = Some(tags.into());
        self
    }

    /// Changes the description (2 to 100 characters).
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(Some(description.into()));
        self
    }

    /// Removes the description.
    pub fn clear_description(mut self) -> Self {
        self.description = Some(None);
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for EditSticker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditSticker")
            .field("guild", &self.guild)
            .field("sticker", &self.sticker)
            .field("name", &self.name)
            .field("tags", &self.tags)
            .field("description", &self.description)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for EditSticker {
    type Output = Result<GuildSticker>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the change.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a name, tags or
    /// description of the wrong length; otherwise when Discord rejects it,
    /// for example for missing permissions or an unknown sticker.
    // discord: developers/resources/sticker.mdx, "Modify Guild Sticker".
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut body = UpdateGuildStickerRequest::new();
            if let Some(name) = self.name {
                check_name(&name)?;
                body = body.name(name);
            }
            if let Some(tags) = self.tags {
                check_tags(&tags)?;
                body = body.tags(tags);
            }
            if let Some(description) = self.description {
                body = match description {
                    Some(description) => {
                        check_description(&description)?;
                        body.description(description)
                    }
                    None => body.clear_description(),
                };
            }
            let mut request =
                self.http
                    .api()
                    .update_guild_sticker(self.guild, self.sticker.cast(), body);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// A guild sticker deletion, from
/// [`GuildIdExt::delete_sticker`](super::GuildIdExt::delete_sticker); await
/// it to delete.
#[must_use = "nothing is deleted until it is awaited"]
pub struct DeleteSticker {
    http: Http,
    guild: GuildId,
    sticker: StickerId,
    reason: Option<String>,
}

impl DeleteSticker {
    pub(super) fn new(http: Http, guild: GuildId, sticker: StickerId) -> Self {
        Self {
            http,
            guild,
            sticker,
            reason: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for DeleteSticker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeleteSticker")
            .field("guild", &self.guild)
            .field("sticker", &self.sticker)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for DeleteSticker {
    type Output = Result;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Deletes the sticker.
    ///
    /// # Errors
    ///
    /// When Discord rejects it, for example for missing permissions or an
    /// unknown sticker.
    // discord: developers/resources/sticker.mdx, "Delete Guild Sticker".
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut request = self
                .http
                .api()
                .delete_guild_sticker(self.guild, self.sticker.cast());
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// Fetches the sticker packs of Discord itself, whose stickers every bot can
/// send. Packs change seldom, so keep the answer.
///
/// Low-level equivalent: [`Api::list_sticker_packs`](rda_http::client::Api::list_sticker_packs).
///
/// # Errors
///
/// When Discord rejects the request.
///
/// # Examples
///
/// ```no_run
/// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
/// let packs = rda::ext::fetch_sticker_packs(&ctx).await?;
/// let hello = packs.iter().flat_map(|pack| &pack.stickers).find(|s| &*s.name == "Hello");
/// # let _ = hello;
/// # Ok(()) }
/// ```
// discord: developers/resources/sticker.mdx, "List Sticker Packs".
pub fn fetch_sticker_packs(
    via: &impl super::AsHttp,
) -> rda_base::rt::BoxFuture<'static, Result<Vec<rda_model::message::StickerPack>>> {
    let http = via.as_http().clone();
    Box::pin(async move { Ok(http.api().list_sticker_packs().await?.sticker_packs) })
}
