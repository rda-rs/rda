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
