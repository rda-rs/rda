//! Gateway payload fields whose wire shape varies: parsing every documented
//! form through the dispatch path and serde, and writing them back.

use rda_model::gateway::{DispatchEvent, EventKind};

fn parse(name: &str, json: &str) -> DispatchEvent {
    let kind = EventKind::from_name(name).expect("a known event");
    DispatchEvent::from_json(kind, &mut json.as_bytes().to_vec()).unwrap()
}

#[test]
fn members_chunk_reads_not_found_ids_as_strings_and_numbers() {
    // discord: discord-api-docs developers/reference.mdx, "Snowflakes": an
    // ID the request sent as a JSON number is echoed back as a number.
    let json = r#"{"guild_id": "308994132968210433", "members": [], "chunk_index": 0,
        "chunk_count": 1, "not_found": ["41771983423143937", 123123], "nonce": "a1"}"#;
    let DispatchEvent::GuildMembersChunk(chunk) = parse("GUILD_MEMBERS_CHUNK", json) else {
        panic!("expected a members chunk");
    };
    let ids: Vec<u64> = chunk
        .not_found
        .iter()
        .flatten()
        .map(|id| id.get())
        .collect();
    assert_eq!(ids, [41_771_983_423_143_937, 123_123]);
    // IDs are written back as strings, the form Discord uses for its own IDs.
    let written = serde_json::to_value(&*chunk).unwrap();
    assert_eq!(
        written["not_found"],
        serde_json::json!(["41771983423143937", "123123"])
    );

    let json = r#"{"guild_id": "1", "members": [], "chunk_index": 0, "chunk_count": 1}"#;
    let DispatchEvent::GuildMembersChunk(chunk) = parse("GUILD_MEMBERS_CHUNK", json) else {
        panic!("expected a members chunk");
    };
    assert_eq!(chunk.not_found, None);
}

#[test]
fn presence_reads_activity_buttons_in_both_shapes() {
    use rda_model::gateway::ActivityButton;

    // discord: discord-api-docs developers/events/gateway-events.mdx,
    // "Activity Buttons": received activities carry only the labels.
    let json = r#"{"user": {"id": "80351110224678912"}, "guild_id": "1", "status": "online",
        "activities": [{"name": "Rocket League", "type": 0, "created_at": 1700000000000,
            "buttons": ["Join Party", "Watch"]}],
        "client_status": {"desktop": "online"}}"#;
    let DispatchEvent::PresenceUpdate(presence) = parse("PRESENCE_UPDATE", json) else {
        panic!("expected a presence");
    };
    let activity = &presence.activities.as_deref().unwrap()[0];
    let labels: Vec<_> = activity
        .buttons
        .iter()
        .flatten()
        .map(|b| b.label())
        .collect();
    assert_eq!(labels, [Some("Join Party"), Some("Watch")]);
    let written = serde_json::to_value(&*presence).unwrap();
    assert_eq!(
        written["activities"][0]["buttons"],
        serde_json::json!(["Join Party", "Watch"])
    );

    // The object shape a client sends, and an unexpected value, do not
    // fail the presence.
    let json = r#"{"user": {"id": "80351110224678912"},
        "activities": [{"name": "Game", "type": 0, "created_at": 1700000000000,
            "buttons": [{"label": "Join", "url": "https://example.com/"}, 7]}]}"#;
    let DispatchEvent::PresenceUpdate(presence) = parse("PRESENCE_UPDATE", json) else {
        panic!("expected a presence");
    };
    let buttons = presence.activities.as_deref().unwrap()[0]
        .buttons
        .clone()
        .unwrap();
    assert_eq!(
        buttons[0],
        ActivityButton::Link {
            label: "Join".into(),
            url: "https://example.com/".into(),
        }
    );
    assert!(matches!(buttons[1], ActivityButton::Unknown(_)));
    let written = serde_json::to_value(&*presence).unwrap();
    assert_eq!(
        written["activities"][0]["buttons"],
        serde_json::json!([{"label": "Join", "url": "https://example.com/"}, 7])
    );
}
