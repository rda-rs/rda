//! Discord CDN URLs: avatars, icons, banners, emojis, stickers and other images.
//!
//! Discord serves images from its CDN at URLs built from IDs and
//! [image hashes](crate::image_hash::ImageHash). [`CdnUrl`] builds those URLs:
//! pick the endpoint with a constructor such as [`CdnUrl::user_avatar`] (or a
//! convenience method on a model type, such as `User::avatar_url`), optionally
//! choose a [`size`](CdnUrl::size) and an [`ImageFormat`], and format the
//! builder with [`Display`](std::fmt::Display) to get the final URL.
//!
//! Each endpoint serves only some formats ([`CdnAsset::supported_formats`]);
//! the builder never produces a URL Discord would refuse. Images with an
//! animated version (a hash starting with `a_`) are requested animated by
//! default; [`CdnUrl::force_static`] asks for the still image instead.
//!
//! Attachment URLs are different: they are signed and expire. See
//! [`SignedUrl`] for reading their expiry time.
//!
//! # Examples
//!
//! ```
//! use rda_model::cdn::{CdnUrl, ImageFormat};
//! use rda_model::id::UserId;
//! use rda_model::image_hash::ImageHash;
//!
//! let user = UserId::new(80351110224678912).unwrap();
//! let hash = ImageHash::parse("a_1269e74af4df7417b13759eae50c83dc");
//!
//! // Animated hashes default to animated WebP.
//! let url = CdnUrl::user_avatar(user, &hash).size(256);
//! assert_eq!(
//!     url.to_string(),
//!     "https://cdn.discordapp.com/avatars/80351110224678912/\
//!      a_1269e74af4df7417b13759eae50c83dc.webp?size=256&animated=true"
//! );
//!
//! // A GIF, or the still image as PNG.
//! let gif = CdnUrl::user_avatar(user, &hash).format(ImageFormat::Gif);
//! assert!(gif.to_string().ends_with(".gif"));
//! let still = CdnUrl::user_avatar(user, &hash).force_static().format(ImageFormat::Png);
//! assert!(still.to_string().ends_with("a_1269e74af4df7417b13759eae50c83dc.png"));
//! ```

mod signed;

pub use signed::SignedUrl;

use std::fmt::{self, Write as _};

use crate::id::{
    ApplicationId, EmojiId, GenericId, GuildId, RoleId, ScheduledEventId, StickerId, TeamId, UserId,
};
use crate::image_hash::ImageHash;
use crate::str::Str;

/// The base URL of Discord's CDN, where every image endpoint lives.
// discord: developers/reference.mdx, "Image Formatting" (Image Base URL)
pub const CDN_BASE_URL: &str = "https://cdn.discordapp.com";

/// The base URL of Discord's media proxy, which serves GIF stickers.
// discord: developers/reference.mdx, "Image Formatting" (sticker GIFs use
// `https://media.discordapp.net/stickers/<sticker_id>.gif`)
pub const MEDIA_PROXY_BASE_URL: &str = "https://media.discordapp.net";

/// The URL of the file of a soundboard sound, in MP3 or Ogg format: to copy
/// it to another server, or to play it in a call. The ID is a guild's sound or
/// one of Discord's default sounds. A sound that was read has it as
/// `SoundboardSound::url`.
///
/// # Examples
///
/// ```
/// use rda_model::cdn::soundboard_sound_url;
/// use rda_model::id::SoundboardSoundId;
///
/// let url = soundboard_sound_url(SoundboardSoundId::new(1).unwrap());
/// assert_eq!(url, "https://cdn.discordapp.com/soundboard-sounds/1");
/// ```
// discord: developers/resources/soundboard.mdx, "Sound Files".
pub fn soundboard_sound_url(sound: crate::id::SoundboardSoundId) -> String {
    format!("{CDN_BASE_URL}/soundboard-sounds/{sound}")
}

