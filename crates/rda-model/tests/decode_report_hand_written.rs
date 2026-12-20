//! The model types written by hand (not generated from Discord's schema)
//! count what their parsers tolerate in the same report as the generated
//! ones.

use rda_model::decode::{DecodeReport, Degradation};
use rda_model::gateway::{ActivityButton, DispatchEvent, EventKind, RateLimitMetadata};
use rda_model::json::FromJson;
use rda_model::monetization::{Sku, SkuKind};
use rda_model::oauth::TokenResponse;

fn missing(type_name: &'static str, field: &'static str) -> Degradation {
    Degradation::MissingField { type_name, field }
}

#[test]
fn a_sku_without_its_documented_fields_is_kept_and_counted() {
    // discord: developers/resources/sku.mdx, "SKU Object": `name`, `slug`
    // and `flags` are on every SKU.
    let json = br#"{"id": "5", "type": 3, "application_id": "7"}"#;
    let mut report = DecodeReport::new();
    let sku = Sku::from_json_reported(json, &mut report).unwrap();
    assert_eq!((&*sku.name, &*sku.slug, sku.flags.bits()), ("", "", 0));
    assert_eq!(report.count(missing("Sku", "name")), 1);
    assert_eq!(report.count(missing("Sku", "slug")), 1);
    assert_eq!(report.count(missing("Sku", "flags")), 1);
    assert_eq!(report.total(), 3);

    // The plain entry point reads it the same way.
    let plain = Sku::from_json(&mut json.to_vec()).unwrap();
    assert_eq!(plain, sku);
}

#[test]
fn a_list_of_skus_counts_each_element_and_unknown_kinds() {
    let json = br#"[{"id": "1", "type": 99, "application_id": "7", "name": "a",
        "slug": "a", "flags": 4},
        {"id": "2", "type": 2, "application_id": "7", "slug": "b", "flags": 4}]"#;
    let mut report = DecodeReport::new();
    let skus = Vec::<Sku>::from_json_reported(json, &mut report).unwrap();
    assert_eq!(skus.len(), 2);
    assert_eq!(skus[0].kind.value(), 99);
    assert_eq!(skus[1].kind, SkuKind::Durable);
    let unknown = Degradation::UnknownValue {
        type_name: "SkuKind",
    };
    assert_eq!(report.count(unknown), 1);
    assert_eq!(report.count(missing("Sku", "name")), 1);
    assert_eq!(report.total(), 2, "{report:?}");
}

#[test]
fn a_bad_sku_still_fails_its_list_and_reports_nothing() {
    // SKU lists are strict: an element without an ID fails the response
    // as before, and a failed parse adds nothing to the report.
    let json = br#"[{"id": "1", "type": 2, "application_id": "7", "name": "a"},
        {"type": 2, "application_id": "7"}]"#;
    let mut report = DecodeReport::new();
    let error = Vec::<Sku>::from_json_reported(json, &mut report).unwrap_err();
    assert_eq!(error.target(), "Vec<Sku>");
    assert!(error.message().contains("id"), "{error}");
    assert!(report.is_empty(), "{report:?}");
    assert!(Vec::<Sku>::from_json(&mut json.to_vec()).is_err());
}

#[test]
fn a_token_response_without_scope_is_kept_and_counted() {
    // discord: developers/topics/oauth2.mdx, "Access Token Response":
    // `scope` is documented on every response.
    let json = br#"{"access_token": "a", "token_type": "Bearer", "expires_in": 604800}"#;
    let mut report = DecodeReport::new();
    let token = TokenResponse::from_json_reported(json, &mut report).unwrap();
    assert_eq!(&*token.scope, "");
    assert_eq!(report.count(missing("TokenResponse", "scope")), 1);
    assert_eq!(report.total(), 1);

    // A response with every field reports nothing; one without the access
    // token still fails.
    let mut report = DecodeReport::new();
    let json = br#"{"access_token": "a", "token_type": "Bearer", "expires_in": 1,
        "scope": "identify"}"#;
    TokenResponse::from_json_reported(json, &mut report).unwrap();
    assert!(report.is_empty(), "{report:?}");
    let json = br#"{"token_type": "Bearer", "expires_in": 1, "scope": ""}"#;
    assert!(TokenResponse::from_json_reported(json, &mut report).is_err());
    assert!(report.is_empty(), "{report:?}");
}

