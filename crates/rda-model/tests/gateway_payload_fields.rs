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