/// The URL of `image`, a picture of an activity of `application`: an asset ID,
/// `mp:` and the path of a picture on the media proxy, or a platform and the
/// ID of a picture there. `None` for any other text, since a user can put
/// anything there.
// discord: developers/events/gateway-events.mdx, "Activity Asset Image" (the
// asset ID and `mp:`). The docs do not have the pictures of the platforms the
// client shows by itself; discord.js and discord.py build the same addresses.
pub(crate) fn activity_image(application: Option<ApplicationId>, image: &str) -> Option<String> {
    if let Some(path) = image.strip_prefix("mp:") {
        // Only what is fine in a path, and nothing that leaves it.
        let fine = |c: char| c.is_ascii_alphanumeric() || "-._~!$&'()*+,;=:@%/?".contains(c);
        let safe = !path.is_empty()
            && path.chars().all(fine)
            && path
                .split(['/', '?'])
                .all(|part| part != ".." && part != ".");
        return safe.then(|| format!("{MEDIA_PROXY_BASE_URL}/{}", path.trim_start_matches('/')));
    }
    if let Some((platform, id)) = image.split_once(':') {
        let fine = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_');
        if id.is_empty() || !id.bytes().all(fine) {
            return None;
        }
        return match platform {
            "spotify" => Some(format!("https://i.scdn.co/image/{id}")),
            "twitch" => Some(format!(
                "https://static-cdn.jtvnw.net/previews-ttv/live_user_{id}.png"
            )),
            "youtube" => Some(format!("https://i.ytimg.com/vi/{id}/hqdefault_live.jpg")),
            _ => None,
        };
    }
    let is_id = !image.is_empty() && image.bytes().all(|byte| byte.is_ascii_digit());
    let url = CdnUrl::application_asset(application.filter(|_| is_id)?, image);
    Some(url.to_string())
}

/// The smallest image size the CDN serves, in pixels.
// discord: developers/reference.mdx, "Image Formatting" (any power of two
// between 16 and 4096)
pub const MIN_IMAGE_SIZE: u16 = 16;

/// The largest image size the CDN serves, in pixels.
// discord: developers/reference.mdx, "Image Formatting"
pub const MAX_IMAGE_SIZE: u16 = 4096;

/// The application that owns the sticker pack banner assets.
// discord: developers/reference.mdx, "CDN Endpoints" (Sticker Pack Banner path)
const STICKER_PACK_APPLICATION: &str = "710982414301790216";

/// An image format the CDN can serve, chosen by the URL's file extension.
///
/// Which formats an endpoint serves depends on the asset; see
/// [`CdnAsset::supported_formats`].
// discord: developers/reference.mdx, "Image Formats"
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ImageFormat {
    /// PNG (`.png`). Served by every image endpoint.
    Png,
    /// JPEG (`.jpg`).
    Jpeg,
    /// WebP (`.webp`), animated when the image is animated. The default for
    /// endpoints that serve it.
    Webp,
    /// GIF (`.gif`). Only for animated images, and for GIF stickers.
    Gif,
    /// AVIF (`.avif`), animated when the image is animated.
    Avif,
    /// Lottie (`.json`), the vector animation format of some stickers.
    Lottie,
}

impl ImageFormat {
    /// The file extension the CDN uses for this format, without the dot.
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
            Self::Gif => "gif",
            Self::Avif => "avif",
            Self::Lottie => "json",
        }
    }

    /// The format's common name, such as `"WebP"`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Webp => "WebP",
            Self::Gif => "GIF",
            Self::Avif => "AVIF",
            Self::Lottie => "Lottie",
        }
    }
}

/// Writes the format's common name, such as `WebP`.
impl fmt::Display for ImageFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

use ImageFormat::{Avif, Gif, Jpeg, Lottie, Png, Webp};

// discord: developers/reference.mdx, "CDN Endpoints" (Supports column)
const ANIMATABLE: &[ImageFormat] = &[Png, Jpeg, Webp, Avif, Gif];
const STILL: &[ImageFormat] = &[Png, Jpeg, Webp, Avif];
const PNG_ONLY: &[ImageFormat] = &[Png];
const STICKER: &[ImageFormat] = &[Png, Lottie, Gif];