#[test]
fn an_activity_button_of_an_unknown_shape_is_counted() {
    // discord: developers/events/gateway-events.mdx, "Activity Buttons".
    let json = br#"{"user": {"id": "80351110224678912"},
        "activities": [{"name": "Game", "type": 0, "created_at": 1700000000000,
            "buttons": ["Join", {"label": "Watch", "url": "https://example.com/"}, 7]}]}"#;
    let mut report = DecodeReport::new();
    let event =
        DispatchEvent::from_json_reported(EventKind::PresenceUpdate, json, &mut report).unwrap();
    let DispatchEvent::PresenceUpdate(presence) = event else {
        panic!("expected a presence");
    };
    let buttons = presence.activities.as_deref().unwrap()[0]
        .buttons
        .clone()
        .unwrap();
    assert!(matches!(buttons[2], ActivityButton::Unknown(_)));
    let unknown = Degradation::UnknownVariant {
        type_name: "ActivityButton",
    };
    assert_eq!(report.count(unknown), 1, "{report:?}");
}

#[test]
fn rate_limit_metadata_of_an_unknown_shape_is_counted() {
    // discord: developers/events/gateway-events.mdx, "Rate Limited".
    let unknown = Degradation::UnknownVariant {
        type_name: "RateLimitMetadata",
    };
    let json = br#"{"opcode": 31, "retry_after": 1.5, "meta": {"channel_ids": ["2"]}}"#;
    let mut report = DecodeReport::new();
    let event =
        DispatchEvent::from_json_reported(EventKind::RateLimited, json, &mut report).unwrap();
    let DispatchEvent::RateLimited(limited) = event else {
        panic!("expected a rate limit");
    };
    assert!(matches!(limited.meta, RateLimitMetadata::Unknown(_)));
    assert_eq!(report.count(unknown), 1, "{report:?}");

    // The documented shape counts nothing.
    let json = br#"{"opcode": 8, "retry_after": 1.5,
        "meta": {"guild_id": "613425648685547541", "nonce": "a1"}}"#;
    let mut report = DecodeReport::new();
    DispatchEvent::from_json_reported(EventKind::RateLimited, json, &mut report).unwrap();
    assert_eq!(report.count(unknown), 0, "{report:?}");
}

mod interactions {
    use rda_model::decode::{DecodeReport, Degradation};
    use rda_model::interaction::{
        InteractionData, InteractionDetails, InteractionType, ModalComponent, Parsed, ResolvedData,
    };
    use rda_model::raw::RawValue;

    use super::missing;

    fn raw(json: &str) -> RawValue {
        serde_json::from_str(json).unwrap()
    }

    fn dropped(type_name: &'static str) -> Degradation {
        Degradation::DroppedElement { type_name }
    }

    /// Parses `json` every way (plain, reported, and reported in place),
    /// checks they agree on the value and the report, and returns the
    /// reported parse with its report.
    fn parse(kind: InteractionType, json: &str) -> (InteractionData, DecodeReport) {
        let mut report = DecodeReport::new();
        let reported = InteractionData::parse_reported(kind, Some(raw(json)), &mut report);
        assert_eq!(InteractionData::parse(kind, Some(raw(json))), reported);
        let mut in_place = DecodeReport::new();
        let borrowed = InteractionData::parse_borrowed(kind, Some(&raw(json)), &mut in_place);
        assert_eq!(borrowed, reported);
        assert_eq!(in_place, report);
        (reported, report)
    }

