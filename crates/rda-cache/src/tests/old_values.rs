//! Old values of events whose payload names what changed without holding
//! its earlier state.

use super::*;

/// A cache of every member after READY, its guild still loading.
fn member_cache() -> Cache {
    let cache = Cache::with_policy(CachePolicy::default().members(MemberPolicy::all()));
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    cache
}

/// The old member `event` replaces or removes.
fn old_member(cache: &Cache, event: &DispatchEvent) -> Arc<CachedMember> {
    match cache.old_value(event, None) {
        Some(OldValue::Member(member)) => member,
        other => panic!("no old member but {other:?}"),
    }
}

#[test]
fn a_ban_and_the_leave_after_it_both_give_the_member() {
    let cache = member_cache();
    let ban = |user: u64| {
        event(
            EventKind::GuildBanAdd,
            &format!(r#"{{"guild_id":"{GUILD}","user":{}}}"#, user_json(user)),
        )
    };
    cache.apply(&member_add(GUILD, 5, r#""nick""#));
    assert_eq!(old_member(&cache, &ban(5)).nick.as_deref(), Some("nick"));
    cache.apply(&ban(5));
    let leave = member_remove(GUILD, 5);
    assert_eq!(old_member(&cache, &leave).nick.as_deref(), Some("nick"));
    cache.apply(&leave);
    assert!(cache.old_value(&leave, None).is_none(), "gone");
    assert!(cache.old_value(&ban(6), None).is_none(), "never a member");
}

/// A `GUILD_MEMBER_UPDATE` of user 5 of `guild`, now called `name`.
fn renamed(guild: u64, name: &str) -> DispatchEvent {
    let user = user_json(5).replace(r#""username":"u5""#, &format!(r#""username":"{name}""#));
    event(
        EventKind::GuildMemberUpdate,
        &format!(
            r#"{{"guild_id":"{guild}","roles":[],"user":{user},"nick":null,"avatar":null,"premium_since":null,"pending":false,"deaf":false,"mute":false,"flags":0}}"#
        ),
    )
}

/// A `PRESENCE_UPDATE` that says user 5 is called `name`.
fn seen_as(name: &str) -> DispatchEvent {
    let user = user_json(5).replace(r#""username":"u5""#, &format!(r#""username":"{name}""#));
    event(EventKind::PresenceUpdate, &presence_json(&user, "online"))
}

#[test]
fn an_old_member_keeps_the_user_it_had() {
    let cache = member_cache();
    cache.apply(&member_add(GUILD, 5, "null"));
    let update = renamed(GUILD, "b");
    let old = old_member(&cache, &update);
    cache.apply(&update);
    assert_eq!(&*old.user().username, "u5", "before the update");
    let leave = member_remove(GUILD, 5);
    let old = old_member(&cache, &leave);
    cache.apply(&leave);
    assert_eq!(&*old.user().username, "b");
    // The copy holds no reference to the shared user.
    assert!(cache.user(UserId::new(5).unwrap()).is_none());
}

#[test]
fn a_rename_a_presence_told_first_still_has_its_old_user() {
    let cache = member_cache();
    cache.apply(&member_add(GUILD, 5, "null"));
    let name = |event: &DispatchEvent| old_member(&cache, event).user().username.to_string();

    // Two renames, each told by a presence before its member update.
    cache.apply(&seen_as("b"));
    cache.apply(&seen_as("c"));
    assert_eq!(name(&renamed(GUILD, "b")), "u5");
    cache.apply(&renamed(GUILD, "b"));
    assert_eq!(name(&renamed(GUILD, "c")), "b");
    cache.apply(&renamed(GUILD, "c"));
    // Told once: a later update of the same user changed something else.
    assert_eq!(name(&renamed(GUILD, "c")), "c");

    // A presence without a change after it means nothing for another name.
    cache.apply(&seen_as("d"));
    assert_eq!(name(&renamed(GUILD, "e")), "d");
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
