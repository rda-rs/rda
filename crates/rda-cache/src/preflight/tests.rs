use rda_base::time::Wall;
use rda_model::gateway::{DispatchEvent, EventKind};
use rda_model::id::{ChannelId, GuildId, RoleId, UserId};
use rda_model::permissions::moderation::{ModerationAction, ModerationBlock};
use rda_model::permissions::preflight::{
    ChannelAction, MemberAction, Obstacle, RoleAction, Target,
};
use rda_model::permissions::{MemberView, Permissions, Preflight, UnknownReason};

use crate::Cache;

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
