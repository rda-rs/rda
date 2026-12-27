use rda_base::time::Wall;
use rda_model::gateway::{DispatchEvent, EventKind};
use rda_model::id::{ChannelId, GuildId, RoleId, UserId};
use rda_model::permissions::moderation::{ModerationAction, ModerationBlock};
use rda_model::permissions::preflight::{
    ChannelAction, MemberAction, Obstacle, RoleAction, Target,
};
use rda_model::permissions::{MemberView, Permissions, Preflight, UnknownReason};

use crate::{Cache, RoleBlock};

const GUILD: u64 = 197_038_439_483_310_086;
const TEXT: u64 = 41_771_983_423_143_937;
const THREAD: u64 = 41_771_983_423_143_939;
const HIDDEN: u64 = 5_000;
const BOT: u64 = 80_351_110_224_678_912;
const BOT_ROLE: u64 = 20;
const MOD: u64 = 30;
const FIXTURE: &str = include_str!("../../../rda-model/tests/fixtures/guild_create.json");

fn event(kind: EventKind, json: &str) -> DispatchEvent {
    DispatchEvent::from_json(kind, &mut json.as_bytes().to_vec()).unwrap()
}

fn role(id: u64, position: i64, name: &str, permissions: Permissions) -> String {
    format!(
        r#"{{"id":"{id}","name":"{name}","color":0,"colors":{{"primary_color":0,"secondary_color":null,"tertiary_color":null}},"hoist":false,"position":{position},"permissions":"{}","managed":false,"mentionable":false,"flags":0}}"#,
        permissions.bits()
    )
}

fn ready() -> String {
    format!(
        r#"{{"v":10,"session_id":"s","resume_gateway_url":"wss://x","guilds":[{{"id":"{GUILD}","unavailable":true}}],"user":{{"id":"{BOT}","username":"bot","discriminator":"0","global_name":null,"avatar":null}},"application":{{"id":"1","flags":0}}}}"#
    )
}