/// The kind of image a [`CdnUrl`] points to: one row of Discord's CDN
/// endpoint table.
///
/// The asset decides the URL path, the formats the CDN serves for it and
/// whether the `size` parameter has an effect.
// discord: developers/reference.mdx, "CDN Endpoints"
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CdnAsset {
    /// A custom emoji (`emojis/{emoji_id}`).
    CustomEmoji,
    /// A guild's icon (`icons/{guild_id}/{hash}`).
    GuildIcon,
    /// A guild's invite splash (`splashes/{guild_id}/{hash}`).
    GuildSplash,
    /// A guild's discovery splash (`discovery-splashes/{guild_id}/{hash}`).
    GuildDiscoverySplash,
    /// A guild's banner (`banners/{guild_id}/{hash}`).
    GuildBanner,
    /// A user's profile banner (`banners/{user_id}/{hash}`).
    UserBanner,
    /// One of the default avatars of users without one (`embed/avatars/{index}`).
    DefaultUserAvatar,
    /// A user's avatar (`avatars/{user_id}/{hash}`).
    UserAvatar,
    /// A member's per-guild avatar (`guilds/{guild_id}/users/{user_id}/avatars/{hash}`).
    GuildMemberAvatar,
    /// A member's per-guild banner (`guilds/{guild_id}/users/{user_id}/banners/{hash}`).
    GuildMemberBanner,
    /// An avatar decoration (`avatar-decoration-presets/{asset}`).
    AvatarDecoration,
    /// An application's icon (`app-icons/{application_id}/{hash}`).
    ApplicationIcon,
    /// An application's cover image (`app-icons/{application_id}/{hash}`).
    ApplicationCover,
    /// An application asset, such as a rich presence image
    /// (`app-assets/{application_id}/{asset_id}`).
    ApplicationAsset,
    /// An achievement icon
    /// (`app-assets/{application_id}/achievements/{achievement_id}/icons/{hash}`).
    AchievementIcon,
    /// A store page asset (`app-assets/{application_id}/store/{asset_id}`).
    StorePageAsset,
    /// A sticker pack banner (`app-assets/710982414301790216/store/{asset_id}`).
    StickerPackBanner,
    /// A developer team's icon (`team-icons/{team_id}/{hash}`).
    TeamIcon,
    /// A sticker (`stickers/{sticker_id}`).
    Sticker,
    /// A role's icon (`role-icons/{role_id}/{hash}`).
    RoleIcon,
    /// A scheduled event's cover image (`guild-events/{event_id}/{hash}`).
    ScheduledEventCover,
    /// A guild tag badge (`guild-tag-badges/{guild_id}/{hash}`).
    GuildTagBadge,
}

