//! Member counts, and who sees which channel.

use super::*;

const VIEW: u64 = 1 << 10;
const ADMIN: u64 = 1 << 3;
const FROM: u64 = 601;
const TO: u64 = 602;
/// Roles: one that nothing mentions, and two for the overwrites.
const PLAIN: u64 = 701;
const A: u64 = 702;
const B: u64 = 703;

/// An overwrite of a role (`"0"`) or member (`"1"`) that shows or hides a
/// channel.
fn overwrite(kind: u8, id: u64, shows: bool) -> String {
    let (allow, deny) = if shows { (VIEW, 0) } else { (0, VIEW) };
    format!(r#"{{"id":"{id}","type":{kind},"allow":"{allow}","deny":"{deny}"}}"#)
}

fn channel_with(id: u64, extra: &str, overwrites: &[String]) -> String {
    format!(
        r#"{{"id":"{id}","guild_id":"{GUILD}","name":"c","type":0,"position":1,"permission_overwrites":[{}],"flags":0{extra}}}"#,
        overwrites.join(",")
    )
}

/// A cache whose @everyone has `everyone`, with the two channels.
fn server(everyone: u64, from: &[String], to: &[String]) -> Cache {
    let cache = Cache::with_policy(CachePolicy::default().members(MemberPolicy::all()));
    let roles = [
        role(GUILD, everyone),
        role(PLAIN, 0),
        role(A, 0),
        role(B, 0),
        role(704, ADMIN),
    ];
    let json = FIXTURE.replacen(
        "\n  \"roles\": [],",
        &format!("\n  \"roles\": [{}],", roles.join(",")),
        1,
    );
    cache.apply(&event(EventKind::GuildCreate, &json));
    for (id, overwrites) in [(FROM, from), (TO, to)] {
        cache.apply(&event(
            EventKind::ChannelCreate,
            &channel_with(id, "", overwrites),
        ));
    }
    cache
}

fn shown(cache: &Cache) -> Result<bool, UnknownReason> {
    cache.said_in(guild_id(), id(FROM)).may_show_in(id(TO))
}

fn id(id: u64) -> ChannelId {
    ChannelId::new(id).unwrap()
}

#[test]
fn members_who_join_and_leave_are_counted() {
    let cache = cache();
    let count = || cache.guild(guild_id()).unwrap().member_count();
    assert_eq!(count(), Some(1), "from GUILD_CREATE");
    cache.apply(&member_add(GUILD, 5, "null"));
    cache.apply(&member_add(GUILD, 6, "null"));
    assert_eq!(count(), Some(3), "also members the policy does not keep");
    cache.apply(&member_remove(GUILD, 5));
    assert_eq!(count(), Some(2));
}

#[test]
fn a_role_shows_what_it_alone_allows() {
    let cache = server(
        VIEW,
        &[overwrite(0, GUILD, false), overwrite(0, A, true)],
        &[],
    );
    let sees = |role: u64, channel: u64| {
        cache
            .role_permissions_in(guild_id(), RoleId::new(role).unwrap(), id(channel))
            .contains(Permissions::VIEW_CHANNEL)
    };
    assert_eq!(sees(GUILD, FROM), Some(false));
    assert_eq!(sees(A, FROM), Some(true));
    assert_eq!(sees(B, FROM), Some(false));
    assert_eq!(sees(B, TO), Some(true));
    assert_eq!(sees(B, 999), None);
}

#[test]
fn a_channel_is_shown_only_where_no_more_people_see_it() {
    let hidden = [overwrite(0, GUILD, false)];
    let staff = [overwrite(0, GUILD, false), overwrite(0, A, true)];
    let both = [
        overwrite(0, GUILD, false),
        overwrite(0, A, true),
        overwrite(0, B, true),
    ];
    let check = |from: &[String], to: &[String]| shown(&server(VIEW, from, to)).unwrap();
    assert!(check(&[], &[]));
    assert!(check(&[], &staff));
    assert!(check(&staff, &staff));
    assert!(check(&both, &staff));
    assert!(check(&hidden, &hidden));
    assert!(!check(&staff, &[]));
    assert!(!check(&staff, &both));
    // An administrator is @everyone here.
    assert!(shown(&server(ADMIN, &hidden, &[])).unwrap());
}

#[test]
fn roles_count_together() {
    // Whoever has only B sees neither, whoever has only A sees both; with
    // both, A's overwrite wins in one channel and B's in the other.
    let from = [overwrite(0, B, false)];
    let to = [overwrite(0, B, false), overwrite(0, A, true)];
    let cache = server(VIEW, &from, &to);
    let sees = |role: u64, channel: u64| {
        cache
            .role_permissions_in(guild_id(), RoleId::new(role).unwrap(), id(channel))
            .contains(Permissions::VIEW_CHANNEL)
            .unwrap()
    };
    for role in [GUILD, PLAIN, A, B] {
        assert_eq!(sees(role, FROM), sees(role, TO), "{role}");
    }
    assert_eq!(shown(&cache), Ok(false));
}

#[test]
fn single_members_count_too() {
    // Someone who is not cached may be anyone.
    let hides = [overwrite(1, 5, false)];
    assert_eq!(shown(&server(VIEW, &hides, &[])), Ok(false));
    assert_eq!(shown(&server(VIEW, &hides, &hides)), Ok(true));
    let hidden = [overwrite(0, GUILD, false)];
    let invited = [overwrite(0, GUILD, false), overwrite(1, 5, true)];
    let cache = server(VIEW, &hidden, &invited);
    assert_eq!(shown(&cache), Ok(false));
    // The member is an administrator: they see everything.
    let admin = format!(
        r#"{{"guild_id":"{GUILD}","roles":["704"],"user":{},"nick":null,"avatar":null,"premium_since":null,"joined_at":"2026-01-02T03:04:05.678+00:00","pending":false,"deaf":false,"mute":false,"flags":0}}"#,
        user_json(5)
    );
    cache.apply(&event(EventKind::GuildMemberAdd, &admin));
    assert_eq!(shown(&cache), Ok(true));
}

#[test]
fn age_restricted_and_unknown_channels_are_not_shown() {
    let cache = server(VIEW, &[], &[]);
    let restrict = |channel| {
        cache.apply(&event(
            EventKind::ChannelUpdate,
            &channel_with(channel, r#","nsfw":true"#, &[]),
        ));
    };
    restrict(FROM);
    assert_eq!(shown(&cache), Ok(false));
    restrict(TO);
    assert_eq!(shown(&cache), Ok(true));
    let missing = cache.said_in(guild_id(), id(999)).may_show_in(id(TO));
    assert_eq!(missing, Err(UnknownReason::ChannelMissing));
}
