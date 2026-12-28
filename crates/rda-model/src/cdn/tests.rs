use rda_base::time::Wall;

use crate::timestamp::Timestamp;

use super::*;

const STATIC: &str = "1269e74af4df7417b13759eae50c83dc";
const ANIMATED: &str = "a_1269e74af4df7417b13759eae50c83dc";

fn hash(text: &str) -> ImageHash {
    ImageHash::parse(text)
}

fn user() -> UserId {
    UserId::new(80351110224678912).unwrap()
}

fn guild() -> GuildId {
    GuildId::new(41771983423143937).unwrap()
}

fn app() -> ApplicationId {
    ApplicationId::new(172150183260323840).unwrap()
}

fn id<M>(value: u64) -> crate::id::Id<M> {
    crate::id::Id::new(value).unwrap()
}

#[test]
fn every_endpoint_path() {
    let s = hash(STATIC);
    let cdn = |path: &str| format!("{CDN_BASE_URL}/{path}");
    let cases = [
        (CdnUrl::custom_emoji(id(5), false), cdn("emojis/5.webp")),
        (
            CdnUrl::guild_icon(guild(), &s),
            cdn(&format!("icons/{}/{STATIC}.webp", guild())),
        ),
        (
            CdnUrl::guild_splash(guild(), &s),
            cdn(&format!("splashes/{}/{STATIC}.webp", guild())),
        ),
        (
            CdnUrl::guild_discovery_splash(guild(), &s),
            cdn(&format!("discovery-splashes/{}/{STATIC}.webp", guild())),
        ),
        (
            CdnUrl::guild_banner(guild(), &s),
            cdn(&format!("banners/{}/{STATIC}.webp", guild())),
        ),
        (
            CdnUrl::user_banner(user(), &s),
            cdn(&format!("banners/{}/{STATIC}.webp", user())),
        ),
        (CdnUrl::default_user_avatar(3), cdn("embed/avatars/3.png")),
        (
            CdnUrl::user_avatar(user(), &s),
            cdn(&format!("avatars/{}/{STATIC}.webp", user())),
        ),
        (
            CdnUrl::guild_member_avatar(guild(), user(), &s),
            cdn(&format!(
                "guilds/{}/users/{}/avatars/{STATIC}.webp",
                guild(),
                user()
            )),
        ),
        (
            CdnUrl::guild_member_banner(guild(), user(), &s),
            cdn(&format!(
                "guilds/{}/users/{}/banners/{STATIC}.webp",
                guild(),
                user()
            )),
        ),
        (
            CdnUrl::avatar_decoration(&s),
            cdn(&format!("avatar-decoration-presets/{STATIC}.png")),
        ),
        (
            CdnUrl::application_icon(app(), &s),
            cdn(&format!("app-icons/{}/{STATIC}.webp", app())),
        ),
        (
            CdnUrl::application_cover(app(), &s),
            cdn(&format!("app-icons/{}/{STATIC}.webp", app())),
        ),
        (
            CdnUrl::application_asset(app(), "383226320970055681"),
            cdn(&format!("app-assets/{}/383226320970055681.webp", app())),
        ),
        (
            CdnUrl::achievement_icon(app(), id(7), &s),
            cdn(&format!(
                "app-assets/{}/achievements/7/icons/{STATIC}.webp",
                app()
            )),
        ),
        (
            CdnUrl::store_page_asset(app(), id(9)),
            cdn(&format!("app-assets/{}/store/9.webp", app())),
        ),
        (
            CdnUrl::sticker_pack_banner(id(761773777976819732)),
            cdn("app-assets/710982414301790216/store/761773777976819732.webp"),
        ),
        (
            CdnUrl::team_icon(id(11), &s),
            cdn(&format!("team-icons/11/{STATIC}.webp")),
        ),
        (
            CdnUrl::sticker(id(13), ImageFormat::Png),
            cdn("stickers/13.png"),
        ),
        (
            CdnUrl::role_icon(id(17), &s),
            cdn(&format!("role-icons/17/{STATIC}.webp")),
        ),
        (
            CdnUrl::scheduled_event_cover(id(19), &s),
            cdn(&format!("guild-events/19/{STATIC}.webp")),
        ),
        (
            CdnUrl::guild_tag_badge(guild(), &s),
            cdn(&format!("guild-tag-badges/{}/{STATIC}.webp", guild())),
        ),
    ];
    for (url, expected) in cases {
        assert_eq!(url.to_string(), expected, "{:?}", url.asset());
        assert!(
            url.asset().supports(url.image_format()),
            "{:?}",
            url.asset()
        );
    }
}