impl CdnAsset {
    /// The formats the CDN serves for this asset.
    ///
    /// [`ImageFormat::Gif`] in the list means GIF is available for
    /// animated images of this asset (and, for stickers, for GIF stickers);
    /// a still image is never served as GIF by the builder.
    pub const fn supported_formats(self) -> &'static [ImageFormat] {
        match self {
            Self::CustomEmoji
            | Self::GuildIcon
            | Self::GuildBanner
            | Self::UserBanner
            | Self::UserAvatar
            | Self::GuildMemberAvatar
            | Self::GuildMemberBanner => ANIMATABLE,
            Self::DefaultUserAvatar => PNG_ONLY,
            Self::Sticker => STICKER,
            Self::AvatarDecoration
            | Self::GuildSplash
            | Self::GuildDiscoverySplash
            | Self::ApplicationIcon
            | Self::ApplicationCover
            | Self::ApplicationAsset
            | Self::AchievementIcon
            | Self::StorePageAsset
            | Self::StickerPackBanner
            | Self::TeamIcon
            | Self::RoleIcon
            | Self::ScheduledEventCover
            | Self::GuildTagBadge => STILL,
        }
    }

    /// Whether the CDN serves this asset in `format` at all.
    pub fn supports(self, format: ImageFormat) -> bool {
        self.supported_formats().contains(&format)
    }

    /// Whether the `size` query parameter has an effect. Default avatars and
    /// stickers come in one fixed size, so the builder leaves it out for them.
    pub const fn supports_size(self) -> bool {
        // discord: developers/reference.mdx, "CDN Endpoints" (footnote: Default
        // User Avatar and Sticker ignore the size parameter)
        !matches!(self, Self::DefaultUserAvatar | Self::Sticker)
    }

    /// Whether this asset can have an animated version (its endpoint serves GIF
    /// and animated hashes start with `a_`).
    const fn can_animate(self) -> bool {
        !matches!(self, Self::Sticker) && self.supported_formats().len() == ANIMATABLE.len()
    }

    /// A human-readable name, such as `"user avatar"`, for error messages.
    pub const fn name(self) -> &'static str {
        match self {
            Self::CustomEmoji => "custom emoji",
            Self::GuildIcon => "guild icon",
            Self::GuildSplash => "guild splash",
            Self::GuildDiscoverySplash => "guild discovery splash",
            Self::GuildBanner => "guild banner",
            Self::UserBanner => "user banner",
            Self::DefaultUserAvatar => "default user avatar",
            Self::UserAvatar => "user avatar",
            Self::GuildMemberAvatar => "guild member avatar",
            Self::GuildMemberBanner => "guild member banner",
            Self::AvatarDecoration => "avatar decoration",
            Self::ApplicationIcon => "application icon",
            Self::ApplicationCover => "application cover",
            Self::ApplicationAsset => "application asset",
            Self::AchievementIcon => "achievement icon",
            Self::StorePageAsset => "store page asset",
            Self::StickerPackBanner => "sticker pack banner",
            Self::TeamIcon => "team icon",
            Self::Sticker => "sticker",
            Self::RoleIcon => "role icon",
            Self::ScheduledEventCover => "scheduled event cover",
            Self::GuildTagBadge => "guild tag badge",
        }
    }
}

/// The error returned by the strict builder methods [`CdnUrl::try_format`] and
/// [`CdnUrl::try_size`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CdnError {
    /// The CDN does not serve this asset in the requested format, or the format
    /// is GIF and the image has no animated version.
    #[non_exhaustive]
    UnsupportedFormat {
        /// The asset the URL points to.
        asset: CdnAsset,
        /// The rejected format.
        format: ImageFormat,
    },
    /// The size is not a power of two between 16 and 4096.
    #[non_exhaustive]
    InvalidSize {
        /// The rejected size.
        size: u16,
    },
}

impl fmt::Display for CdnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedFormat { asset, format } if asset.supports(*format) => write!(
                f,
                "this {} has no animated version, so it is not available as {format}; \
                 use PNG, JPEG, WebP or AVIF",
                asset.name()
            ),
            Self::UnsupportedFormat { asset, format } => {
                write!(
                    f,
                    "the CDN does not serve a {} as {format}; use ",
                    asset.name()
                )?;
                for (index, supported) in asset.supported_formats().iter().enumerate() {
                    if index > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{supported}")?;
                }
                Ok(())
            }
            Self::InvalidSize { size } => write!(
                f,
                "invalid CDN image size {size}: use a power of two between \
                 {MIN_IMAGE_SIZE} and {MAX_IMAGE_SIZE}"
            ),
        }
    }
}

impl std::error::Error for CdnError {}

/// The index of the default avatar Discord shows for a user without an avatar,
/// `0..=5`.
///
/// Users on the new username system have the discriminator `"0"`; their index
/// comes from their ID. Users still on the legacy system use their
/// four-digit discriminator. An empty or unreadable discriminator counts as the
/// new system.
///
/// # Examples
///
/// ```
/// use rda_model::cdn::default_avatar_index;
/// use rda_model::id::UserId;
///
/// let user = UserId::new(80351110224678912).unwrap();
/// assert_eq!(default_avatar_index(user, "0"), ((80351110224678912u64 >> 22) % 6) as u8);
/// assert_eq!(default_avatar_index(user, "1337"), 2);
/// ```
pub fn default_avatar_index(user: UserId, discriminator: &str) -> u8 {
    // discord: developers/reference.mdx, "CDN Endpoints" (footnote: new system
    // `(user_id >> 22) % 6`, legacy system `discriminator % 5`)
    match discriminator.parse::<u16>() {
        Ok(legacy) if legacy != 0 => (legacy % 5) as u8,
        _ => ((user.get() >> 22) % 6) as u8,
    }
}

