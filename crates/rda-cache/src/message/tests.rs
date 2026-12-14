use rda_model::gateway::{DispatchEvent, EventKind};

use super::*;
use crate::CachePolicy;

const GUILD: u64 = 197_038_439_483_310_086;
const TEXT: u64 = 41_771_983_423_143_937;
const OTHER: u64 = 41_771_983_423_143_938;
const AUTHOR: u64 = 53_908_099_506_183_680;

fn event(kind: EventKind, json: &str) -> DispatchEvent {
    DispatchEvent::from_json(kind, &mut json.as_bytes().to_vec()).unwrap()
}

fn message_json(id: u64, channel: u64, content: &str, extra: &str) -> String {
    format!(
        r#"{{"id":"{id}","channel_id":"{channel}","guild_id":"{GUILD}","type":0,"content":"{content}","timestamp":"2017-07-11T17:27:07.299000+00:00","edited_timestamp":null,"flags":0,"tts":false,"mention_everyone":false,"mentions":[],"mention_roles":[],"attachments":[],"embeds":[],"components":[],"pinned":false,"author":{{"id":"{AUTHOR}","username":"Mason","discriminator":"0","global_name":null,"avatar":null}}{extra}}}"#
    )
}

fn create(cache: &Cache, id: u64, channel: u64) {
    cache.apply(&event(
        EventKind::MessageCreate,
        &message_json(id, channel, "Hallo", ""),
    ));
}

fn id(id: u64) -> MessageId {
    MessageId::new(id).unwrap()
}

fn channel(id: u64) -> ChannelId {
    ChannelId::new(id).unwrap()
}

fn ids(messages: &[Arc<CachedMessage>]) -> Vec<u64> {
    messages.iter().map(|message| message.id.get()).collect()
}

fn messages(policy: impl Into<MessagePolicy>) -> Cache {
    Cache::with_policy(CachePolicy::default().messages(policy))
}

#[test]
fn messages_are_off_by_default() {
    let cache = Cache::new();
    create(&cache, 1, TEXT);
    assert!(cache.message(id(1)).is_none());
    assert!(cache.channel_messages(channel(TEXT), 10).is_empty());
    assert_eq!(cache.message_count(), 0);
}

#[test]
fn create_update_and_delete_follow_the_events() {
    let cache = messages(Lru(10));
    let fixture = include_str!("../../../rda-model/tests/fixtures/message.json");
    cache.apply(&event(EventKind::MessageCreate, fixture));
    let message = cache.message(id(334_385_199_974_967_042)).unwrap();
    assert_eq!(&*message.content, "Supa Hot");
    assert_eq!(message.guild_id, None);
    assert_eq!(message.author_id().get(), AUTHOR);
    assert_eq!(&*message.author().username, "Mason");
    assert_eq!(message.embeds().len(), 1);
    assert_eq!(message.components().len(), 1);
    let attachment = &message.attachments()[0];
    assert_eq!(
        (&*attachment.filename, attachment.size),
        ("notes.txt", 1024)
    );

    create(&cache, 5, TEXT);
    let reacted = r#","reactions":[{"emoji":{"id":null,"name":"x"},"count":2,"count_details":{"burst":0,"normal":2},"burst_colors":[],"me":false,"me_burst":false}]"#;
    cache.apply(&event(
        EventKind::MessageUpdate,
        &message_json(5, TEXT, "Hallo", reacted),
    ));
    // An update without reactions keeps the counted ones.
    cache.apply(&event(
        EventKind::MessageUpdate,
        &message_json(
            5,
            TEXT,
            "Guten Tag",
            r#","edited_timestamp":"2017-07-11T17:28:00+00:00""#,
        ),
    ));
    let edited = cache.message(id(5)).unwrap();
    assert_eq!(&*edited.content, "Guten Tag");
    assert!(edited.edited_timestamp.is_some());
    assert_eq!(edited.reactions[0].count, 2);

    cache.apply(&event(
        EventKind::MessageDelete,
        &format!(r#"{{"id":"5","channel_id":"{TEXT}","guild_id":"{GUILD}"}}"#),
    ));
    assert!(cache.message(id(5)).is_none());
    assert!(cache.channel_messages(channel(TEXT), 10).is_empty());
    assert_eq!(cache.message_count(), 1);
}

#[test]
fn bulk_delete_removes_each_message() {
    let cache = messages(Lru(10));
    for message in 1..=4 {
        create(&cache, message, TEXT);
    }
    cache.apply(&event(
        EventKind::MessageDeleteBulk,
        &format!(r#"{{"ids":["1","3","9"],"channel_id":"{TEXT}","guild_id":"{GUILD}"}}"#),
    ));
    assert_eq!(ids(&cache.channel_messages(channel(TEXT), 10)), [4, 2]);
    assert_eq!(cache.message_count(), 2);
}

#[test]
fn channel_messages_are_newest_first_and_capped_per_channel() {
    let cache = messages(Lru(3));
    // Out of order, as after a reconnect.
    for message in [1, 2, 4, 3, 5] {
        create(&cache, message, TEXT);
    }
    create(&cache, 6, OTHER);
    assert_eq!(ids(&cache.channel_messages(channel(TEXT), 10)), [5, 4, 3]);
    assert_eq!(ids(&cache.channel_messages(channel(TEXT), 2)), [5, 4]);
    assert_eq!(ids(&cache.channel_messages(channel(OTHER), 10)), [6]);
    // Pushed out by the limit means gone, not just unlisted.
    assert!(cache.message(id(1)).is_none());
    assert_eq!(cache.message_count(), 4);
    // A duplicate create changes nothing.
    create(&cache, 5, TEXT);
    assert_eq!(ids(&cache.channel_messages(channel(TEXT), 10)), [5, 4, 3]);
}

#[test]
fn kept_messages_are_exempt_from_the_channel_limit() {
    let cache = messages(Lru(2).keep(|message| message.pinned));
    cache.apply(&event(
        EventKind::MessageCreate,
        &message_json(1, TEXT, "Regeln", "").replace(r#""pinned":false"#, r#""pinned":true"#),
    ));
    for message in 2..=4 {
        create(&cache, message, TEXT);
    }
    assert_eq!(ids(&cache.channel_messages(channel(TEXT), 10)), [4, 3, 1]);
    assert!(cache.message(id(1)).unwrap().pinned);
}

#[test]
fn the_byte_budget_evicts_across_channels() {
    let budget = 64 * 1024;
    let cache = messages(Lru(10_000).max_bytes(budget));
    let text = "Lorem ipsum dolor sit amet ".repeat(8);
    for message in 1..=2_000 {
        let channel = if message % 2 == 0 { TEXT } else { OTHER };
        cache.apply(&event(
            EventKind::MessageCreate,
            &message_json(message, channel, &text, ""),
        ));
    }
    let store = &cache.messages.as_ref().unwrap().store;
    assert!(store.weight() <= budget, "{} over {budget}", store.weight());
    let count = cache.message_count();
    assert!(count > 0 && count < 2_000, "{count}");
    // Evicted IDs are misses; the channel lists only what is left.
    let missing = (1..=2_000).filter(|&message| cache.message(id(message)).is_none());
    assert_eq!(missing.count(), 2_000 - count);
    let listed = cache.channel_messages(channel(TEXT), 10_000).len()
        + cache.channel_messages(channel(OTHER), 10_000).len();
    assert_eq!(listed, count);
}
