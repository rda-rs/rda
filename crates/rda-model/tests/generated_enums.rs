//! Behaviour of the generated enums, checked on a few representative types.

use rda_model::channel::ChannelType;
use rda_model::guild::GuildFeature;
use rda_model::user::Locale;

#[test]
fn integer_enums_match_discord_values() {
    // discord: developers/resources/channel.mdx, "Channel Types"
    assert_eq!(ChannelType::GuildText.value(), 0);
    assert_eq!(ChannelType::Dm.value(), 1);
    assert_eq!(ChannelType::GuildForum.value(), 15);
    // Missing from the OpenAPI schema; added through overrides.toml.
    assert_eq!(ChannelType::GuildMedia.value(), 16);
    assert_eq!(ChannelType::from_value(13), ChannelType::GuildStageVoice);
}

#[test]
fn unknown_integers_round_trip() {
    let kind: ChannelType = serde_json::from_str("99").unwrap();
    assert!(matches!(kind, ChannelType::Unknown(value) if *value.get() == 99));
    assert_eq!(serde_json::to_string(&kind).unwrap(), "99");
    assert_eq!(
        serde_json::to_string(&ChannelType::GuildVoice).unwrap(),
        "2"
    );
    assert!(serde_json::from_str::<ChannelType>("\"0\"").is_err());
}

#[test]
fn string_enums_and_unknown_strings() {
    let feature: GuildFeature = serde_json::from_str("\"COMMUNITY\"").unwrap();
    assert_eq!(feature, GuildFeature::Community);
    let new: GuildFeature = serde_json::from_str("\"SOMETHING_NEW\"").unwrap();
    assert_eq!(new.value(), "SOMETHING_NEW");
    assert_eq!(serde_json::to_string(&new).unwrap(), "\"SOMETHING_NEW\"");
    assert_eq!(Locale::from_value("en-US"), Locale::EnUs);
}

#[test]
fn extra_string_variants_round_trip() {
    use rda_model::application::OAuth2Scope;
    // discord: developers/topics/oauth2.mdx, "OAuth2 Scopes". Missing from the
    // OpenAPI schema; added through overrides.toml.
    let scope: OAuth2Scope = serde_json::from_str("\"identify.premium\"").unwrap();
    assert_eq!(scope, OAuth2Scope::IdentifyPremium);
    assert_eq!(OAuth2Scope::IdentifyPremium.value(), "identify.premium");
    assert_eq!(
        serde_json::to_string(&OAuth2Scope::IdentifyPremium).unwrap(),
        "\"identify.premium\""
    );
}

#[test]
fn integer_enums_tell_the_name_discord_uses() {
    use rda_model::audit_log::AuditLogActionType;
    assert_eq!(ChannelType::GuildText.name(), Some("GUILD_TEXT"));
    assert_eq!(ChannelType::GuildMedia.name(), Some("GUILD_MEDIA"));
    assert_eq!(
        AuditLogActionType::from_value(22).name(),
        Some("MEMBER_BAN_ADD")
    );
    assert_eq!(ChannelType::from_value(99).name(), None);
}

#[test]
fn every_documented_entitlement_type_is_named() {
    use rda_model::monetization::EntitlementType;
    // discord: developers/resources/entitlement.mdx, "Entitlement Types"
    let names = [
        "PURCHASE",
        "PREMIUM_SUBSCRIPTION",
        "DEVELOPER_GIFT",
        "TEST_MODE_PURCHASE",
        "FREE_PURCHASE",
        "USER_GIFT",
        "PREMIUM_PURCHASE",
        "APPLICATION_SUBSCRIPTION",
    ];
    for (value, name) in (1..).zip(names) {
        assert_eq!(EntitlementType::from_value(value).name(), Some(name));
    }
}

#[test]
fn fields_with_plain_values_can_be_read_as_types() {
    use rda_model::application::{ApplicationIdentity, ApplicationIdentityProviderAuthType};
    use rda_model::gateway::{
        Activity, PresenceStatus, StatusDisplayType, VoiceChannelEffectAnimationType,
        VoiceChannelEffectSend,
    };
    use rda_model::guild::WidgetMember;
    use rda_model::message::{EmbedType, MessageEmbed};

    let embed = |json: &str| -> MessageEmbed { serde_json::from_str(json).unwrap() };
    let kind = |json: &str| embed(json).embed_type();
    assert_eq!(kind(r#"{"type": "gifv"}"#), Some(EmbedType::Gifv));
    assert_eq!(
        kind(r#"{"type": "poll_result"}"#),
        Some(EmbedType::PollResult)
    );
    assert_eq!(kind("{}"), None);
    assert!(matches!(
        kind(r#"{"type": "hologram"}"#),
        Some(EmbedType::Unknown(value)) if value.get() == "hologram"
    ));

    let activity: Activity = serde_json::from_str(
        r#"{"name": "a", "type": 2, "created_at": 1, "status_display_type": 1}"#,
    )
    .unwrap();
    assert_eq!(activity.status_display(), Some(StatusDisplayType::State));
    let effect: VoiceChannelEffectSend = serde_json::from_str(
        r#"{"channel_id": "1", "guild_id": "2", "user_id": "3", "animation_type": 0}"#,
    )
    .unwrap();
    assert_eq!(
        effect.animation(),
        Some(VoiceChannelEffectAnimationType::Premium)
    );
    let member: WidgetMember = serde_json::from_str(
        r#"{"id": "0", "username": "a", "discriminator": "0000", "avatar": null,
            "status": "dnd", "avatar_url": "https://example.com/a.png"}"#,
    )
    .unwrap();
    assert_eq!(member.presence_status(), PresenceStatus::Dnd);
    let identity: ApplicationIdentity = serde_json::from_str(
        r#"{"user_id": "1", "provider_type": "NONE", "provider_issued_user_id": "a"}"#,
    )
    .unwrap();
    assert_eq!(
        identity.provider(),
        ApplicationIdentityProviderAuthType::None
    );
}

#[test]
fn every_locale_has_a_language_name() {
    assert_eq!(Locale::PtBr.language_name(), Some("Portuguese, Brazilian"));
    assert_eq!(Locale::from_value("xx").language_name(), None);
}
