//! Applications: applications (bots and OAuth2 apps), their teams, role-connection metadata and event webhooks.
//!
//! The types here are generated from Discord's OpenAPI schema.

pub use crate::generated::application::*;

use crate::cdn::CdnUrl;

impl Application {
    /// The URL of the application's icon, or `None` if it has none.
    pub fn icon_url(&self) -> Option<CdnUrl> {
        let hash = self.icon.as_ref()?;
        Some(CdnUrl::application_icon(self.id, hash))
    }

    /// The URL of the application's cover image (shown on its store and
    /// directory pages), or `None` if it has none.
    pub fn cover_url(&self) -> Option<CdnUrl> {
        let hash = self.cover_image.as_ref()?;
        Some(CdnUrl::application_cover(self.id, hash))
    }
}

impl ApplicationIdentity {
    /// The kind of account, [`provider_type`](Self::provider_type), as a type:
    /// [`None`](ApplicationIdentityProviderAuthType::None) for an identity
    /// that only holds game data.
    pub fn provider(&self) -> ApplicationIdentityProviderAuthType {
        ApplicationIdentityProviderAuthType::from_value(&self.provider_type)
    }
}

impl Team {
    /// The URL of the team's icon, or `None` if it has none.
    pub fn icon_url(&self) -> Option<CdnUrl> {
        let hash = self.icon.as_ref()?;
        Some(CdnUrl::team_icon(self.id, hash))
    }
}