#[test]
fn animated_hashes_default_to_animated_webp() {
    let url = CdnUrl::guild_icon(guild(), &hash(ANIMATED));
    assert!(url.is_animated());
    assert_eq!(
        url.to_string(),
        format!(
            "{CDN_BASE_URL}/icons/{}/{ANIMATED}.webp?animated=true",
            guild()
        )
    );
    let avif = url.clone().format(ImageFormat::Avif).size(64);
    assert!(avif.to_string().ends_with(".avif?size=64&animated=true"));
    let gif = url.clone().format(ImageFormat::Gif);
    assert!(gif.to_string().ends_with(&format!("{ANIMATED}.gif")));
    let emoji = CdnUrl::custom_emoji(id(5), true);
    assert_eq!(
        emoji.to_string(),
        format!("{CDN_BASE_URL}/emojis/5.webp?animated=true")
    );
}

#[test]
fn force_static_with_a_condition_matches_the_plain_setter() {
    let url = || CdnUrl::user_avatar(user(), &hash(ANIMATED));
    assert_eq!(url().force_static_if(true), url().force_static());
    assert_eq!(url().force_static().force_static_if(false), url());
}

#[test]
fn force_static_drops_animation() {
    let url = CdnUrl::user_avatar(user(), &hash(ANIMATED)).force_static();
    assert!(url.is_animated());
    assert!(url.to_string().ends_with(&format!("{ANIMATED}.webp")));
    let gif = CdnUrl::user_avatar(user(), &hash(ANIMATED))
        .format(ImageFormat::Gif)
        .force_static();
    assert_eq!(gif.image_format(), ImageFormat::Webp);
    assert!(!gif.to_string().contains("animated"));
}

#[test]
fn animated_prefix_is_ignored_where_the_endpoint_cannot_animate() {
    let url = CdnUrl::role_icon(id(17), &hash(ANIMATED));
    assert!(!url.is_animated());
    assert!(!url.to_string().contains("animated"));
    assert!(!url.accepts(ImageFormat::Gif));
}

#[test]
fn unsupported_formats_are_ignored_or_rejected() {
    let still = CdnUrl::user_avatar(user(), &hash(STATIC));
    // GIF needs an animated version.
    assert_eq!(
        still.clone().format(ImageFormat::Gif).image_format(),
        ImageFormat::Webp
    );
    let error = still.clone().try_format(ImageFormat::Gif).unwrap_err();
    assert!(error.to_string().contains("no animated version"), "{error}");
    // Lottie is for stickers only; the previous choice stays.
    let jpeg = still.format(ImageFormat::Jpeg).format(ImageFormat::Lottie);
    assert_eq!(jpeg.image_format(), ImageFormat::Jpeg);
    assert!(jpeg.to_string().ends_with(".jpg"));

    let splash = CdnUrl::guild_splash(guild(), &hash(STATIC));
    let error = splash.try_format(ImageFormat::Gif).unwrap_err();
    assert_eq!(
        error,
        CdnError::UnsupportedFormat {
            asset: CdnAsset::GuildSplash,
            format: ImageFormat::Gif
        }
    );
    assert_eq!(
        error.to_string(),
        "the CDN does not serve a guild splash as GIF; use PNG, JPEG, WebP, AVIF"
    );
    let png_only = CdnUrl::default_user_avatar(0);
    assert!(png_only.clone().try_format(ImageFormat::Webp).is_err());
    assert_eq!(
        png_only.format(ImageFormat::Webp).image_format(),
        ImageFormat::Png
    );
}

