//! Parsing of generated unions: variant choice, discriminators that arrive
//! first or late, unknown shapes kept whole, and round trips.

use rda_model::component::{
    ActionRowChild, ButtonStyleType, MessageComponent, MessageComponentType,
};
use rda_model::guild::PartialIntegration;
use rda_model::raw::RawValue;

#[test]
fn variant_is_chosen_by_type_even_when_it_comes_last() {
    let component: MessageComponent = serde_json::from_str(
        r#"{
            "id": 1,
            "components": [
                {"style": 1, "custom_id": "click", "label": "Click", "id": 2, "type": 2}
            ],
            "type": 1
        }"#,
    )
    .unwrap();
    let MessageComponent::ActionRow(row) = component else {
        panic!("expected an action row, got {component:?}");
    };
    assert_eq!(row.id, 1);
    let [ActionRowChild::Button(button)] = row.components.as_slice() else {
        panic!("expected one button, got {:?}", row.components);
    };
    assert_eq!(button.style, ButtonStyleType::Primary);
    assert_eq!(button.custom_id.as_deref(), Some("click"));
}

#[test]
fn unknown_type_keeps_the_whole_object() {
    let text = r#"{"type": 99, "id": 7, "content": "hi", "future_field": [1, 2]}"#;
    let component: MessageComponent = serde_json::from_str(text).unwrap();
    let MessageComponent::Unknown { kind, raw } = &component else {
        panic!("expected Unknown, got {component:?}");
    };
    assert_eq!(kind.value(), 99);
    // Fields known from other variants were encoded back, unknown ones kept.
    assert_eq!(raw.get("id").and_then(RawValue::as_i64), Some(7));
    assert_eq!(raw.get("content").and_then(RawValue::as_str), Some("hi"));
    assert!(raw.get("future_field").is_some());
    // Serializing writes the raw object back.
    let back: serde_json::Value = serde_json::to_value(&component).unwrap();
    let original: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(back, original);
}

