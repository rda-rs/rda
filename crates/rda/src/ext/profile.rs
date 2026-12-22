//! The bot's own profile: [`edit_profile`] everywhere and
//! [`GuildIdExt::edit_my_profile`](super::GuildIdExt::edit_my_profile) in
//! one guild.

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::{BotAccountPatchRequest, UpdateMyGuildMemberRequest};
use rda_http::client::Http;
use rda_model::guild::PrivateGuildMember;
use rda_model::id::GuildId;
use rda_model::permissions::Permissions;
use rda_model::user::UserPii;
use serde_json::{Map, Value};

use super::image::{NO_LIMIT, data_uri};
use super::{AsHttp, Gate};
use crate::error::{Error, Result};

/// An image to set, or `Some(None)` to remove the one there is.
type Image = Option<Option<Vec<u8>>>;

/// Changes the bot's own profile, as every server sees it: set the
/// username, avatar or banner on the returned [`EditProfile`], then await
/// it.
///
/// Discord allows only a few of these changes per hour, so make them when
/// something changed and not at every start. For a profile in one server,
/// use [`GuildIdExt::edit_my_profile`](super::GuildIdExt::edit_my_profile);
/// for the activity under the bot's name, `Ctx::set_presence`.
///
/// Low-level equivalent: [`Api::update_my_user`](rda_http::client::Api::update_my_user).
///
/// # Examples
///
/// ```no_run
/// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
/// use rda::ext::edit_profile;
///
/// let avatar = std::fs::read("winter.png")?;
/// edit_profile(&ctx).avatar(avatar).await?;
/// # Ok(()) }
/// ```
// discord: developers/resources/user.mdx, "Modify Current User".
pub fn edit_profile(via: &impl AsHttp) -> EditProfile {
    EditProfile {
        http: via.as_http().clone(),
        username: None,
        avatar: None,
        banner: None,
    }
}

/// A change to the bot's profile, from [`edit_profile`]; await it for the
/// bot's user as it is afterwards. Only what is set changes.
#[must_use = "nothing changes until it is awaited"]
pub struct EditProfile {
    http: Http,
    username: Option<String>,
    avatar: Image,
    banner: Image,
}

impl EditProfile {
    /// Renames the bot (2 to 32 characters).
    pub fn username(mut self, username: impl Into<String>) -> Self {
        self.username = Some(username.into());
        self
    }

    /// Sets the bot's avatar everywhere from the bytes of a PNG, JPEG or GIF
    /// file.
    pub fn avatar(mut self, image: impl Into<Vec<u8>>) -> Self {
        self.avatar = Some(Some(image.into()));
        self
    }

    /// Removes the bot's avatar everywhere.
    pub fn clear_avatar(mut self) -> Self {
        self.avatar = Some(None);
        self
    }

    /// Sets the bot's banner everywhere from the bytes of a PNG, JPEG or GIF
    /// file.
    pub fn banner(mut self, image: impl Into<Vec<u8>>) -> Self {
        self.banner = Some(Some(image.into()));
        self
    }

    /// Removes the bot's banner everywhere.
    pub fn clear_banner(mut self) -> Self {
        self.banner = Some(None);
        self
    }
}

impl fmt::Debug for EditProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditProfile")
            .field("username", &self.username)
            .field(
                "avatar",
                &self
                    .avatar
                    .as_ref()
                    .map(|image| image.as_ref().map(Vec::len)),
            )
            .field(
                "banner",
                &self
                    .banner
                    .as_ref()
                    .map(|image| image.as_ref().map(Vec::len)),
            )
            .finish_non_exhaustive()
    }
}

impl IntoFuture for EditProfile {
    type Output = Result<UserPii>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the change.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a username outside 2 to
    /// 32 characters or an image in an unknown format; otherwise when
    /// Discord rejects it, for example because the profile was changed too
    /// often.
    // discord: developers/resources/user.mdx, "Usernames and Nicknames"
    // (2 to 32 characters).
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            // The request type of the schema insists on a username, which
            // the documentation does not; leaving it out keeps the name.
            let mut body = Map::new();
            if let Some(username) = self.username {
                if !(2..=32).contains(&username.chars().count()) {
                    return Err(Error::user(
                        "A username has 2 to 32 characters; choose another one.",
                    ));
                }
                body.insert("username".to_owned(), username.into());
            }
            for (key, image) in [("avatar", self.avatar), ("banner", self.banner)] {
                if let Some(image) = image {
                    let value = match image {
                        Some(image) => data_uri(&image, NO_LIMIT, key)?.into(),
                        None => Value::Null,
                    };
                    body.insert(key.to_owned(), value);
                }
            }
            Ok(self
                .http
                .api()
                .update_my_user(BotAccountPatchRequest::new(""))
                .json(&body)
                .await?)
        })
    }
}

