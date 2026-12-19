//! Users: users, their profiles and connected accounts, and locales.
//!
//! The types here are generated from Discord's OpenAPI schema.

pub use crate::generated::user::*;

use crate::cdn::{CdnUrl, default_avatar_index};
use crate::format::{Mention, Mentionable};

impl User {
    /// Whether the user is a bot (an application's bot user). Discord
    /// leaves the `bot` flag out for people, so `false` also stands for
    /// "not sent".
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::user::User;
    ///
    /// let user: User = serde_json::from_str(
    ///     r#"{"id": "80351110224678912", "username": "nelly", "discriminator": "0",
    ///         "global_name": null, "avatar": null, "bot": true}"#,
    /// )
    /// .unwrap();
    /// assert!(user.is_bot());
    /// ```
    // discord: developers/resources/user.mdx, "User Structure" (`bot?`).
    pub fn is_bot(&self) -> bool {
        self.bot == Some(true)
    }

    /// The name Discord shows for the user outside a server: their
    /// display name (`global_name`) if they set one, otherwise their
    /// username. In a server, a member's nickname comes first (the
    /// members of `rda` have a `display_name` that takes it into account).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::user::User;
    ///
    /// let user: User = serde_json::from_str(
    ///     r#"{"id": "80351110224678912", "username": "nelly", "discriminator": "0",
    ///         "global_name": "Nelly", "avatar": null}"#,
    /// )
    /// .unwrap();
    /// assert_eq!(user.display_name(), "Nelly");
    /// ```
    // discord: developers/resources/user.mdx, "User Structure"
    // (`global_name`: the user's display name, if it is set).
    pub fn display_name(&self) -> &str {
        self.global_name.as_deref().unwrap_or(&self.username)
    }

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

impl Mentionable for User {
    fn to_mention(&self) -> Mention {
        self.mention()
    }
}
