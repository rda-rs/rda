//! Old values of events whose payload names what changed without holding
//! its earlier state.

use super::*;

#[test]
fn a_ban_gives_the_member_it_removes() {
    let cache = Cache::with_policy(CachePolicy::default().members(MemberPolicy::all()));
    cache.apply(&event(
        EventKind::GuildCreate,
        &format!(r#"{{"id":"{GUILD}","unavailable":true}}"#),
    ));
    let ban = |user: u64| {
        event(
            EventKind::GuildBanAdd,
            &format!(r#"{{"guild_id":"{GUILD}","user":{}}}"#, user_json(user)),
        )
    };
    cache.apply(&member_add(GUILD, 5, r#""nick""#));
    let Some(OldValue::Member(member)) = cache.old_value(&ban(5), None) else {
        panic!("no banned member");
    };
    assert_eq!(member.nick.as_deref(), Some("nick"));
    cache.apply(&ban(5));
    assert!(
        cache.old_value(&ban(5), None).is_none(),
        "the ban removed the member"
    );
    assert!(cache.old_value(&ban(6), None).is_none(), "never a member");
}

#[test]
fn emoji_and_sticker_updates_give_the_whole_old_list_sorted_by_id() {
    let emoji = |id: u64| {
        format!(
            r#"{{"id":"{id}","name":"e{id}","roles":[],"require_colons":true,"managed":false,"animated":false,"available":true}}"#
        )
    };
    let sticker = |id: u64| {
        format!(
            r#"{{"id":"{id}","name":"s{id}","tags":"x","type":2,"format_type":1,"description":null,"available":true,"guild_id":"{GUILD}"}}"#
        )
    };
    let emojis = |list: &str| {
        event(
            EventKind::GuildEmojisUpdate,
            &format!(r#"{{"guild_id":"{GUILD}","emojis":[{list}]}}"#),
        )
    };
    let stickers = |list: &str| {
        event(
            EventKind::GuildStickersUpdate,
            &format!(r#"{{"guild_id":"{GUILD}","stickers":[{list}]}}"#),
        )
    };

    // A guild without its data has no known list, not an empty one.
    let loading = Cache::new();
    loading.apply(&event(
        EventKind::GuildCreate,
        &format!(r#"{{"id":"{GUILD}","unavailable":true}}"#),
    ));
    assert!(loading.old_value(&emojis(""), None).is_none());
    assert!(loading.old_value(&stickers(""), None).is_none());

    let cache = cache();
    let Some(OldValue::Emojis(old)) = cache.old_value(&emojis(&emoji(12)), None) else {
        panic!("no old emoji list");
    };
    assert!(old.is_empty(), "the fixture has no emojis");
    cache.apply(&emojis(&format!("{},{}", emoji(13), emoji(12))));
    let Some(OldValue::Emojis(old)) = cache.old_value(&emojis(""), None) else {
        panic!("no old emoji list");
    };
    let ids: Vec<u64> = old.iter().map(|emoji| emoji.id.get()).collect();
    assert_eq!(ids, [12, 13]);

    cache.apply(&stickers(&format!("{},{}", sticker(22), sticker(21))));
    let Some(OldValue::Stickers(old)) = cache.old_value(&stickers(""), None) else {
        panic!("no old sticker list");
    };
    let ids: Vec<u64> = old.iter().map(|sticker| sticker.id.get()).collect();
    assert_eq!(ids, [21, 22]);
}

#[test]
fn deleting_a_hidden_channel_gives_its_obfuscated_record() {
    let cache = cache();
    let hidden = channel(TEXT, 1 << 17);
    cache.apply(&event(EventKind::ChannelUpdate, &hidden));
    let delete = event(EventKind::ChannelDelete, &hidden);
    let Some(OldValue::ObfuscatedChannel(old)) = cache.old_value(&delete, None) else {
        panic!("no obfuscated channel");
    };
    assert_eq!(old.id.get(), TEXT);
    assert_eq!(old.position, 1);
    // An update of a hidden channel has no full old value to give.
    assert!(
        cache
            .old_value(&event(EventKind::ChannelUpdate, &hidden), None)
            .is_none()
    );
    cache.apply(&delete);
    assert!(cache.old_value(&delete, None).is_none(), "already deleted");
}
