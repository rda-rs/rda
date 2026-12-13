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
