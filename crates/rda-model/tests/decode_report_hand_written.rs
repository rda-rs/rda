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