#[test]
fn sizes_round_up_clamp_or_fail() {
    let url = || CdnUrl::user_avatar(user(), &hash(STATIC));
    for (input, expected) in [
        (0, 16),
        (1, 16),
        (16, 16),
        (100, 128),
        (256, 256),
        (4096, 4096),
        (5000, 4096),
        (u16::MAX, 4096),
    ] {
        assert_eq!(url().size(input).image_size(), Some(expected), "{input}");
    }
    assert!(url().size(100).to_string().ends_with(".webp?size=128"));
    for valid in [16, 32, 64, 128, 256, 512, 1024, 2048, 4096] {
        assert_eq!(url().try_size(valid).unwrap().image_size(), Some(valid));
    }
    for invalid in [0, 8, 100, 8192] {
        let error = url().try_size(invalid).unwrap_err();
        assert_eq!(error, CdnError::InvalidSize { size: invalid });
        assert!(error.to_string().contains("power of two"));
    }
}

#[test]
fn fixed_size_assets_leave_size_out() {
    assert_eq!(
        CdnUrl::default_user_avatar(1).size(512).to_string(),
        format!("{CDN_BASE_URL}/embed/avatars/1.png")
    );
    assert_eq!(
        CdnUrl::sticker(id(13), ImageFormat::Png)
            .size(512)
            .image_size(),
        None
    );
}

#[test]
fn sticker_formats_and_hosts() {
    assert_eq!(
        CdnUrl::sticker(id(13), ImageFormat::Gif).to_string(),
        format!("{MEDIA_PROXY_BASE_URL}/stickers/13.gif")
    );
    assert_eq!(
        CdnUrl::sticker(id(13), ImageFormat::Lottie).to_string(),
        format!("{CDN_BASE_URL}/stickers/13.json")
    );
    assert_eq!(
        CdnUrl::sticker(id(13), ImageFormat::Webp).image_format(),
        ImageFormat::Png
    );
    let gif = CdnUrl::sticker(id(13), ImageFormat::Gif).force_static();
    assert_eq!(gif.image_format(), ImageFormat::Gif);
}

#[test]
fn caller_provided_keys_are_escaped() {
    let url = CdnUrl::application_asset(app(), "../x?size=1&y");
    assert_eq!(
        url.to_string(),
        format!(
            "{CDN_BASE_URL}/app-assets/{}/%2E%2E%2Fx%3Fsize%3D1%26y.webp",
            app()
        )
    );
    let unusual = CdnUrl::user_avatar(user(), &hash("a b"));
    assert!(unusual.to_string().contains("/a%20b.webp"));
}

#[test]
fn default_avatar_math() {
    let id = user();
    let new_system = ((id.get() >> 22) % 6) as u8;
    assert_eq!(default_avatar_index(id, "0"), new_system);
    assert_eq!(default_avatar_index(id, ""), new_system);
    assert_eq!(default_avatar_index(id, "abcd"), new_system);
    assert_eq!(default_avatar_index(id, "0001"), 1);
    assert_eq!(default_avatar_index(id, "1337"), 2);
    assert_eq!(default_avatar_index(id, "9999"), 4);
    for value in [1u64, 1 << 22, 5 << 22, u64::MAX] {
        assert!(default_avatar_index(UserId::new(value).unwrap(), "0") < 6);
    }
}

#[test]
fn every_asset_has_a_format_table() {
    for asset in [
        CdnAsset::CustomEmoji,
        CdnAsset::DefaultUserAvatar,
        CdnAsset::Sticker,
        CdnAsset::TeamIcon,
    ] {
        assert!(asset.supports(ImageFormat::Png), "{asset:?}");
        assert!(!asset.name().is_empty());
    }
    assert!(!CdnAsset::UserAvatar.supports(ImageFormat::Lottie));
    assert_eq!(ImageFormat::Jpeg.extension(), "jpg");
    assert_eq!(ImageFormat::Lottie.extension(), "json");
    assert_eq!(ImageFormat::Webp.to_string(), "WebP");
}

