//! Lists of messages must parse on a small stack: the main thread of a
//! Windows program has 1 MiB, which a bot's own futures share, and builds
//! without optimizations copy large values often.

use rda_model::json::FromJson;
use rda_model::message::{Message, PinnedMessages};

const MESSAGE: &str = r#"{"id": "7", "channel_id": "10", "content": "", "type": 0,
    "flags": 32768, "tts": false, "pinned": true, "mention_everyone": false, "mentions": [],
    "mention_roles": [], "attachments": [], "embeds": [{"type": "rich", "title": "x"}],
    "timestamp": "2026-12-22T10:00:00+00:00", "edited_timestamp": null,
    "author": {"id": "2", "username": "alex", "discriminator": "0", "global_name": null,
        "avatar": null},
    "components": [{"type": 17, "id": 1, "spoiler": false, "components": [{"type": 9, "id": 2,
        "components": [{"type": 10, "id": 3, "content": "a"}],
        "accessory": {"type": 2, "id": 4, "style": 1, "custom_id": "x", "label": "y"}}]}]}"#;

/// Runs `parse` on a thread with a 512 KiB stack; an overflow aborts the
/// test program.
fn on_a_small_stack(parse: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(parse)
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn message_lists_parse_on_a_small_stack() {
    on_a_small_stack(|| {
        let mut json = format!("[{MESSAGE}, {MESSAGE}, {MESSAGE}]").into_bytes();
        let messages = Vec::<Message>::from_json(&mut json).unwrap();
        assert_eq!(messages.len(), 3);
        assert!(messages.iter().all(|message| message.id.get() == 7));
        assert!(
            Vec::<Message>::from_json(&mut b"[]".to_vec())
                .unwrap()
                .is_empty()
        );
    });
}

#[test]
fn pinned_messages_parse_on_a_small_stack() {
    on_a_small_stack(|| {
        let item = format!(r#"{{"message": {MESSAGE}, "pinned_at": "2026-01-01T00:00:02Z"}}"#);
        let mut json = format!(r#"{{"has_more": false, "items": [{item}, {item}]}}"#).into_bytes();
        assert_eq!(PinnedMessages::from_json(&mut json).unwrap().items.len(), 2);
    });
}
