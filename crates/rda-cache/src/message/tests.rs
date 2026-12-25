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
fn the_per_channel_limit_counts_as_evictions_but_deletes_do_not() {
    let cache = messages(Lru(2));
    for message in 1..=5 {
        create(&cache, message, TEXT);
    }
    assert_eq!(ids(&cache.channel_messages(channel(TEXT), 10)), [5, 4]);
    assert_eq!(cache.evictions(CacheResource::Messages), 3);
    cache.apply(&event(
        EventKind::MessageDelete,
        &format!(r#"{{"id":"5","channel_id":"{TEXT}","guild_id":"{GUILD}"}}"#),
    ));
    assert!(cache.message(id(5)).is_none());
    assert_eq!(cache.evictions(CacheResource::Messages), 3);
    assert_eq!(cache.evictions(CacheResource::Channels), 0);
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
    // Every message that went was pushed out by the budget.
    assert_eq!(
        cache.evictions(CacheResource::Messages),
        (2_000 - count) as u64
    );
    let listed = cache.channel_messages(channel(TEXT), 10_000).len()
        + cache.channel_messages(channel(OTHER), 10_000).len();
    assert_eq!(listed, count);
}

fn reaction(kind: EventKind, message: u64, user: u64, emoji: &str, burst: bool) -> DispatchEvent {
    event(
        kind,
        &format!(
            r#"{{"user_id":"{user}","channel_id":"{TEXT}","message_id":"{message}","guild_id":"{GUILD}","emoji":{emoji},"burst":{burst},"type":{}}}"#,
            u8::from(burst)
        ),
    )
}

const BOT: u64 = 80_351_110_224_678_912;

fn ready(cache: &Cache) {
    cache.apply(&event(
        EventKind::Ready,
        &format!(
            r#"{{"v":10,"session_id":"s","resume_gateway_url":"wss://x","guilds":[],"user":{{"id":"{BOT}","username":"bot","discriminator":"0","global_name":null,"avatar":null}},"application":{{"id":"1","flags":0}}}}"#
        ),
    ));
}

#[test]
fn reactions_are_counted_on_the_message() {
    let cache = messages(Lru(10));
    ready(&cache);
    create(&cache, 1, TEXT);
    let star = r#"{"id":null,"name":"star"}"#;
    let custom = r#"{"id":"77","name":"blob","animated":false}"#;
    cache.apply(&reaction(EventKind::MessageReactionAdd, 1, 5, star, false));
    cache.apply(&reaction(
        EventKind::MessageReactionAdd,
        1,
        BOT,
        star,
        false,
    ));
    // The bot's own reaction delivered twice counts once.
    cache.apply(&reaction(
        EventKind::MessageReactionAdd,
        1,
        BOT,
        star,
        false,
    ));
    cache.apply(&reaction(EventKind::MessageReactionAdd, 1, 6, star, true));
    // A custom emoji is matched by ID, whatever its name says.
    cache.apply(&reaction(
        EventKind::MessageReactionAdd,
        1,
        5,
        custom,
        false,
    ));
    cache.apply(&reaction(
        EventKind::MessageReactionAdd,
        1,
        6,
        r#"{"id":"77","name":"renamed"}"#,
        false,
    ));
    let message = cache.message(id(1)).unwrap();
    let [star_reaction, custom_reaction] = &*message.reactions else {
        panic!("{:?}", message.reactions);
    };
    assert_eq!(
        (
            star_reaction.count,
            star_reaction.normal_count,
            star_reaction.burst_count
        ),
        (3, 2, 1)
    );
    assert!(star_reaction.me && !star_reaction.me_burst);
    assert_eq!(custom_reaction.count, 2);

    cache.apply(&reaction(
        EventKind::MessageReactionRemove,
        1,
        BOT,
        star,
        false,
    ));
    let star_reaction = cache.message(id(1)).unwrap().reactions[0].clone();
    assert_eq!((star_reaction.count, star_reaction.me), (2, false));
    // An emoji without reactions left goes.
    cache.apply(&event(
        EventKind::MessageReactionRemoveEmoji,
        &format!(
            r#"{{"channel_id":"{TEXT}","message_id":"1","guild_id":"{GUILD}","emoji":{star}}}"#
        ),
    ));
    assert_eq!(cache.message(id(1)).unwrap().reactions.len(), 1);
    cache.apply(&reaction(
        EventKind::MessageReactionRemove,
        1,
        5,
        custom,
        false,
    ));
    cache.apply(&reaction(
        EventKind::MessageReactionRemove,
        1,
        6,
        custom,
        false,
    ));
    assert!(cache.message(id(1)).unwrap().reactions.is_empty());

    cache.apply(&reaction(EventKind::MessageReactionAdd, 1, 5, star, false));
    cache.apply(&event(
        EventKind::MessageReactionRemoveAll,
        &format!(r#"{{"channel_id":"{TEXT}","message_id":"1","guild_id":"{GUILD}"}}"#),
    ));
    assert!(cache.message(id(1)).unwrap().reactions.is_empty());
    // A reaction to a message the cache does not have changes nothing.
    cache.apply(&reaction(EventKind::MessageReactionAdd, 2, 5, star, false));
    assert!(cache.message(id(2)).is_none());
}

#[test]
fn poll_votes_are_counted_on_the_message() {
    let cache = messages(Lru(10));
    ready(&cache);
    let poll = r#","poll":{"question":{"text":"Kaffee oder Tee?"},"answers":[{"answer_id":1,"poll_media":{"text":"Kaffee"}},{"answer_id":2,"poll_media":{"text":"Tee"}}],"expiry":"2017-07-12T17:27:07+00:00","allow_multiselect":false,"layout_type":1,"results":{"is_finalized":false,"answer_counts":[{"id":1,"count":1,"me_voted":false}]}}"#;
    cache.apply(&event(
        EventKind::MessageCreate,
        &message_json(1, TEXT, "", poll),
    ));
    let vote = |kind, user: u64, answer: u8| {
        event(
            kind,
            &format!(
                r#"{{"user_id":"{user}","channel_id":"{TEXT}","message_id":"1","guild_id":"{GUILD}","answer_id":{answer}}}"#
            ),
        )
    };
    cache.apply(&vote(EventKind::MessagePollVoteAdd, BOT, 1));
    cache.apply(&vote(EventKind::MessagePollVoteAdd, 5, 2));
    let counts = cache
        .message(id(1))
        .unwrap()
        .poll()
        .unwrap()
        .answer_counts
        .clone();
    assert_eq!(
        counts
            .iter()
            .map(|count| (count.answer_id, count.count, count.me_voted))
            .collect::<Vec<_>>(),
        [(1, 2, true), (2, 1, false)]
    );
    cache.apply(&vote(EventKind::MessagePollVoteRemove, 5, 2));
    cache.apply(&vote(EventKind::MessagePollVoteRemove, BOT, 1));
    let poll = cache.message(id(1)).unwrap().poll().unwrap().clone();
    assert_eq!(poll.answer_counts.len(), 1, "no entry without votes");
    assert_eq!(
        (poll.answer_counts[0].count, poll.answer_counts[0].me_voted),
        (1, false)
    );
    assert_eq!(&*poll.poll.question.text.unwrap(), "Kaffee oder Tee?");
}

#[test]
fn a_poll_without_results_keeps_the_cached_counts() {
    let cache = messages(Lru(10));
    ready(&cache);
    let poll = |results: &str| {
        format!(
            r#","poll":{{"question":{{"text":"Kaffee oder Tee?"}},"answers":[{{"answer_id":1,"poll_media":{{"text":"Kaffee"}}}},{{"answer_id":2,"poll_media":{{"text":"Tee"}}}}],"expiry":"2017-07-12T17:27:07+00:00","allow_multiselect":false,"layout_type":1{results}}}"#
        )
    };
    let counted = poll(
        r#","results":{"is_finalized":false,"answer_counts":[{"id":2,"count":3,"me_voted":true}]}"#,
    );
    cache.apply(&event(
        EventKind::MessageCreate,
        &message_json(1, TEXT, "", &counted),
    ));
    // discord: developers/resources/poll.mdx, "Poll Results Object":
    // missing results are unknown, not zero votes.
    cache.apply(&event(
        EventKind::MessageUpdate,
        &message_json(1, TEXT, "edited", &poll("")),
    ));
    let cached = cache.message(id(1)).unwrap().poll().unwrap().clone();
    assert_eq!(cached.poll.results, None);
    assert_eq!(
        cached
            .answer_counts
            .iter()
            .map(|count| (count.answer_id, count.count, count.me_voted))
            .collect::<Vec<_>>(),
        [(2, 3, true)]
    );
    // A poll first seen without results starts without counts.
    cache.apply(&event(
        EventKind::MessageCreate,
        &message_json(2, TEXT, "", &poll("")),
    ));
    let fresh = cache.message(id(2)).unwrap().poll().unwrap().clone();
    assert!(fresh.answer_counts.is_empty());
    assert!(!fresh.is_finalized);
}

#[test]
fn deleted_or_hidden_channels_threads_and_guilds_drop_their_messages() {
    let cache = messages(Lru(10));
    let fixture = include_str!("../../../rda-model/tests/fixtures/guild_create.json");
    cache.apply(&event(EventKind::GuildCreate, fixture));
    let thread = 61;
    cache.apply(&event(
        EventKind::ThreadCreate,
        &format!(
            r#"{{"id":"{thread}","guild_id":"{GUILD}","type":11,"name":"t","parent_id":"{TEXT}","owner_id":"1","message_count":0,"member_count":1,"flags":0,"total_message_sent":0,"thread_metadata":{{"archived":false,"auto_archive_duration":60,"locked":false}}}}"#
        ),
    ));
    create(&cache, 1, TEXT);
    create(&cache, 2, thread);
    create(&cache, 3, OTHER);
    let channel_json = |id: u64, flags: u32| {
        format!(
            r#"{{"id":"{id}","guild_id":"{GUILD}","name":"c","type":0,"position":1,"permission_overwrites":[],"flags":{flags}}}"#
        )
    };
    // Hidden from the bot: no more events will keep its messages current.
    cache.apply(&event(
        EventKind::ChannelUpdate,
        &channel_json(TEXT, 1 << 17),
    ));
    assert!(cache.message(id(1)).is_none() && cache.message(id(2)).is_none());
    assert!(cache.channel_messages(channel(TEXT), 10).is_empty());

    create(&cache, 4, TEXT);
    cache.apply(&event(EventKind::ChannelDelete, &channel_json(TEXT, 0)));
    assert!(cache.message(id(4)).is_none());

    create(&cache, 5, thread);
    cache.apply(&event(
        EventKind::ThreadDelete,
        &format!(r#"{{"id":"{thread}","guild_id":"{GUILD}","parent_id":"{TEXT}","type":11}}"#),
    ));
    assert!(cache.message(id(5)).is_none());

    // A DM is in no guild and stays when the guild goes.
    let dm = include_str!("../../../rda-model/tests/fixtures/message.json");
    cache.apply(&event(EventKind::MessageCreate, dm));
    cache.apply(&event(
        EventKind::GuildDelete,
        &format!(r#"{{"id":"{GUILD}"}}"#),
    ));
    assert!(cache.message(id(3)).is_none());
    assert_eq!(cache.message_count(), 1);
}

#[test]
fn old_value_gives_the_message_before_an_update_or_delete() {
    let cache = messages(Lru(10));
    create(&cache, 1, TEXT);
    let update = event(EventKind::MessageUpdate, &message_json(1, TEXT, "Neu", ""));
    let Some(crate::OldValue::Message(old)) = cache.old_value(&update, None) else {
        panic!("no old message");
    };
    assert_eq!(&*old.content, "Hallo");
    cache.apply(&update);
    let delete = event(
        EventKind::MessageDelete,
        &format!(r#"{{"id":"1","channel_id":"{TEXT}","guild_id":"{GUILD}"}}"#),
    );
    let Some(crate::OldValue::Message(old)) = cache.old_value(&delete, None) else {
        panic!("no deleted message");
    };
    assert_eq!(&*old.content, "Neu");
}

#[test]
fn the_sweeper_drops_evicted_ids_and_idle_channel_rings() {
    let cache = messages(Lru(10_000).max_bytes(32 * 1024));
    assert!(
        cache
            .sweepers()
            .contains(&(crate::Sweeper::Messages, rda_base::time::mins(10)))
    );
    // Channels with one message each and one busy channel: the budget
    // evicts some of the lone messages, leaving their rings idle.
    let text = "Lorem ipsum dolor sit amet ".repeat(8);
    for message in 1..=1_000 {
        let channel = if message % 2 == 0 {
            TEXT
        } else {
            100_000 + message
        };
        cache.apply(&event(
            EventKind::MessageCreate,
            &message_json(message, channel, &text, ""),
        ));
    }
    let before = cache.stats();
    assert_eq!(before.message_channels, 501);
    assert!(before.messages < 1_000 && before.message_bytes <= 32 * 1024);
    let lone_left = (1..=1_000)
        .step_by(2)
        .filter(|&message| {
            cache
                .messages
                .as_ref()
                .unwrap()
                .store
                .contains_key(&id(message))
        })
        .count();

    let now = rda_base::time::Wall::from_unix_millis(0);
    let evicted = cache.evictions(CacheResource::Messages);
    assert_eq!(evicted, (1_000 - before.messages) as u64);
    assert_eq!(
        cache.sweep(crate::Sweeper::Messages, now),
        1_000 - before.messages
    );
    // Dropping the IDs of evicted messages evicts nothing more.
    assert_eq!(cache.evictions(CacheResource::Messages), evicted);
    let after = cache.stats();
    assert_eq!(after.message_channels, 1 + lone_left, "idle rings went");
    assert_eq!(after.messages, before.messages);
    assert_eq!(cache.sweep(crate::Sweeper::Messages, now), 0);

    // A new message in a swept channel starts a new ring.
    let swept = (1..=1_000)
        .step_by(2)
        .find(|&message| cache.message(id(message)).is_none())
        .unwrap();
    create(&cache, 2_000, 100_000 + swept);
    assert_eq!(
        ids(&cache.channel_messages(channel(100_000 + swept), 10)),
        [2_000]
    );

    let off = Cache::new();
    assert_eq!(off.sweep(crate::Sweeper::Messages, now), 0);
    assert_eq!(off.stats().messages, 0);
    assert!(
        off.sweepers()
            .iter()
            .all(|(sweeper, _)| *sweeper != crate::Sweeper::Messages)
    );
}

#[test]
fn old_value_gives_the_cached_messages_of_a_bulk_delete() {
    let cache = messages(Lru(10));
    create(&cache, 1, TEXT);
    create(&cache, 3, TEXT);
    let bulk = |ids: &str| {
        event(
            EventKind::MessageDeleteBulk,
            &format!(r#"{{"ids":[{ids}],"channel_id":"{TEXT}","guild_id":"{GUILD}"}}"#),
        )
    };
    let Some(crate::OldValue::Messages(old)) = cache.old_value(&bulk(r#""3","2","1""#), None)
    else {
        panic!("no deleted messages");
    };
    let ids: Vec<u64> = old.iter().map(|message| message.id.get()).collect();
    assert_eq!(ids, [3, 1], "the cached ones, in the event's order");
    assert!(cache.old_value(&bulk(r#""2","4""#), None).is_none());
    cache.apply(&bulk(r#""3","2","1""#));
    assert!(cache.old_value(&bulk(r#""3","1""#), None).is_none());
}

#[test]
fn reaction_removals_give_the_message_with_its_reactions_before() {
    let cache = messages(Lru(10));
    ready(&cache);
    create(&cache, 1, TEXT);
    let star = r#"{"id":null,"name":"star"}"#;
    let custom = r#"{"id":"77","name":"blob","animated":false}"#;
    for user in [5, 6] {
        cache.apply(&reaction(
            EventKind::MessageReactionAdd,
            1,
            user,
            star,
            false,
        ));
    }
    cache.apply(&reaction(
        EventKind::MessageReactionAdd,
        1,
        5,
        custom,
        false,
    ));
    let emoji = |json: &str| match reaction(EventKind::MessageReactionAdd, 1, 9, json, false) {
        DispatchEvent::MessageReactionAdd(reaction) => reaction.emoji.clone(),
        _ => unreachable!(),
    };
    let star_emoji = emoji(star);
    let renamed = emoji(r#"{"id":"77","name":"renamed"}"#);

    let remove = reaction(EventKind::MessageReactionRemove, 1, 5, star, false);
    let Some(crate::OldValue::Message(old)) = cache.old_value(&remove, None) else {
        panic!("no old message");
    };
    assert_eq!(old.reaction(&star_emoji).unwrap().count, 2);
    assert_eq!(old.reaction(&renamed).unwrap().count, 1, "matched by ID");
    cache.apply(&remove);

    let remove_emoji = event(
        EventKind::MessageReactionRemoveEmoji,
        &format!(
            r#"{{"channel_id":"{TEXT}","message_id":"1","guild_id":"{GUILD}","emoji":{star}}}"#
        ),
    );
    let Some(crate::OldValue::Message(old)) = cache.old_value(&remove_emoji, None) else {
        panic!("no old message");
    };
    assert_eq!(old.reaction(&star_emoji).unwrap().count, 1);
    cache.apply(&remove_emoji);

    let remove_all = |message: u64| {
        event(
            EventKind::MessageReactionRemoveAll,
            &format!(r#"{{"channel_id":"{TEXT}","message_id":"{message}","guild_id":"{GUILD}"}}"#),
        )
    };
    let Some(crate::OldValue::Message(old)) = cache.old_value(&remove_all(1), None) else {
        panic!("no old message");
    };
    assert_eq!(old.reactions.len(), 1, "only the custom emoji is left");
    assert!(
        cache.old_value(&remove_all(2), None).is_none(),
        "not cached"
    );
}

/// The messages' time, plus `secs`.
fn after(secs: u64) -> Wall {
    let sent = Timestamp::parse("2017-07-11T17:27:07.299000+00:00").unwrap();
    sent.to_wall().saturating_add(Duration::from_secs(secs))
}

#[test]
fn messages_leave_at_their_maximum_age() {
    let cache = messages(Lru(10).max_age(Duration::from_secs(600)).keep(|_| true));
    let (_, interval) = cache
        .sweepers()
        .into_iter()
        .find(|(sweeper, _)| *sweeper == crate::Sweeper::Messages)
        .unwrap();
    assert_eq!(interval, Duration::from_secs(60), "a tenth of the age");

    create(&cache, 1, TEXT);
    assert_eq!(cache.sweep(crate::Sweeper::Messages, after(599)), 0);
    assert!(cache.message(id(1)).is_some());
    assert_eq!(cache.sweep(crate::Sweeper::Messages, after(600)), 1);
    assert!(cache.message(id(1)).is_none());
    assert!(cache.channel_messages(channel(TEXT), 10).is_empty());
    assert_eq!(cache.evictions(CacheResource::Messages), 1);
}

#[test]
fn only_wanted_messages_enter_and_stay() {
    let wanted = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let ask = Arc::clone(&wanted);
    let cache = messages(Lru(10).only(move |message| {
        &*message.content != "secret" && ask.load(std::sync::atomic::Ordering::Relaxed)
    }));
    create(&cache, 1, TEXT);
    create(&cache, 2, TEXT);
    cache.apply(&event(
        EventKind::MessageCreate,
        &message_json(3, TEXT, "secret", ""),
    ));
    assert_eq!(ids(&cache.channel_messages(channel(TEXT), 10)), [2, 1]);
    // An edit can make a message unwanted.
    cache.apply(&event(
        EventKind::MessageUpdate,
        &message_json(1, TEXT, "secret", ""),
    ));
    assert_eq!(ids(&cache.channel_messages(channel(TEXT), 10)), [2]);
    // And so can a setting, at the next sweep.
    wanted.store(false, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(cache.sweep(crate::Sweeper::Messages, after(0)), 1);
    assert_eq!(cache.message_count(), 0);
}

#[test]
fn a_message_keeps_the_roles_of_its_author() {
    let cache = messages(Lru(10));
    let member =
        r#","member":{"roles":["5","6"],"deaf":false,"mute":false,"flags":0,"joined_at":null}"#;
    cache.apply(&event(
        EventKind::MessageCreate,
        &message_json(1, TEXT, "Hallo", member),
    ));
    let roles = |cache: &Cache| -> Vec<u64> {
        let message = cache.message(id(1)).unwrap();
        message
            .author_roles()
            .iter()
            .map(|role| role.get())
            .collect()
    };
    assert_eq!(roles(&cache), [5, 6]);
    cache.apply(&event(
        EventKind::MessageUpdate,
        &message_json(1, TEXT, "Hallo!", ""),
    ));
    assert_eq!(roles(&cache), [5, 6], "kept when the event leaves them out");
}

/// The weight of a message with the extra JSON fields `extra`.
fn weight(extra: &str) -> usize {
    let cache = messages(Lru(10));
    let json = message_json(1, TEXT, "", "");
    let json = extra
        .split(';')
        .filter(|part| !part.is_empty())
        .fold(json, |json, part| {
            let name = part.split(':').next().unwrap();
            let empty = format!("{name}:[]");
            if json.contains(&empty) {
                json.replacen(&empty, part, 1)
            } else {
                json.replacen(r#""tts":false"#, &format!(r#""tts":false,{part}"#), 1)
            }
        });
    cache.apply(&event(EventKind::MessageCreate, &json));
    cache.message(id(1)).unwrap().weight as usize
}

#[test]
fn the_weight_of_a_message_counts_the_text_of_its_parts() {
    let long = "x".repeat(4000);
    let plain = weight("");
    let embed = weight(&format!(r#""embeds":[{{"description":"{long}"}}]"#));
    assert!(embed > plain + 4000, "{embed} against {plain}");
    let fields = weight(&format!(
        r#""embeds":[{{"fields":[{{"name":"a","value":"{}"}},{{"name":"b","value":"{}"}}]}}]"#,
        &long[..1000],
        &long[..1000]
    ));
    assert!(fields > plain + 2000, "{fields} against {plain}");
    // A layout with its text two levels down.
    let container = weight(&format!(
        r#""components":[{{"type":17,"id":1,"spoiler":false,"components":[{{"type":10,"id":2,"content":"{long}"}}]}}]"#
    ));
    assert!(container > plain + 4000, "{container} against {plain}");
    let forward = weight(&format!(
        r#""message_snapshots":[{{"message":{{"type":0,"content":"{long}","timestamp":"2017-07-11T17:27:07.299000+00:00","edited_timestamp":null,"flags":0,"mentions":[],"mention_roles":[],"attachments":[],"embeds":[],"components":[]}}}}]"#
    ));
    assert!(forward > plain + 4000, "{forward} against {plain}");
}

#[test]
fn a_changed_sweeper_never_runs_less_often_than_max_age_needs() {
    use rda_base::time::{hours, mins};
    let interval = |policy: MessagePolicy, sweep: crate::Sweep| {
        let policy = CachePolicy::default()
            .messages(policy)
            .sweep(CacheResource::Messages, sweep);
        Cache::with_policy(policy)
            .sweepers()
            .into_iter()
            .find(|(sweeper, _)| *sweeper == crate::Sweeper::Messages)
            .map(|(_, interval)| interval)
    };
    let aged = || MessagePolicy::lru(500).max_age(hours(1));
    assert_eq!(
        interval(aged(), crate::Sweep::every(hours(6))),
        Some(mins(6))
    );
    assert_eq!(
        interval(aged(), crate::Sweep::every(mins(2))),
        Some(mins(2))
    );
    assert_eq!(interval(aged(), crate::Sweep::off()), Some(mins(6)));
    let plain = || MessagePolicy::lru(500);
    assert_eq!(
        interval(plain(), crate::Sweep::every(hours(6))),
        Some(hours(6))
    );
    assert_eq!(interval(plain(), crate::Sweep::off()), None);
}