// discord: developers/reference.mdx, "Example Attachment CDN URL"
const SIGNED: &str = "https://cdn.discordapp.com/attachments/1012345678900020080/1234567891233211234/my_image.png?ex=65d903de&is=65c68ede&hm=2481f30dd67f503f54d020ae3b5533b9987fae4e55f2b4e3926e08a3fa3ee24f&";

#[test]
fn signed_url_parsing() {
    let signed = SignedUrl::parse(SIGNED).unwrap();
    assert_eq!(signed.expires_at().as_unix_millis(), 0x65d9_03de * 1000);
    assert_eq!(
        signed.issued_at().map(Timestamp::as_unix_millis),
        Some(0x65c6_8ede * 1000)
    );
    assert_eq!(
        signed.signature(),
        Some("2481f30dd67f503f54d020ae3b5533b9987fae4e55f2b4e3926e08a3fa3ee24f")
    );
    assert_eq!(signed.url(), SIGNED);
    assert_eq!(
        signed.unsigned_url(),
        "https://cdn.discordapp.com/attachments/1012345678900020080/1234567891233211234/my_image.png"
    );
}

#[test]
fn signed_url_expiry() {
    let signed = SignedUrl::parse(SIGNED).unwrap();
    let expiry = signed.expires_at().as_unix_millis();
    assert!(!signed.is_expired(Wall::from_unix_millis(expiry - 1)));
    assert!(signed.is_expired(Wall::from_unix_millis(expiry)));
    assert!(signed.is_expired(Wall::from_unix_millis(expiry + 1)));
}

#[test]
fn signed_url_edge_cases() {
    for unsigned in [
        "https://cdn.discordapp.com/embed/avatars/0.png",
        "https://cdn.discordapp.com/a.png?is=65c68ede",
        "https://cdn.discordapp.com/a.png?ex=",
        "https://cdn.discordapp.com/a.png?ex=+65d903de",
        "https://cdn.discordapp.com/a.png?ex=xyz",
        "https://cdn.discordapp.com/a.png?ex=ffffffffffffffff",
        "https://cdn.discordapp.com/a.png#?ex=65d903de",
    ] {
        assert_eq!(SignedUrl::parse(unsigned), None, "{unsigned}");
    }
    let partial = SignedUrl::parse("https://x/a.png?size=64&ex=10&ex=20&is=zz#frag").unwrap();
    assert_eq!(partial.expires_at().as_unix_millis(), 16_000);
    assert_eq!(partial.issued_at(), None);
    assert_eq!(partial.signature(), None);
    assert_eq!(partial.unsigned_url(), "https://x/a.png");
}

#[test]
fn a_picture_of_an_activity_is_an_address_only_when_it_is_known() {
    let application = ApplicationId::new(7);
    for (image, url) in [
        ("42", "https://cdn.discordapp.com/app-assets/7/42.webp"),
        (
            "mp:external/abc/https/example.com/a.png",
            "https://media.discordapp.net/external/abc/https/example.com/a.png",
        ),
        ("spotify:ab67", "https://i.scdn.co/image/ab67"),
        (
            "twitch:some_name",
            "https://static-cdn.jtvnw.net/previews-ttv/live_user_some_name.png",
        ),
        (
            "youtube:a-B_9",
            "https://i.ytimg.com/vi/a-B_9/hqdefault_live.jpg",
        ),
    ] {
        assert_eq!(
            activity_image(application, image).as_deref(),
            Some(url),
            "{image}"
        );
    }
    for image in [
        "",
        "cover",
        "mp:",
        "mp:../avatars/1",
        "mp:a b",
        "spotify:",
        "spotify:../a",
        "youtube:a/b",
        "other:42",
        "https://example.com/a.png",
    ] {
        assert_eq!(activity_image(application, image), None, "{image}");
    }
    assert_eq!(activity_image(None, "42"), None);
}
