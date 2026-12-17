//! Users: users, their profiles and connected accounts, and locales.
//!
//! The types here are generated from Discord's OpenAPI schema.

pub use crate::generated::user::*;

use crate::cdn::{CdnUrl, default_avatar_index};
use crate::format::Mention;

impl User {
    /// The URL of the user's avatar, or `None` if they have not set one (see
    /// [`display_avatar_url`](Self::display_avatar_url) for a URL that always
    /// exists).
    ///
    /// The returned [`CdnUrl`] still takes a size and a format; format it for
    /// the URL text.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::cdn::ImageFormat;
    /// use rda_model::user::User;
    ///
    /// fn avatar(user: &User) -> String {
    ///     user.display_avatar_url()
    ///         .size(256)
    ///         .format(ImageFormat::Png)
    ///         .to_string()
    /// }
    /// ```
    pub fn avatar_url(&self) -> Option<CdnUrl> {
        let hash = self.avatar.as_ref()?;
        Some(CdnUrl::user_avatar(self.id, hash))
    }

    /// The URL of the default avatar Discord shows when the user has no avatar,
    /// chosen by the user's ID (or, on the legacy username system, by their
    /// discriminator).
    pub fn default_avatar_url(&self) -> CdnUrl {
        CdnUrl::default_user_avatar(default_avatar_index(self.id, &self.discriminator))
    }

    /// The URL of the avatar Discord displays for the user: their avatar if
    /// set, otherwise their default avatar.
    pub fn display_avatar_url(&self) -> CdnUrl {
        self.avatar_url()
            .unwrap_or_else(|| self.default_avatar_url())
    }

    /// The URL of the user's profile banner, or `None` if they have none.
    ///
    /// Discord sends the banner only when fetching a user directly, so `None`
    /// may also mean it is unknown.
    pub fn banner_url(&self) -> Option<CdnUrl> {
        let hash = self.banner.as_ref()?;
        Some(CdnUrl::user_banner(self.id, hash))
    }

    /// The URL of the user's avatar decoration, or `None` if they have none.
    pub fn avatar_decoration_url(&self) -> Option<CdnUrl> {
        let decoration = self.avatar_decoration_data.as_ref()?;
        Some(CdnUrl::avatar_decoration(&decoration.asset))
    }
}

impl UserPrimaryGuild {
    /// The URL of the guild tag badge the user displays, or `None` if the
    /// badge or its guild is missing.
    pub fn badge_url(&self) -> Option<CdnUrl> {
        let guild = self.identity_guild_id?;
        let hash = self.badge.as_ref()?;
        Some(CdnUrl::guild_tag_badge(guild, hash))
    }
}

impl User {
    /// The user's mention, `<@id>`: the same as
    /// [`UserId::mention`](crate::id::UserId::mention) on [`id`](Self::id).
    ///
    /// A mention in a message's text pings no one by default: messages sent
    /// by RDA allow no mentions unless their `mentions` setting says
    /// otherwise.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::user::User;
    ///
    /// fn greeting(user: &User) -> String {
    ///     format!("Welcome, {}!", user.mention())
    /// }
    /// # let _ = greeting;
    /// ```
    pub fn mention(&self) -> Mention {
        self.id.mention()
    }
}