/// A URL of an image on Discord's CDN, with the format and size still open.
///
/// Create one with a constructor for the endpoint (or a convenience method on
/// a model type), adjust it with [`format`](Self::format),
/// [`size`](Self::size) and [`force_static`](Self::force_static), then format
/// it with [`Display`](fmt::Display) (or call `to_string()`) for the URL.
///
/// # Defaults
///
/// - **Format:** WebP for endpoints that serve it, otherwise PNG. Stickers keep
///   the format they were created with, and avatar decorations, which are
///   animated as PNG, come as PNG unless another format is set.
/// - **Animation:** an image with an animated version (a hash starting with
///   `a_`, or an animated emoji) is requested animated: WebP and AVIF get the
///   `animated=true` parameter, GIF is animated by nature.
/// - **Size:** none, so Discord picks the image's natural size.
///
/// # Invalid choices
///
/// [`format`](Self::format) and [`size`](Self::size) never fail, so they can be
/// chained: an unsupported format is ignored (the previous or default format
/// stays) and a size is rounded up to the next power of two and clamped to
/// 16..=4096. Use [`try_format`](Self::try_format) and
/// [`try_size`](Self::try_size) to get an error instead.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CdnUrl {
    asset: CdnAsset,
    /// The path below the base URL, without the extension, already escaped.
    path: String,
    /// Whether the image has an animated version.
    animated: bool,
    format: Option<ImageFormat>,
    size: Option<u16>,
    force_static: bool,
}

impl CdnUrl {
    /// Starts a URL for `asset` whose path is built from `segments`.
    fn build(asset: CdnAsset, animated: bool, segments: &[&dyn fmt::Display]) -> Self {
        let mut path = String::new();
        for (index, segment) in segments.iter().enumerate() {
            if index > 0 {
                path.push('/');
            }
            push_escaped(&mut path, *segment);
        }
        Self {
            asset,
            path,
            animated: animated && asset.can_animate(),
            format: None,
            size: None,
            force_static: false,
        }
    }

    /// Starts a URL for an image identified by a hash; `a_` hashes are animated.
    fn hashed(asset: CdnAsset, hash: &ImageHash, segments: &[&dyn fmt::Display]) -> Self {
        Self::build(asset, hash.is_animated(), segments)
    }

    /// A custom emoji. `animated` is the emoji's `animated` field.
    ///
    /// Discord recommends WebP for emojis, which is the default here.
    // discord: developers/reference.mdx, "CDN Endpoints" (Custom Emoji, WebP
    // recommended)
    pub fn custom_emoji(emoji: EmojiId, animated: bool) -> Self {
        Self::build(CdnAsset::CustomEmoji, animated, &[&"emojis", &emoji])
    }

    /// A guild's icon.
    pub fn guild_icon(guild: GuildId, hash: &ImageHash) -> Self {
        Self::hashed(CdnAsset::GuildIcon, hash, &[&"icons", &guild, hash])
    }

    /// A guild's invite splash image.
    pub fn guild_splash(guild: GuildId, hash: &ImageHash) -> Self {
        Self::hashed(CdnAsset::GuildSplash, hash, &[&"splashes", &guild, hash])
    }

    /// A guild's discovery splash image.
    pub fn guild_discovery_splash(guild: GuildId, hash: &ImageHash) -> Self {
        let segments: [&dyn fmt::Display; 3] = [&"discovery-splashes", &guild, hash];
        Self::hashed(CdnAsset::GuildDiscoverySplash, hash, &segments)
    }