#[test]
fn known_type_in_the_wrong_place_is_unknown() {
    // A container (17) is a message component, but not an action row child.
    let child: ActionRowChild =
        serde_json::from_str(r#"{"type": 17, "id": 1, "components": []}"#).unwrap();
    let ActionRowChild::Unknown { kind, .. } = child else {
        panic!("expected Unknown, got {child:?}");
    };
    assert_eq!(kind, MessageComponentType::Container);
}

#[test]
fn field_types_that_differ_between_variants_parse_per_variant() {
    // `style` is a button style for buttons and a text input style for text
    // inputs; it is parsed once the variant is known.
    let child: ActionRowChild = serde_json::from_str(
        r#"{"style": 2, "type": 4, "id": 3, "custom_id": "name", "label": "Name"}"#,
    )
    .unwrap();
    let ActionRowChild::TextInput(input) = child else {
        panic!("expected a text input, got {child:?}");
    };
    assert_eq!(input.style.value(), 2);
}

#[test]
fn every_key_order_parses_to_the_same_value() {
    // `components` holds action row children in a row and other components
    // in a container: its type depends on the variant. With `type` first it
    // is read directly, before it buffered, in between both happen.
    let button = r#"{"type": 2, "id": 2, "style": 1, "custom_id": "go", "label": "Go"}"#;
    let late_button = r#"{"id": 2, "style": 1, "custom_id": "go", "label": "Go", "type": 2}"#;
    let orders = [
        format!(r#"{{"type": 1, "id": 1, "components": [{button}]}}"#),
        format!(r#"{{"id": 1, "type": 1, "components": [{late_button}]}}"#),
        format!(r#"{{"id": 1, "components": [{late_button}], "type": 1}}"#),
    ];
    let parsed: Vec<MessageComponent> = orders
        .iter()
        .map(|text| serde_json::from_str(text).unwrap())
        .collect();
    let MessageComponent::ActionRow(row) = &parsed[0] else {
        panic!("expected an action row, got {:?}", parsed[0]);
    };
    assert!(
        matches!(row.components.as_slice(), [ActionRowChild::Button(_)]),
        "{row:?}"
    );
    assert_eq!(parsed[0], parsed[1]);
    assert_eq!(parsed[0], parsed[2]);

    // The same key with the container's type, also in both orders.
    let text = r#"{"type": 10, "id": 3, "content": "Hello"}"#;
    let first: MessageComponent = serde_json::from_str(&format!(
        r#"{{"type": 17, "id": 2, "spoiler": false, "components": [{text}]}}"#
    ))
    .unwrap();
    let last: MessageComponent = serde_json::from_str(&format!(
        r#"{{"id": 2, "spoiler": false, "components": [{text}], "type": 17}}"#
    ))
    .unwrap();
    let MessageComponent::Container(container) = &first else {
        panic!("expected a container, got {first:?}");
    };
    assert_eq!(container.components.len(), 1);
    assert_eq!(first, last);
}

#[test]
fn unknown_type_first_still_keeps_the_whole_object() {
    // A field whose type differs between variants is buffered, not read as
    // some variant's type, when the kind is unknown.
    let text = r#"{"type": 99, "components": [{"anything": true}], "style": "new", "id": 4}"#;
    let component: MessageComponent = serde_json::from_str(text).unwrap();
    let MessageComponent::Unknown { kind, raw } = &component else {
        panic!("expected Unknown, got {component:?}");
    };
    assert_eq!(kind.value(), 99);
    assert!(raw.get("components").is_some());
    assert_eq!(raw.get("style").and_then(RawValue::as_str), Some("new"));
    let back: serde_json::Value = serde_json::to_value(&component).unwrap();
    let original: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(back, original);
}

#[test]
fn a_field_of_another_variant_after_the_type_is_skipped() {
    // A text display has no `components`; after `type` it is skipped
    // unparsed, as it is when it comes first.
    for text in [
        r#"{"type": 10, "id": 5, "content": "Hi", "components": [{"type": 2}]}"#,
        r#"{"components": [{"type": 2}], "type": 10, "id": 5, "content": "Hi"}"#,
    ] {
        let component: MessageComponent = serde_json::from_str(text).unwrap();
        assert!(
            matches!(component, MessageComponent::TextDisplay(_)),
            "{component:?}"
        );
    }
}

#[test]
fn a_second_discriminator_is_an_error() {
    let error = serde_json::from_str::<MessageComponent>(
        r#"{"type": 1, "id": 1, "components": [], "type": 17}"#,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("duplicate field `type`"),
        "{error}"
    );
}

#[test]
fn missing_discriminator_or_required_field_is_an_error() {
    assert!(serde_json::from_str::<MessageComponent>(r#"{"id": 1}"#).is_err());
    let error = serde_json::from_str::<MessageComponent>(r#"{"type": 10, "id": 1}"#).unwrap_err();
    assert!(error.to_string().contains("content"), "{error}");
}

#[test]
fn string_discriminators_with_several_values() {
    let integration: PartialIntegration = serde_json::from_str(
        r#"{"id": "1", "type": "youtube", "name": "channel", "account": {"id": "a", "name": "b"}}"#,
    )
    .unwrap();
    assert!(
        matches!(integration, PartialIntegration::ExternalConnection(_)),
        "{integration:?}"
    );
}

#[test]
fn known_variants_round_trip() {
    let text = r#"{"type":10,"id":5,"content":"hello"}"#;
    let component: MessageComponent = serde_json::from_str(text).unwrap();
    assert!(matches!(component, MessageComponent::TextDisplay(_)));
    let back: serde_json::Value = serde_json::to_value(&component).unwrap();
    assert_eq!(
        back,
        serde_json::from_str::<serde_json::Value>(text).unwrap()
    );
}

#[test]
fn an_unknown_webhook_hides_the_credentials_of_the_known_ones() {
    use rda_model::webhook::Webhook;

    // A webhook of a type this version does not know, carrying the token
    // and URL an incoming webhook has (test values).
    let webhook: Webhook = serde_json::from_str(
        r#"{"type": 99, "id": "223704706495545344", "name": "future",
            "token": "secret-webhook-token",
            "url": "https://discord.com/api/webhooks/223704706495545344/secret-webhook-token"}"#,
    )
    .unwrap();
    assert!(matches!(webhook, Webhook::Unknown { .. }), "{webhook:?}");
    let shown = format!("{webhook:?}");
    assert!(!shown.contains("secret-webhook-token"), "{shown}");
    assert!(shown.contains("\"token\": <redacted>"), "{shown}");
    assert!(shown.contains("223704706495545344"), "{shown}");
}

#[test]
fn component_lists_are_not_sized_by_their_rare_large_variants() {
    use rda_model::component::ContainerChild;

    // Sections and files are boxed: an element of a component list costs
    // about an action row, not a section with its accessory.
    assert!(
        size_of::<MessageComponent>() <= 96,
        "{}",
        size_of::<MessageComponent>()
    );
    assert!(
        size_of::<ContainerChild>() <= 64,
        "{}",
        size_of::<ContainerChild>()
    );

    let section: MessageComponent = serde_json::from_str(
        r#"{"type": 9, "id": 1, "components": [{"type": 10, "id": 2, "content": "Hello"}],
            "accessory": {"type": 2, "id": 3, "style": 1, "custom_id": "go", "label": "Go"}}"#,
    )
    .unwrap();
    let MessageComponent::Section(section) = section else {
        panic!("expected a section, got {section:?}");
    };
    assert_eq!(section.id, 1);
}