/// The fixture guild, owned by someone else, where the bot (the fixture's
/// only member) has the "Bot" role (ban, manage roles) below "Mod".
fn guild_json() -> String {
    let roles = [
        role(
            GUILD,
            0,
            "@everyone",
            Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES,
        ),
        role(
            BOT_ROLE,
            1,
            "Bot",
            Permissions::BAN_MEMBERS | Permissions::MANAGE_ROLES,
        ),
        role(MOD, 2, "Mod", Permissions::empty()),
    ];
    let json = FIXTURE
        .replace(r#""owner_id": "80351110224678912""#, r#""owner_id": "1""#)
        .replacen(
            "\n  \"roles\": [],",
            &format!("\n  \"roles\": [{}],", roles.join(",")),
            1,
        )
        .replacen(
            r#""roles": [], "joined_at""#,
            &format!(r#""roles": ["{BOT_ROLE}"], "joined_at""#),
            1,
        );
    assert!(
        json.contains(&format!(r#""roles": ["{BOT_ROLE}"]"#)),
        "the fixture's member moved"
    );
    json
}

fn cache() -> Cache {
    let cache = Cache::new();
    cache.apply(&event(EventKind::Ready, &ready()));
    cache.apply(&event(EventKind::GuildCreate, &guild_json()));
    cache
}

fn guild() -> GuildId {
    GuildId::new(GUILD).unwrap()
}

fn now() -> Wall {
    Wall::from_unix_millis(0)
}

#[test]
fn member_checks_read_the_bots_cached_roles() {
    let cache = cache();
    let mods = [RoleId::new(MOD).unwrap()];
    let target = MemberView::new(UserId::new(7).unwrap(), &mods);
    let result = cache.preflight_member(guild(), Target::Member(target), MemberAction::Ban, now());
    assert_eq!(
        result.denial().unwrap().to_string(),
        "target member's highest role 'Mod' is above the bot's highest role 'Bot'"
    );
    let plain = MemberView::new(UserId::new(7).unwrap(), &[]);
    assert!(
        cache
            .preflight_member(guild(), Target::Member(plain), MemberAction::Ban, now())
            .is_allowed()
    );
    // Only the bot's membership is cached: an unknown target stays unknown.
    assert_eq!(
        cache.preflight_member(
            guild(),
            Target::Unknown(UserId::new(7).unwrap()),
            MemberAction::Ban,
            now()
        ),
        Preflight::Unknown(UnknownReason::MemberMissing)
    );
    // ... unless a permission is missing anyway.
    assert_eq!(
        cache
            .preflight_member(
                guild(),
                Target::Unknown(UserId::new(7).unwrap()),
                MemberAction::Kick,
                now()
            )
            .denial()
            .unwrap()
            .to_string(),
        "Kick Members missing"
    );
    let owner = cache.preflight_member(
        guild(),
        Target::Unknown(UserId::new(1).unwrap()),
        MemberAction::Ban,
        now(),
    );
    assert_eq!(
        owner.denial().unwrap().obstacle(),
        Some(&Obstacle::TargetIsOwner)
    );
}

#[test]
fn role_and_channel_checks_use_the_cache() {
    let cache = cache();
    let mod_role = RoleId::new(MOD).unwrap();
    assert!(
        cache
            .preflight_role(guild(), mod_role, RoleAction::Assign, now())
            .is_denied()
    );
    assert!(
        cache
            .preflight_role(guild(), guild().cast(), RoleAction::Edit, now())
            .is_allowed()
    );

    let text = ChannelId::new(TEXT).unwrap();
    assert!(
        cache
            .preflight_channel(None, text, ChannelAction::SendMessage, now())
            .is_allowed(),
        "the guild is found from the channel"
    );
    assert_eq!(
        cache
            .preflight_channel(
                Some(guild()),
                text,
                ChannelAction::Require(Permissions::PIN_MESSAGES),
                now()
            )
            .denial()
            .unwrap()
            .to_string(),
        format!("Pin Messages missing in <#{TEXT}>")
    );
    let thread = ChannelId::new(THREAD).unwrap();
    assert_eq!(cache.guild_of_channel(thread), Some(guild()));
    assert_eq!(
        cache
            .preflight_channel(None, thread, ChannelAction::SendMessage, now())
            .denial()
            .unwrap()
            .missing(),
        Permissions::SEND_MESSAGES_IN_THREADS
    );
    assert_eq!(
        cache.preflight_channel(
            None,
            ChannelId::new(9).unwrap(),
            ChannelAction::SendMessage,
            now()
        ),
        Preflight::Unknown(UnknownReason::ChannelMissing)
    );
}

#[test]
fn obfuscated_channels_and_unready_guilds_are_unknown() {
    let cache = cache();
    cache.apply(&event(
        EventKind::ChannelCreate,
        &format!(
            r#"{{"id":"{HIDDEN}","guild_id":"{GUILD}","name":"c","type":0,"position":1,"permission_overwrites":[],"flags":{}}}"#,
            1 << 17
        ),
    ));
    let hidden = cache.preflight_channel(
        Some(guild()),
        ChannelId::new(HIDDEN).unwrap(),
        ChannelAction::SendMessage,
        now(),
    );
    assert_eq!(hidden, Preflight::Unknown(UnknownReason::Obfuscated));

    cache.mark_suspect(guild());
    assert_eq!(
        cache.preflight_role(
            guild(),
            RoleId::new(MOD).unwrap(),
            RoleAction::Assign,
            now()
        ),
        Preflight::Unknown(UnknownReason::GuildNotReady)
    );

    let empty = Cache::new();
    empty.apply(&event(EventKind::GuildCreate, &guild_json()));
    assert_eq!(
        empty.preflight_role(
            guild(),
            RoleId::new(MOD).unwrap(),
            RoleAction::Assign,
            now()
        ),
        Preflight::Unknown(UnknownReason::MemberMissing),
        "without READY the bot's membership is not known"
    );
}

#[test]
fn a_remembered_channel_guild_is_checked_again() {
    let cache = cache();
    let text = ChannelId::new(TEXT).unwrap();
    assert_eq!(cache.guild_of_channel(text), Some(guild()));
    assert_eq!(cache.guild_of_channel(text), Some(guild()), "from the hint");
    cache.apply(&event(
        EventKind::ChannelDelete,
        &format!(
            r#"{{"id":"{TEXT}","guild_id":"{GUILD}","name":"c","type":0,"position":0,"permission_overwrites":[]}}"#
        ),
    ));
    assert_eq!(
        cache.guild_of_channel(text),
        None,
        "a stale hint is not trusted"
    );
}

#[test]
fn moderation_reads_the_bots_cached_membership() {
    let cache = cache();
    let mods = [RoleId::new(MOD).unwrap()];
    let moderator = MemberView::new(UserId::new(8).unwrap(), &mods);
    let plain = MemberView::new(UserId::new(7).unwrap(), &[]);
    assert_eq!(
        cache.moderation_by_bot(guild(), &plain, ModerationAction::Ban, now()),
        Ok(None)
    );
    // The bot has Ban Members but not Kick Members.
    assert_eq!(
        cache.moderation_by_bot(guild(), &plain, ModerationAction::Kick, now()),
        Ok(Some(ModerationBlock::MissingPermission(
            Permissions::KICK_MEMBERS
        )))
    );
    let above = cache
        .moderation_by_bot(guild(), &moderator, ModerationAction::Ban, now())
        .unwrap()
        .unwrap();
    assert!(matches!(above, ModerationBlock::RoleHierarchy { .. }));
    let bot = MemberView::new(UserId::new(BOT).unwrap(), &[]);
    assert_eq!(
        cache.moderation_by_bot(guild(), &bot, ModerationAction::Ban, now()),
        Ok(Some(ModerationBlock::TargetIsSelf))
    );
    let owner = MemberView::new(UserId::new(1).unwrap(), &[]);
    assert_eq!(
        cache.moderation_by_bot(guild(), &owner, ModerationAction::Ban, now()),
        Ok(Some(ModerationBlock::TargetIsOwner))
    );
    // A moderator's own roles: Mod has no permissions.
    assert_eq!(
        cache.moderation_by(guild(), &moderator, &plain, ModerationAction::Manage, now()),
        Ok(None)
    );
    assert_eq!(
        cache.moderation_by(guild(), &moderator, &plain, ModerationAction::Ban, now()),
        Ok(Some(ModerationBlock::MissingPermission(
            Permissions::BAN_MEMBERS
        )))
    );
}

#[test]
fn moderation_without_the_guild_or_the_bot_is_unknown() {
    let plain = MemberView::new(UserId::new(7).unwrap(), &[]);
    let empty = Cache::new();
    assert_eq!(
        empty.moderation_by_bot(guild(), &plain, ModerationAction::Ban, now()),
        Err(UnknownReason::GuildNotReady)
    );
    assert_eq!(
        empty.moderation_by(guild(), &plain, &plain, ModerationAction::Ban, now()),
        Err(UnknownReason::GuildNotReady)
    );
    // The guild without a READY: the bot's user ID is not known.
    let anonymous = Cache::new();
    anonymous.apply(&event(EventKind::GuildCreate, &guild_json()));
    assert_eq!(
        anonymous.moderation_by_bot(guild(), &plain, ModerationAction::Ban, now()),
        Err(UnknownReason::MemberMissing)
    );
}

#[test]
fn a_role_is_given_only_by_those_above_it() {
    let cache = cache();
    let id = |id| RoleId::new(id).unwrap();
    let by_bot = |role| cache.role_block_for_bot(guild(), id(role), now()).unwrap();
    assert_eq!(by_bot(GUILD), Some(RoleBlock::Managed), "@everyone");
    assert_eq!(by_bot(99), Some(RoleBlock::Unknown));
    assert_eq!(by_bot(BOT_ROLE), Some(RoleBlock::RoleHierarchy), "its own");
    assert_eq!(by_bot(MOD), Some(RoleBlock::RoleHierarchy));

    // "Mod" may not manage roles at all; with the bot's role as well, it may
    // give what is below, but not what has more permissions.
    let by = |user, roles: &[u64], role| {
        let roles: Vec<_> = roles.iter().map(|role| id(*role)).collect();
        let member = MemberView::new(UserId::new(user).unwrap(), &roles);
        cache
            .role_block_for(guild(), &member, id(role), now())
            .unwrap()
    };
    assert_eq!(by(7, &[MOD], BOT_ROLE), Some(RoleBlock::MissingPermission));
    assert_eq!(by(7, &[MOD, BOT_ROLE], BOT_ROLE), None);
    assert_eq!(by(1, &[], MOD), None, "the owner gives every role");

    // The same from a guild that is not in the cache.
    let whole = cache.guild(guild()).unwrap().structure();
    let whole = whole.to_guild().unwrap();
    let bot = [id(BOT_ROLE)];
    let bot = MemberView::new(UserId::new(BOT).unwrap(), &bot);
    let nobody = MemberView::new(UserId::new(7).unwrap(), &[]);
    for role in [GUILD, 99, BOT_ROLE, MOD].map(id) {
        assert_eq!(
            RoleBlock::in_guild_for_bot(&whole, &bot, role, now()).unwrap(),
            by_bot(role.get())
        );
        assert_eq!(
            RoleBlock::in_guild_for(&whole, &nobody, role, now()).unwrap(),
            by(7, &[], role.get())
        );
    }
}

#[test]
fn a_role_with_more_permissions_than_the_member_has_is_named() {
    let low = role(
        40,
        1,
        "Low",
        Permissions::MANAGE_CHANNELS | Permissions::MANAGE_ROLES,
    );
    let staff = role(41, 3, "Staff", Permissions::MANAGE_ROLES);
    let json = guild_json().replacen(r#"[{"id""#, &format!(r#"[{low},{staff},{{"id""#), 1);
    let cache = Cache::new();
    cache.apply(&event(EventKind::Ready, &ready()));
    cache.apply(&event(EventKind::GuildCreate, &json));
    let roles = [RoleId::new(41).unwrap()];
    let member = MemberView::new(UserId::new(7).unwrap(), &roles);
    let block = cache.role_block_for(guild(), &member, RoleId::new(40).unwrap(), now());
    let block = block.unwrap().unwrap();
    assert_eq!(block, RoleBlock::GrantsMore(Permissions::MANAGE_CHANNELS));
    assert_eq!(
        block.to_string(),
        "the role has permissions they lack: Manage Channels"
    );
}

#[test]
fn an_administrator_gives_a_role_with_a_permission_nobody_knows_yet() {
    let new = Permissions::from_bits_retain(1 << 62) | Permissions::SEND_MESSAGES;
    let low = role(40, 1, "Low", new);
    let admin = role(41, 3, "Admin", Permissions::ADMINISTRATOR);
    let staff = role(
        42,
        3,
        "Staff",
        Permissions::MANAGE_ROLES | Permissions::SEND_MESSAGES,
    );
    let json = guild_json().replacen(r#"[{"id""#, &format!(r#"[{low},{admin},{staff},{{"id""#), 1);
    let cache = Cache::new();
    cache.apply(&event(EventKind::Ready, &ready()));
    cache.apply(&event(EventKind::GuildCreate, &json));
    let block = |with: u64| {
        let roles = [RoleId::new(with).unwrap()];
        let member = MemberView::new(UserId::new(7).unwrap(), &roles);
        cache
            .role_block_for(guild(), &member, RoleId::new(40).unwrap(), now())
            .unwrap()
    };
    assert_eq!(block(41), None, "an administrator has every permission");
    assert!(matches!(block(42), Some(RoleBlock::GrantsMore(_))));
}

#[test]
fn permissions_in_the_whole_guild_need_no_channel() {
    let cache = cache();
    let bot = cache.bot_permissions(guild(), now()).unwrap();
    assert!(bot.contains(Permissions::BAN_MEMBERS | Permissions::VIEW_CHANNEL));
    assert!(!bot.contains(Permissions::VIEW_AUDIT_LOG));
    let owner = MemberView::new(UserId::new(1).unwrap(), &[]);
    let owner = cache.permissions(guild(), &owner, now()).unwrap();
    assert_eq!(owner, Permissions::all());
    assert_eq!(
        Cache::new().bot_permissions(guild(), now()),
        Err(UnknownReason::GuildNotReady)
    );
}

thread_local! {
    /// How often this test's cache looked through every guild for a
    /// channel.
    pub(super) static SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[test]
fn an_unknown_channel_is_looked_for_once_until_a_channel_is_added() {
    let cache = cache();
    let dm = ChannelId::new(900).unwrap();
    SCANS.set(0);
    for _ in 0..5 {
        assert_eq!(cache.guild_of_channel(dm), None);
    }
    assert_eq!(SCANS.get(), 1, "the miss is remembered");

    // Events that add no channel do not make it look again.
    cache.apply(&event(
        EventKind::ChannelUpdate,
        &format!(
            r#"{{"id":"{TEXT}","guild_id":"{GUILD}","name":"renamed","type":0,"position":0,"permission_overwrites":[]}}"#
        ),
    ));
    assert_eq!(cache.guild_of_channel(dm), None);
    assert_eq!(SCANS.get(), 1);

    let created = |id: u64| {
        format!(
            r#"{{"id":"{id}","guild_id":"{GUILD}","name":"c","type":0,"position":0,"permission_overwrites":[]}}"#
        )
    };
    cache.apply(&event(EventKind::ChannelCreate, &created(900)));
    assert_eq!(cache.guild_of_channel(dm), Some(guild()));

    // An update of a channel the cache missed adds it too.
    let missed = ChannelId::new(901).unwrap();
    assert_eq!(cache.guild_of_channel(missed), None);
    cache.apply(&event(EventKind::ChannelUpdate, &created(901)));
    assert_eq!(cache.guild_of_channel(missed), Some(guild()));

    // And so does a whole guild.
    let text = ChannelId::new(TEXT).unwrap();
    let late = Cache::new();
    assert_eq!(late.guild_of_channel(text), None);
    late.apply(&event(EventKind::GuildCreate, &guild_json()));
    assert_eq!(late.guild_of_channel(text), Some(guild()));
}

#[cfg(feature = "snapshot")]
#[test]
fn a_restored_snapshot_ends_the_remembered_misses() {
    let bytes = cache().snapshot(0, 1).encode();
    let restored = Cache::new();
    let text = ChannelId::new(TEXT).unwrap();
    assert_eq!(restored.guild_of_channel(text), None);
    restored.restore(&bytes, 0, 1).unwrap();
    assert_eq!(restored.guild_of_channel(text), Some(guild()));
}

#[test]
fn deleting_a_role_of_the_bot_keeps_the_hierarchy_checks_working() {
    let extra = 40;
    let json = guild_json()
        .replacen(
            r#""roles": [{"id""#,
            &format!(
                r#""roles": [{},{{"id""#,
                role(extra, 1, "Extra", Permissions::empty())
            ),
            1,
        )
        .replace(
            &format!(r#""roles": ["{BOT_ROLE}"]"#),
            &format!(r#""roles": ["{BOT_ROLE}","{extra}"]"#),
        );
    let cache = Cache::new();
    cache.apply(&event(EventKind::Ready, &ready()));
    cache.apply(&event(EventKind::GuildCreate, &json));
    let bot = || cache.current_member(guild()).unwrap();
    assert_eq!(bot().roles.len(), 2);
    cache.apply(&event(
        EventKind::GuildRoleDelete,
        &format!(r#"{{"guild_id":"{GUILD}","role_id":"{extra}"}}"#),
    ));
    assert_eq!(*bot().roles, [RoleId::new(BOT_ROLE).unwrap()]);

    let plain = MemberView::new(UserId::new(7).unwrap(), &[]);
    let blocked = cache.moderation_by_bot(guild(), &plain, ModerationAction::Ban, now());
    assert_eq!(blocked, Ok(None));

    // A moderator whose roles still name the deleted one is judged too.
    let roles = [RoleId::new(MOD).unwrap(), RoleId::new(extra).unwrap()];
    let actor = MemberView::new(UserId::new(8).unwrap(), &roles);
    let blocked = cache.moderation_by(guild(), &actor, &plain, ModerationAction::Manage, now());
    assert_eq!(blocked, Ok(None));
}