    /// A guild's banner.
    pub fn guild_banner(guild: GuildId, hash: &ImageHash) -> Self {
        Self::hashed(CdnAsset::GuildBanner, hash, &[&"banners", &guild, hash])
    }

    /// A user's profile banner.
    pub fn user_banner(user: UserId, hash: &ImageHash) -> Self {
        Self::hashed(CdnAsset::UserBanner, hash, &[&"banners", &user, hash])
    }

    /// The default avatar with the given index, for users without an avatar.
    /// Compute the index with [`default_avatar_index`]; Discord has six
    /// (`0..=5`). Always PNG, and always one size.
    pub fn default_user_avatar(index: u8) -> Self {
        Self::build(
            CdnAsset::DefaultUserAvatar,
            false,
            &[&"embed", &"avatars", &index],
        )
    }

    /// A user's avatar.
    pub fn user_avatar(user: UserId, hash: &ImageHash) -> Self {
        Self::hashed(CdnAsset::UserAvatar, hash, &[&"avatars", &user, hash])
    }

    /// A member's guild-specific avatar.
    pub fn guild_member_avatar(guild: GuildId, user: UserId, hash: &ImageHash) -> Self {
        let segments: [&dyn fmt::Display; 6] =
            [&"guilds", &guild, &"users", &user, &"avatars", hash];
        Self::hashed(CdnAsset::GuildMemberAvatar, hash, &segments)
    }

    /// A member's guild-specific banner.
    pub fn guild_member_banner(guild: GuildId, user: UserId, hash: &ImageHash) -> Self {
        let segments: [&dyn fmt::Display; 6] =
            [&"guilds", &guild, &"users", &user, &"banners", hash];
        Self::hashed(CdnAsset::GuildMemberBanner, hash, &segments)
    }

    /// An avatar decoration, from the `asset` of the user's avatar decoration
    /// data. PNG by default, which is animated when the decoration is;
    /// [`format`](Self::format) also takes JPEG, WebP and AVIF.
    pub fn avatar_decoration(asset: &ImageHash) -> Self {
        Self::build(
            CdnAsset::AvatarDecoration,
            false,
            &[&"avatar-decoration-presets", &asset],
        )
    }

    /// An application's icon.
    pub fn application_icon(application: ApplicationId, hash: &ImageHash) -> Self {
        Self::hashed(
            CdnAsset::ApplicationIcon,
            hash,
            &[&"app-icons", &application, hash],
        )
    }

    /// An application's cover image (its `cover_image` hash).
    pub fn application_cover(application: ApplicationId, hash: &ImageHash) -> Self {
        Self::hashed(
            CdnAsset::ApplicationCover,
            hash,
            &[&"app-icons", &application, hash],
        )
    }

    /// An application asset, such as the large or small image of a rich
    /// presence activity. `asset` is the asset ID; characters that are not safe
    /// in a URL path are percent-encoded.
    ///
    /// An activity can also show a picture from elsewhere, which is not here:
    /// `Activity::large_image_url` has the URL of either.
    pub fn application_asset(application: ApplicationId, asset: &str) -> Self {
        Self::build(
            CdnAsset::ApplicationAsset,
            false,
            &[&"app-assets", &application, &asset],
        )
    }

    /// An achievement icon.
    pub fn achievement_icon(
        application: ApplicationId,
        achievement: GenericId,
        hash: &ImageHash,
    ) -> Self {
        let segments: [&dyn fmt::Display; 6] = [
            &"app-assets",
            &application,
            &"achievements",
            &achievement,
            &"icons",
            hash,
        ];
        Self::hashed(CdnAsset::AchievementIcon, hash, &segments)
    }

    /// A store page asset.
    pub fn store_page_asset(application: ApplicationId, asset: GenericId) -> Self {
        let segments: [&dyn fmt::Display; 4] = [&"app-assets", &application, &"store", &asset];
        Self::build(CdnAsset::StorePageAsset, false, &segments)
    }

