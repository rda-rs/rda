//! The guild sticker builder from [`GuildIdExt`](super::GuildIdExt).

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::builders::upload::Upload;
use rda_http::client::Http;
use rda_http::uploads::CreateGuildStickerRequest;
use rda_model::guild::GuildSticker;
use rda_model::id::GuildId;

use super::image::content_type;
use crate::error::{Error, Result};

// discord: developers/resources/sticker.mdx, "Create Guild Sticker": name
// 2 to 30 characters, description empty or 2 to 100, tags up to 200 (the
// spec wants at least 1), and a PNG, APNG, GIF or Lottie JSON file of at
// most 512 KiB.
const FILE_MAX: usize = 512 * 1024;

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
        let length = |text: &str| text.chars().count();
        if !(2..=30).contains(&length(&self.name)) {
            return Err(Error::user(
                "A sticker name has 2 to 30 characters; choose another one.",
            ));
        }
        if !(1..=200).contains(&length(&self.tags)) {
            return Err(Error::user(
                "A sticker needs tags of 1 to 200 characters, such as the emoji name `wave`.",
            ));
        }
        if !self.description.is_empty() && !(2..=100).contains(&length(&self.description)) {
            return Err(Error::user(
                "A sticker description has 2 to 100 characters, or is left out.",
            ));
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
