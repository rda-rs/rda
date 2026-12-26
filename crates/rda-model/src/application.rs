//! Applications: applications (bots and OAuth2 apps), their teams, role-connection metadata and event webhooks.
//!
//! The types here are generated from Discord's OpenAPI schema.

pub use crate::generated::application::*;

use crate::cdn::CdnUrl;

crate::flags::all_application_flags!(Application, PrivateApplication, MessageApplication);

/// Sorted by the number, like the keys of an application's
/// [`integration_types_config`](Application::integration_types_config).
impl Ord for ApplicationIntegrationType {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.value().cmp(&other.value())
    }
}

impl PartialOrd for ApplicationIntegrationType {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// The image links of an application, for each type that Discord sends one as.
macro_rules! application_images {
    ($($application:ident),*) => {$(
        impl $application {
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
    )*};
}

application_images!(Application, PrivateApplication, MessageApplication);

impl Team {
    /// The URL of the team's icon, or `None` if it has none.
    pub fn icon_url(&self) -> Option<CdnUrl> {
        let hash = self.icon.as_ref()?;
        Some(CdnUrl::team_icon(self.id, hash))
    }
}
