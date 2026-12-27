//! The CDN convenience methods on model types, on payloads in the shapes
//! Discord's docs show.

use rda_base::time::Wall;
use rda_model::cdn::ImageFormat;
use rda_model::guild::{Emoji, GuildRole, Sticker};
use rda_model::message::Attachment;
use rda_model::user::User;

fn parse<T: serde_core::de::DeserializeOwned>(json: &str) -> T {
    serde_json::from_str(json).unwrap_or_else(|e| panic!("{e}: {json}"))
}

#[test]
fn attachment_signed_url() {
    // discord: developers/reference.mdx, "Example Attachment CDN URL"
    let attachment: Attachment = parse(
        r#"{"id": "1234567891233211234", "filename": "my_image.png", "size": 1024,
            "url": "https://cdn.discordapp.com/attachments/1012345678900020080/1234567891233211234/my_image.png?ex=65d903de&is=65c68ede&hm=2481f30d&",
            "proxy_url": "https://media.discordapp.net/attachments/1012345678900020080/1234567891233211234/my_image.png"}"#,
    );
    let signed = attachment.signed_url().unwrap();
    assert_eq!(
        signed.expires_at().to_wall(),
        Wall::from_unix_millis(0x65d9_03de * 1000)
    );
    assert!(signed.is_expired(Wall::from_unix_millis(0x65d9_03de * 1000)));
    assert!(!signed.is_expired(Wall::from_unix_millis(0x65c6_8ede * 1000)));
}

const HASH: &str = "1269e74af4df7417b13759eae50c83dc";
const ANIMATED: &str = "a_1269e74af4df7417b13759eae50c83dc";

fn user_json(avatar: &str, discriminator: &str) -> String {
    format!(
        r#"{{"id": "80351110224678912", "username": "nelly", "discriminator": "{discriminator}",
            "global_name": null, "avatar": {avatar}, "flags": 64, "public_flags": 64,
            "banner": "{ANIMATED}",
            "avatar_decoration_data": {{"asset": "{HASH}", "sku_id": "1144058844004233369"}},
            "primary_guild": {{"identity_guild_id": "41771983423143937", "identity_enabled": true,
                               "tag": "TAG", "badge": "{HASH}"}}}}"#
    )
}

#[test]
fn user_urls() {
    let user: User = parse(&user_json(&format!("\"{ANIMATED}\""), "0"));
    assert_eq!(
        user.avatar_url().unwrap().size(256).to_string(),
        format!(
            "https://cdn.discordapp.com/avatars/80351110224678912/{ANIMATED}.webp?size=256&animated=true"
        )
    );
    assert_eq!(user.display_avatar_url(), user.avatar_url().unwrap());
    let index = (80351110224678912u64 >> 22) % 6;
    assert_eq!(
        user.default_avatar_url().to_string(),
        format!("https://cdn.discordapp.com/embed/avatars/{index}.png")
    );
    assert_eq!(
        user.banner_url()
            .unwrap()
            .format(ImageFormat::Gif)
            .to_string(),
        format!("https://cdn.discordapp.com/banners/80351110224678912/{ANIMATED}.gif")
    );
    assert_eq!(
        user.avatar_decoration_url().unwrap().to_string(),
        format!("https://cdn.discordapp.com/avatar-decoration-presets/{HASH}.png")
    );
    assert_eq!(
        user.avatar_decoration_url()
            .unwrap()
            .format(ImageFormat::Avif)
            .to_string(),
        format!("https://cdn.discordapp.com/avatar-decoration-presets/{HASH}.avif")
    );
    assert_eq!(
        user.primary_guild
            .as_ref()
            .unwrap()
            .badge_url()
            .unwrap()
            .to_string(),
        format!("https://cdn.discordapp.com/guild-tag-badges/41771983423143937/{HASH}.webp")
    );

    let legacy: User = parse(&user_json("null", "1337"));
    assert_eq!(legacy.avatar_url(), None);
    assert_eq!(
        legacy.display_avatar_url().to_string(),
        "https://cdn.discordapp.com/embed/avatars/2.png"
    );
}

#[test]
fn emoji_and_role_urls() {
    let emoji: Emoji = parse(
        r#"{"id": "41771983429993937", "name": "LUL", "roles": [], "require_colons": true,
            "managed": false, "animated": true, "available": true}"#,
    );
    assert_eq!(
        emoji.url().to_string(),
        "https://cdn.discordapp.com/emojis/41771983429993937.webp?animated=true"
    );
    assert_eq!(
        emoji.url().force_static().size(48).to_string(),
        "https://cdn.discordapp.com/emojis/41771983429993937.webp?size=64"
    );
    let role: GuildRole = parse(&format!(
        r#"{{"id": "41771983423143936", "name": "WE DEM BOYZZ!!!!!!", "color": 3447003,
            "colors": {{"primary_color": 3447003, "secondary_color": null, "tertiary_color": null}},
            "hoist": true, "icon": "{HASH}", "unicode_emoji": null, "position": 1,
            "permissions": "66321471", "managed": false, "mentionable": false, "flags": 0}}"#
    ));
    assert_eq!(
        role.icon_url().unwrap().to_string(),
        format!("https://cdn.discordapp.com/role-icons/41771983423143936/{HASH}.webp")
    );
}

#[test]
fn sticker_urls_follow_the_format_type() {
    let sticker = |format_type: u8| -> Sticker {
        parse(&format!(
            r#"{{"id": "749054660769218631", "name": "Wave", "tags": "wave", "type": 2,
                "format_type": {format_type}, "description": null, "available": true,
                "guild_id": "41771983423143937"}}"#
        ))
    };
    let url = |format_type| sticker(format_type).url().unwrap().to_string();
    assert_eq!(
        url(1),
        "https://cdn.discordapp.com/stickers/749054660769218631.png"
    );
    assert_eq!(
        url(2),
        "https://cdn.discordapp.com/stickers/749054660769218631.png"
    );
    assert_eq!(
        url(3),
        "https://cdn.discordapp.com/stickers/749054660769218631.json"
    );
    assert_eq!(
        url(4),
        "https://media.discordapp.net/stickers/749054660769218631.gif"
    );
}
