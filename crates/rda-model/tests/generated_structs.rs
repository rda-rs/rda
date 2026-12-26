//! Parsing of generated response structs, against payload shapes from
//! Discord's docs (developers/resources/user.mdx and guild.mdx).

use rda_model::guild::GuildRole;
use rda_model::id::UserId;
use rda_model::permissions::Permissions;
use rda_model::user::{User, UserAvatarDecoration};

const USER: &str = r#"{
    "id": "123456789012345678",
    "username": "example",
    "global_name": null,
    "discriminator": "0",
    "avatar": "a_0123456789abcdef0123456789abcdef",
    "flags": 64,
    "public_flags": 64,
    "accent_color": 16711680,
    "avatar_decoration_data": {
        "sku_id": "223456789012345678",
        "asset": "a_fedcba9876543210fedcba9876543210"
    },
    "some_future_field": {"nested": [1, 2, 3]}
}"#;

#[test]
fn user_parses_with_typed_fields() {
    let user: User = serde_json::from_str(USER).unwrap();
    assert_eq!(user.id, UserId::new(123_456_789_012_345_678).unwrap());
    assert_eq!(&*user.username, "example");
    assert_eq!(user.global_name, None);
    assert!(user.avatar.as_ref().is_some_and(|hash| hash.is_animated()));
    assert_eq!(
        user.accent_color,
        Some(rda_model::color::Color::new(16_711_680))
    );
    assert_eq!(user.bot, None);
    let decoration = user.avatar_decoration_data.unwrap();
    assert_eq!(
        decoration.sku_id.map(|id| id.get()),
        Some(223_456_789_012_345_678)
    );
}

#[test]
fn missing_required_field_is_named() {
    // Types outside the tolerant list are strict.
    let error = serde_json::from_str::<UserAvatarDecoration>(r#"{"sku_id": "1"}"#).unwrap_err();
    assert!(
        error.to_string().contains("missing field `asset`"),
        "{error}"
    );
}

#[test]
fn wrong_shape_is_an_error() {
    assert!(serde_json::from_str::<User>("[]").is_err());
    assert!(serde_json::from_str::<User>(r#"{"id": true}"#).is_err());
}

#[test]
fn role_permissions_parse_from_a_string() {
    let role: GuildRole = serde_json::from_str(
        r#"{
            "id": "41771983423143936",
            "name": "WE DEM BOYZZ!!!!!!",
            "description": null,
            "color": 3447003,
            "colors": {"primary_color": 3447003, "secondary_color": null, "tertiary_color": null},
            "hoist": true,
            "icon": null,
            "unicode_emoji": null,
            "position": 1,
            "permissions": "66321471",
            "managed": false,
            "mentionable": false,
            "flags": 0
        }"#,
    )
    .unwrap();
    assert_eq!(role.id.get(), 41_771_983_423_143_936);
    assert!(role.permissions.contains(Permissions::ADMINISTRATOR));
}

#[test]
fn debug_output_hides_the_secrets_of_an_activity() {
    let secrets = r#"{"join": "j-secret", "match": "m-secret", "spectate": "s-secret"}"#;
    let secrets: rda_model::gateway::ActivitySecrets = serde_json::from_str(secrets).unwrap();
    let shown = format!("{secrets:?}");
    assert!(!shown.contains("-secret"), "{shown}");
}

#[test]
fn debug_output_hides_webhook_credentials() {
    // discord: discord-api-docs developers/resources/webhook.mdx (example
    // incoming webhook; token and URL replaced with test values).
    let webhook: rda_model::webhook::GuildIncomingWebhook = serde_json::from_str(
        r#"{"type": 1, "id": "223704706495545344", "name": "test webhook",
            "channel_id": "199737254929760256", "guild_id": "199737254929760256",
            "application_id": null, "avatar": null,
            "token": "secret-webhook-token",
            "url": "https://discord.com/api/webhooks/223704706495545344/secret-webhook-token"}"#,
    )
    .unwrap();
    let shown = format!("{webhook:?}");
    assert!(!shown.contains("secret-webhook-token"), "{shown}");
    assert!(shown.contains("token: Some(<redacted>)"), "{shown}");
    assert!(shown.contains("223704706495545344"), "{shown}");
}