/// A change to the bot's profile in one guild, from
/// [`GuildIdExt::edit_my_profile`](super::GuildIdExt::edit_my_profile);
/// await it for the bot's member as it is afterwards. Only what is set
/// changes; what is removed shows the bot's global profile again.
#[must_use = "nothing changes until it is awaited"]
pub struct EditGuildProfile {
    http: Http,
    gate: Gate,
    guild: GuildId,
    nickname: Option<Option<String>>,
    bio: Option<Option<String>>,
    avatar: Image,
    banner: Image,
    reason: Option<String>,
}

impl EditGuildProfile {
    pub(super) fn new(http: Http, gate: Gate, guild: GuildId) -> Self {
        Self {
            http,
            gate,
            guild,
            nickname: None,
            bio: None,
            avatar: None,
            banner: None,
            reason: None,
        }
    }

    /// Sets the bot's nickname in the guild (up to 32 characters). Needs
    /// the Change Nickname permission.
    pub fn nickname(mut self, nickname: impl Into<String>) -> Self {
        self.nickname = Some(Some(nickname.into()));
        self
    }

    /// Removes the bot's nickname in the guild.
    pub fn clear_nickname(mut self) -> Self {
        self.nickname = Some(None);
        self
    }

    /// Sets the bot's "about me" text in the guild.
    pub fn bio(mut self, bio: impl Into<String>) -> Self {
        self.bio = Some(Some(bio.into()));
        self
    }

    /// Removes the bot's "about me" text in the guild.
    pub fn clear_bio(mut self) -> Self {
        self.bio = Some(None);
        self
    }

    /// Sets the bot's avatar in the guild from the bytes of a PNG, JPEG or GIF
    /// file.
    pub fn avatar(mut self, image: impl Into<Vec<u8>>) -> Self {
        self.avatar = Some(Some(image.into()));
        self
    }

    /// Removes the bot's avatar in the guild.
    pub fn clear_avatar(mut self) -> Self {
        self.avatar = Some(None);
        self
    }

    /// Sets the bot's banner in the guild from the bytes of a PNG, JPEG or GIF
    /// file.
    pub fn banner(mut self, image: impl Into<Vec<u8>>) -> Self {
        self.banner = Some(Some(image.into()));
        self
    }

    /// Removes the bot's banner in the guild.
    pub fn clear_banner(mut self) -> Self {
        self.banner = Some(None);
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for EditGuildProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditGuildProfile")
            .field("guild", &self.guild)
            .field("nickname", &self.nickname)
            .field("bio", &self.bio)
            .field(
                "avatar",
                &self
                    .avatar
                    .as_ref()
                    .map(|image| image.as_ref().map(Vec::len)),
            )
            .field(
                "banner",
                &self
                    .banner
                    .as_ref()
                    .map(|image| image.as_ref().map(Vec::len)),
            )
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for EditGuildProfile {
    type Output = Result<PrivateGuildMember>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the change.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a nickname of more than
    /// 32 characters or an image in an unknown format; a
    /// `MissingPermissions` user error when the nickname changes and the
    /// preflight knows the bot lacks Change Nickname; otherwise when
    /// Discord rejects it.
    // discord: developers/resources/guild.mdx, "Modify Current Member".
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut body = UpdateMyGuildMemberRequest::new();
            if let Some(nickname) = self.nickname {
                self.gate.guild(self.guild, Permissions::CHANGE_NICKNAME)?;
                body = match nickname {
                    Some(name) if name.chars().count() > 32 => {
                        return Err(Error::user(
                            "A nickname has at most 32 characters; shorten it.",
                        ));
                    }
                    Some(name) => body.nick(name),
                    None => body.clear_nick(),
                };
            }
            if let Some(bio) = self.bio {
                body = match bio {
                    Some(bio) => body.bio(bio),
                    None => body.clear_bio(),
                };
            }
            if let Some(image) = self.avatar {
                body = match image {
                    Some(image) => body.avatar(data_uri(&image, NO_LIMIT, "avatar")?),
                    None => body.clear_avatar(),
                };
            }
            if let Some(image) = self.banner {
                body = match image {
                    Some(image) => body.banner(data_uri(&image, NO_LIMIT, "banner")?),
                    None => body.clear_banner(),
                };
            }
            let mut request = self.http.api().update_my_guild_member(self.guild, body);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}