    /// A sticker pack's banner, from the pack's `banner_asset_id`.
    pub fn sticker_pack_banner(asset: GenericId) -> Self {
        let segments: [&dyn fmt::Display; 4] =
            [&"app-assets", &STICKER_PACK_APPLICATION, &"store", &asset];
        Self::build(CdnAsset::StickerPackBanner, false, &segments)
    }

    /// A developer team's icon.
    pub fn team_icon(team: TeamId, hash: &ImageHash) -> Self {
        Self::hashed(CdnAsset::TeamIcon, hash, &[&"team-icons", &team, hash])
    }

    /// A sticker in the given format: [`ImageFormat::Png`] for PNG and APNG
    /// stickers, [`ImageFormat::Lottie`] for Lottie stickers and
    /// [`ImageFormat::Gif`] for GIF stickers (a format the CDN does not
    /// serve stickers in becomes PNG). GIF stickers are served by the media
    /// proxy (`media.discordapp.net`), not the CDN. Stickers come in one size.
    // discord: developers/reference.mdx, "CDN Endpoints" (Sticker footnote and
    // the sticker GIF note)
    pub fn sticker(sticker: StickerId, format: ImageFormat) -> Self {
        Self::build(CdnAsset::Sticker, false, &[&"stickers", &sticker]).format(format)
    }

    /// A role's icon.
    pub fn role_icon(role: RoleId, hash: &ImageHash) -> Self {
        Self::hashed(CdnAsset::RoleIcon, hash, &[&"role-icons", &role, hash])
    }

    /// A scheduled event's cover image (its `image` hash).
    pub fn scheduled_event_cover(event: ScheduledEventId, hash: &ImageHash) -> Self {
        Self::hashed(
            CdnAsset::ScheduledEventCover,
            hash,
            &[&"guild-events", &event, hash],
        )
    }

    /// The badge of a guild tag, from a user's primary guild.
    pub fn guild_tag_badge(guild: GuildId, hash: &ImageHash) -> Self {
        Self::hashed(
            CdnAsset::GuildTagBadge,
            hash,
            &[&"guild-tag-badges", &guild, hash],
        )
    }

    /// The kind of image this URL points to.
    pub const fn asset(&self) -> CdnAsset {
        self.asset
    }

    /// Whether the image has an animated version (and the endpoint can serve
    /// it). [`force_static`](Self::force_static) does not change this.
    pub const fn is_animated(&self) -> bool {
        self.animated
    }

    /// Whether [`format`](Self::format) would accept `format` for this image.
    pub fn accepts(&self, format: ImageFormat) -> bool {
        self.asset.supports(format)
            && (format != Gif || self.animated || self.asset == CdnAsset::Sticker)
    }

    /// Chooses the image format. A format this image is not available in (see
    /// [`accepts`](Self::accepts)) is ignored and the previous choice stays.
    #[must_use]
    pub fn format(mut self, format: ImageFormat) -> Self {
        if self.accepts(format) {
            self.format = Some(format);
        }
        self
    }

    /// Chooses the image format, or fails if this image is not available in it.
    ///
    /// # Errors
    ///
    /// Returns [`CdnError::UnsupportedFormat`] when the endpoint does not serve
    /// `format`, or `format` is GIF and the image has no animated version.
    pub fn try_format(self, format: ImageFormat) -> Result<Self, CdnError> {
        if self.accepts(format) {
            Ok(self.format(format))
        } else {
            Err(CdnError::UnsupportedFormat {
                asset: self.asset,
                format,
            })
        }
    }

    /// Chooses the image size in pixels. A value that is not a power of two
    /// is rounded up to the next one, then clamped to 16..=4096; so `100`
    /// becomes `128` and `10000` becomes `4096`. Default avatars and stickers
    /// come in one size and leave the parameter out.
    #[must_use]
    pub fn size(mut self, size: u16) -> Self {
        let rounded = size
            .clamp(MIN_IMAGE_SIZE, MAX_IMAGE_SIZE)
            .next_power_of_two();
        self.size = Some(rounded);
        self
    }

