//! Invites: invites to guilds and group DMs.
//!
//! The types here are generated from Discord's OpenAPI schema.

pub use crate::generated::invite::*;

crate::flags::all_application_flags!(InviteApplication);

use crate::cdn::CdnUrl;
use crate::timestamp::Timestamp;
use crate::user::User;

impl Invite {
    /// The code of the invite: the last part of its link; `None` only for an
    /// invite of a kind this version of RDA does not know without a readable
    /// `code`.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::invite::Invite;
    ///
    /// let invite: Invite = serde_json::from_str(r#"{"type": 2, "code": "abc"}"#).unwrap();
    /// assert_eq!(invite.code(), Some("abc"));
    /// ```
    pub fn code(&self) -> Option<&str> {
        match self {
            Self::Friend(invite) => Some(&invite.code),
            Self::GroupDm(invite) => Some(&invite.code),
            Self::Guild(invite) => Some(&invite.code),
            Self::Unknown { raw, .. } => raw.get("code")?.as_str(),
        }
    }

    /// The link of the invite, `https://discord.gg/<code>`, for a message or
    /// a page; `None` when there is no [`code`](Self::code).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::invite::Invite;
    ///
    /// let invite: Invite = serde_json::from_str(r#"{"type": 2, "code": "abc"}"#).unwrap();
    /// assert_eq!(invite.url().as_deref(), Some("https://discord.gg/abc"));
    /// ```
    pub fn url(&self) -> Option<String> {
        self.code().map(crate::format::invite_link)
    }

    /// What the invite leads to: a guild, a group DM or a friendship.
    pub fn kind(&self) -> InviteType {
        match self {
            Self::Friend(invite) => invite.kind,
            Self::GroupDm(invite) => invite.kind,
            Self::Guild(invite) => invite.kind,
            Self::Unknown { kind, .. } => *kind,
        }
    }

    /// The guild the invite leads to; `None` for the other kinds.
    pub fn guild(&self) -> Option<&InviteGuild> {
        match self {
            Self::Guild(invite) => Some(&invite.guild),
            _ => None,
        }
    }

    /// The channel the invite leads to, if it leads to one.
    pub fn channel(&self) -> Option<&InviteChannel> {
        match self {
            Self::Friend(invite) => invite.channel.as_ref(),
            Self::GroupDm(invite) => invite.channel.as_ref(),
            Self::Guild(invite) => invite.channel.as_ref(),
            Self::Unknown { .. } => None,
        }
    }

    /// Who made the invite, if Discord says it.
    pub fn inviter(&self) -> Option<&User> {
        match self {
            Self::Friend(invite) => invite.inviter.as_ref(),
            Self::GroupDm(invite) => invite.inviter.as_ref(),
            Self::Guild(invite) => invite.inviter.as_ref(),
            Self::Unknown { .. } => None,
        }
    }

    /// When the invite stops working; `None` when it never does, or Discord
    /// does not say.
    pub fn expires_at(&self) -> Option<Timestamp> {
        match self {
            Self::Friend(invite) => invite.expires_at,
            Self::GroupDm(invite) => invite.expires_at,
            Self::Guild(invite) => invite.expires_at,
            Self::Unknown { raw, .. } => raw.get("expires_at")?.to_typed().ok(),
        }
    }
}

impl GuildInvite {
    /// The link of the invite, `https://discord.gg/<code>`.
    pub fn url(&self) -> String {
        crate::format::invite_link(&self.code)
    }
}

impl InviteGuild {
    /// The URL of the guild's icon, or `None` if it has none.
    pub fn icon_url(&self) -> Option<CdnUrl> {
        let hash = self.icon.as_ref()?;
        Some(CdnUrl::guild_icon(self.id, hash))
    }

    /// The URL of the image behind the guild's invites, or `None` if it has
    /// none.
    pub fn splash_url(&self) -> Option<CdnUrl> {
        let hash = self.splash.as_ref()?;
        Some(CdnUrl::guild_splash(self.id, hash))
    }

    /// The URL of the guild's banner, or `None` if it has none.
    pub fn banner_url(&self) -> Option<CdnUrl> {
        let hash = self.banner.as_ref()?;
        Some(CdnUrl::guild_banner(self.id, hash))
    }
}

impl InviteApplication {
    /// The URL of the application's icon, or `None` if it has none.
    pub fn icon_url(&self) -> Option<CdnUrl> {
        let hash = self.icon.as_ref()?;
        Some(CdnUrl::application_icon(self.id, hash))
    }

    /// The URL of the application's cover image, or `None` if it has none.
    pub fn cover_url(&self) -> Option<CdnUrl> {
        let hash = self.cover_image.as_ref()?;
        Some(CdnUrl::application_cover(self.id, hash))
    }
}