    #[test]
    fn command_data_counts_missing_fields_and_unreadable_options() {
        // discord: developers/interactions/receiving-and-responding.mdx,
        // "Application Command Data Structure": `name` is always sent.
        let (data, report) = parse(
            InteractionType::ApplicationCommand,
            r#"{"id": "1", "type": 1, "options": [
                {"name": "member", "type": 6, "value": "53908232506183680"},
                {"type": 3, "value": "no name"}],
              "resolved": {"users": {"53908232506183680": {"id": "53908232506183680",
                  "username": "mason"}}}}"#,
        );
        let command = data.as_command().unwrap();
        assert_eq!(command.name, "");
        assert!(command.options[1].is_unparsed());
        assert_eq!(command.unparsed_fields(), 2);
        assert_eq!(report.count(missing("CommandData", "name")), 1);
        assert_eq!(report.count(dropped("CommandDataOption")), 1);
        // The resolved user lacks `discriminator`: counted by the user's
        // own parser, which reads it as empty.
        assert_eq!(report.count(missing("User", "discriminator")), 1);
        assert_eq!(report.total(), 3, "{report:?}");
    }

    #[test]
    fn a_matching_command_reports_nothing() {
        let (data, report) = parse(
            InteractionType::ApplicationCommand,
            r#"{"id": "1", "name": "info", "type": 1,
                "options": [{"name": "page", "type": 4, "value": 2}]}"#,
        );
        assert_eq!(data.unparsed_fields(), 0);
        assert!(report.is_empty(), "{report:?}");
    }

    #[test]
    fn component_data_counts_bad_values_and_unknown_component_types() {
        let (data, report) = parse(
            InteractionType::MessageComponent,
            r#"{"custom_id": "pick", "component_type": 99, "values": ["a", 7, "b"]}"#,
        );
        let component = data.as_component().unwrap();
        assert_eq!(component.values, ["a", "b"]);
        assert_eq!(report.count(missing("ComponentData", "values")), 1);
        let unknown = Degradation::UnknownValue {
            type_name: "MessageComponentType",
        };
        assert_eq!(report.count(unknown), 1);
        assert_eq!(report.total(), 2, "{report:?}");
    }

    #[test]
    fn modal_data_counts_unreadable_and_unknown_components() {
        let (data, report) = parse(
            InteractionType::ModalSubmit,
            r#"{"custom_id": "form", "components": [
                {"type": 4, "custom_id": "text", "value": "Über"},
                {"type": 4, "custom_id": "broken"},
                {"type": 2, "custom_id": "button"}]}"#,
        );
        let modal = data.as_modal_submit().unwrap();
        assert_eq!(modal.component("text").unwrap().text(), Some("Über"));
        assert!(modal.components[1].is_unparsed());
        assert!(matches!(
            modal.components[2],
            Parsed::Value(ModalComponent::Unknown(_))
        ));
        assert_eq!(report.count(dropped("ModalComponent")), 1);
        let shape = Degradation::UnknownVariant {
            type_name: "ModalComponent",
        };
        assert_eq!(report.count(shape), 1);
        assert_eq!(report.total(), 2, "{report:?}");
    }

    #[test]
    fn data_read_in_place_matches_and_reports_like_a_clone() {
        // Every shape the reader handles, kept whole or not.
        let cases = [
            (InteractionType::Ping, r#"{"x": 1}"#),
            (InteractionType::ModalSubmit, "[1]"),
            (InteractionType::ApplicationCommand, "null"),
            (InteractionType::ApplicationCommand, r#""text""#),
            (
                InteractionType::ApplicationCommandAutocomplete,
                r#"{"id": "1", "name": "find", "type": 1, "options": [
                    {"name": "query", "type": 3, "value": "Stra", "focused": true},
                    {"name": "limit", "type": 4, "value": [1]}]}"#,
            ),
            (
                InteractionType::MessageComponent,
                r#"{"custom_id": "who", "component_type": 5, "values": ["7"],
                    "resolved": {"users": {"7": {"id": "7", "username": "a",
                        "discriminator": "0", "avatar": null}, "x": {}},
                      "members": {"7": {"roles": [], "joined_at": null,
                        "permissions": "8"}, "8": {"roles": 1}}}}"#,
            ),
            (
                InteractionType::ModalSubmit,
                r#"{"custom_id": "form", "components": [
                    {"type": 18, "id": 1, "component": {"type": 3, "custom_id": "pick",
                        "values": ["a"]}},
                    {"type": 18, "id": 2},
                    {"type": 1, "components": [{"type": 4, "custom_id": "t", "value": "x"}]},
                    {"type": 77, "custom_id": "future"}]}"#,
            ),
        ];
        for (kind, json) in cases {
            let mut cloned = DecodeReport::new();
            let expected = InteractionData::parse_reported(kind, Some(raw(json)), &mut cloned);
            let payload = raw(json);
            let mut in_place = DecodeReport::new();
            let read = InteractionData::parse_borrowed(kind, Some(&payload), &mut in_place);
            assert_eq!(read, expected, "{json}");
            assert_eq!(in_place, cloned, "{json}");
            // The payload is left as it was.
            assert_eq!(payload, raw(json), "{json}");
        }
        let mut report = DecodeReport::new();
        assert_eq!(
            InteractionData::parse_borrowed(InteractionType::Ping, None, &mut report),
            InteractionData::None
        );
        assert!(report.is_empty());
    }

    #[test]
    fn a_repeated_key_reads_its_first_value() {
        // As `RawValue::get` and the shape checks before the read see it.
        let (data, report) = parse(
            InteractionType::ApplicationCommand,
            r#"{"name": "first", "id": "1", "type": 1, "name": "second", "options": [
                {"name": "page", "type": 4, "value": 2, "value": "two"}]}"#,
        );
        let command = data.as_command().unwrap();
        assert_eq!(command.name, "first");
        assert_eq!(command.option("page").unwrap().as_i64(), Some(2));
        assert!(report.is_empty(), "{report:?}");
    }

    #[test]
    fn unknown_and_unparsed_data_are_counted() {
        let mut report = DecodeReport::new();
        let data = InteractionData::parse_reported(
            InteractionType::Ping,
            Some(raw(r#"{"x": 1}"#)),
            &mut report,
        );
        assert!(matches!(data, InteractionData::Unknown(_)));
        let shape = Degradation::UnknownVariant {
            type_name: "InteractionData",
        };
        assert_eq!(report.count(shape), 1);

        let data = InteractionData::parse_reported(
            InteractionType::ModalSubmit,
            Some(raw("[1]")),
            &mut report,
        );
        assert!(matches!(data, InteractionData::Unparsed(_)));
        assert_eq!(report.count(missing("Interaction", "data")), 1);
        assert_eq!(report.total(), 2, "{report:?}");
    }

    #[test]
    fn resolved_entries_that_cannot_be_read_are_counted() {
        let json = r#"{"roles": {"1": {"id": "1"}, "x": {}},
            "channels": {"2": {"id": "2", "type": 99, "name": "new"}}}"#;
        let mut report = DecodeReport::new();
        let resolved = ResolvedData::from_raw_reported(raw(json), &mut report);
        assert_eq!(resolved, ResolvedData::from_raw(raw(json)));
        assert!(resolved.roles[&"1".parse().unwrap()].is_unparsed());
        assert_eq!(report.count(dropped("GuildRole")), 2);
        let unknown = Degradation::UnknownValue {
            type_name: "ChannelType",
        };
        assert_eq!(report.count(unknown), 1);
        assert_eq!(report.total(), 3, "{report:?}");
    }

    #[test]
    fn details_count_unreadable_fields_and_unknown_values() {
        let payload = raw(r#"{"locale": "xx", "app_permissions": 2048, "context": 0,
                "authorizing_integration_owners": {"0": "81", "9": "5"},
                "attachment_size_limit": -1}"#);
        let mut report = DecodeReport::new();
        let details = InteractionDetails::parse_reported(&payload, &mut report);
        assert_eq!(details, InteractionDetails::parse(&payload));
        assert_eq!(details.app_permissions, None);
        assert_eq!(details.attachment_size_limit, None);
        assert_eq!(details.unparsed_fields(), 2);
        let field = |field| missing("InteractionDetails", field);
        assert_eq!(report.count(field("app_permissions")), 1);
        assert_eq!(report.count(field("attachment_size_limit")), 1);
        let unknown = |type_name| Degradation::UnknownValue { type_name };
        assert_eq!(report.count(unknown("Locale")), 1);
        assert_eq!(report.count(unknown("ApplicationIntegrationType")), 1);
        assert_eq!(report.total(), 4, "{report:?}");
    }
}