    /// Chooses the image size in pixels, or fails if it is not valid.
    ///
    /// # Errors
    ///
    /// Returns [`CdnError::InvalidSize`] unless `size` is a power of two between
    /// 16 and 4096.
    pub fn try_size(mut self, size: u16) -> Result<Self, CdnError> {
        if size.is_power_of_two() && (MIN_IMAGE_SIZE..=MAX_IMAGE_SIZE).contains(&size) {
            self.size = Some(size);
            Ok(self)
        } else {
            Err(CdnError::InvalidSize { size })
        }
    }

    /// Requests the still image even if the image is animated: WebP and AVIF
    /// lose the `animated=true` parameter and a chosen GIF falls back to the
    /// default still format.
    #[must_use]
    pub fn force_static(self) -> Self {
        self.force_static_if(true)
    }

    /// Requests the still image like [`force_static`](Self::force_static)
    /// if `condition` is true and the animation (when the image has one)
    /// if it is false. Use it for a setting such as reduced motion.
    #[must_use]
    pub fn force_static_if(mut self, condition: bool) -> Self {
        self.force_static = condition;
        self
    }

    /// The format the URL will use, after defaults and fallbacks.
    pub fn image_format(&self) -> ImageFormat {
        match self.format {
            Some(Gif) if self.force_static && self.asset != CdnAsset::Sticker => {
                self.default_format()
            }
            Some(format) => format,
            None => self.default_format(),
        }
    }

    fn default_format(&self) -> ImageFormat {
        match self.asset {
            // An animated decoration is an animated PNG; the other formats
            // are there on request.
            CdnAsset::AvatarDecoration => Png,
            asset if asset.supports(Webp) => Webp,
            _ => Png,
        }
    }

    /// The size the URL will request, if any.
    pub fn image_size(&self) -> Option<u16> {
        self.size.filter(|_| self.asset.supports_size())
    }
}

/// Writes the complete URL.
impl fmt::Display for CdnUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let format = self.image_format();
        let base = if self.asset == CdnAsset::Sticker && format == Gif {
            MEDIA_PROXY_BASE_URL
        } else {
            CDN_BASE_URL
        };
        write!(f, "{base}/{}.{}", self.path, format.extension())?;
        let mut separator = '?';
        if let Some(size) = self.image_size() {
            write!(f, "{separator}size={size}")?;
            separator = '&';
        }
        // discord: developers/reference.mdx, "CDN Endpoints" (animated WebP and
        // AVIF need the `animated=true` parameter)
        if self.animated && !self.force_static && matches!(format, Webp | Avif) {
            write!(f, "{separator}animated=true")?;
        }
        Ok(())
    }
}

/// The complete URL as text, so a [`CdnUrl`] can go wherever a URL is
/// taken as `impl Into<Str>`, such as an embed's thumbnail or author icon,
/// without `.to_string()`.
///
/// # Examples
///
/// ```
/// use rda_model::cdn::CdnUrl;
/// use rda_model::str::Str;
///
/// let url: Str = CdnUrl::default_user_avatar(0).into();
/// assert_eq!(url.as_str(), "https://cdn.discordapp.com/embed/avatars/0.png");
/// ```
impl From<CdnUrl> for Str {
    fn from(url: CdnUrl) -> Self {
        Self::from(url.to_string())
    }
}

/// The complete URL as text; see the conversion of an owned [`CdnUrl`].
impl From<&CdnUrl> for Str {
    fn from(url: &CdnUrl) -> Self {
        Self::from(url.to_string())
    }
}

/// Appends `segment` to `path`, percent-encoding everything except ASCII letters,
/// digits, `-`, `_` and `~`. IDs and standard hashes never need escaping; the
/// escaping keeps caller-provided asset keys from changing the path (`/`, `..`)
/// or adding query parameters.
fn push_escaped(path: &mut String, segment: &dyn fmt::Display) {
    let text = segment.to_string();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'~') {
            path.push(char::from(byte));
        } else {
            // Writing to a String cannot fail.
            let _ = write!(path, "%{byte:02X}");
        }
    }
}

#[cfg(test)]
mod tests;
