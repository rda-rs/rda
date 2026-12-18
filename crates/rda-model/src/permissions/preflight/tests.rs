use std::collections::HashMap;

use super::*;
use crate::channel::{ChannelPermissionOverwrite, ChannelType, PermissionOverwriteType};
use crate::id::GuildId;
use crate::permissions::VisibleChannel;
use crate::timestamp::Timestamp;

const GUILD: u64 = 1;
const OWNER: u64 = 2;
const BOT: u64 = 3;
const USER: u64 = 4;
// Roles, lowest to highest: Member (pos 1), Bot (pos 2), Peer (pos 2, higher
// ID than Bot, so below it), Mod (pos 3), Admin (pos 4).
const MEMBER: u64 = 10;
const BOT_ROLE: u64 = 20;
const PEER: u64 = 21;
const MOD: u64 = 30;
const ADMIN: u64 = 40;
const GHOST: u64 = 99;
const TEXT: u64 = 100;
const THREAD: u64 = 101;
const HIDDEN: u64 = 102;
const NO_PINS: u64 = 103;

fn id<M>(value: u64) -> crate::id::Id<M> {
    crate::id::Id::new(value).unwrap()
}

struct Guild {
    owner: u64,
    roles: HashMap<u64, (i64, &'static str, Permissions)>,
    no_pins: Vec<ChannelPermissionOverwrite>,
}

impl GuildView for Guild {
    fn id(&self) -> GuildId {
        id(GUILD)
    }
    fn owner_id(&self) -> Option<UserId> {
        Some(id(self.owner))
    }
    fn role_permissions(&self, role: RoleId) -> Option<Permissions> {
        self.roles.get(&role.get()).map(|role| role.2)
    }
    fn channel(&self, channel: ChannelId) -> Option<ChannelView<'_>> {
        Some(match channel.get() {
            TEXT => ChannelView::Visible(VisibleChannel::new(ChannelType::GuildText, &[])),
            NO_PINS => {
                ChannelView::Visible(VisibleChannel::new(ChannelType::GuildText, &self.no_pins))
            }
            THREAD => ChannelView::Visible(
                VisibleChannel::new(ChannelType::PublicThread, &[]).thread_of(id(TEXT)),
            ),
            HIDDEN => ChannelView::Obfuscated,
            _ => return None,
        })
    }
    fn role(&self, role: RoleId) -> Option<RoleView<'_>> {
        let (position, name, _) = self.roles.get(&role.get())?;
        Some(RoleView::new(role, *position, name))
    }
}

fn guild() -> Guild {
    let everyone = Permissions::VIEW_CHANNEL
        | Permissions::SEND_MESSAGES
        | Permissions::SEND_MESSAGES_IN_THREADS;
    let bot = Permissions::BAN_MEMBERS
        | Permissions::KICK_MEMBERS
        | Permissions::MODERATE_MEMBERS
        | Permissions::MANAGE_ROLES
        | Permissions::PIN_MESSAGES
        | Permissions::CREATE_GUILD_EXPRESSIONS;
    Guild {
        owner: OWNER,
        roles: HashMap::from([
            (GUILD, (0, "@everyone", everyone)),
            (MEMBER, (1, "Member", Permissions::empty())),
            (BOT_ROLE, (2, "Bot", bot)),
            (PEER, (2, "Peer", Permissions::empty())),
            (MOD, (3, "Mod", Permissions::empty())),
            (ADMIN, (4, "Admin", Permissions::ADMINISTRATOR)),
        ]),
        no_pins: vec![ChannelPermissionOverwrite {
            allow: Permissions::empty(),
            deny: Permissions::PIN_MESSAGES,
            id: id(GUILD),
            kind: PermissionOverwriteType::Role,
            extra: None,
        }],
    }
}

fn now() -> Wall {
    Wall::from_unix_millis(1_000_000)
}

const BOT_ROLES: [RoleId; 1] = [RoleId::new(BOT_ROLE).unwrap()];

fn bot() -> MemberView<'static> {
    MemberView::new(id(BOT), &BOT_ROLES)
}

fn member(roles: &[RoleId]) -> MemberView<'_> {
    MemberView::new(id(USER), roles)
}

fn denied(result: &Preflight) -> String {
    result.denial().expect("denied").to_string()
}

#[test]
fn member_actions_follow_the_role_hierarchy() {
    let guild = guild();
    let below = [id(MEMBER)];
    let tied_lower = [id(PEER)];
    let same = [id(BOT_ROLE)];
    let above = [id(MOD)];
    let none: [RoleId; 0] = [];
    let check = |roles: &[RoleId], action| {
        check_member(&guild, &bot(), Target::Member(member(roles)), action, now())
    };
    for action in [MemberAction::Ban, MemberAction::Kick] {
        assert!(check(&below, action).is_allowed());
        assert!(check(&none, action).is_allowed(), "@everyone only");
        assert!(
            check(&tied_lower, action).is_allowed(),
            "same position, higher ID ranks lower"
        );
    }
    assert_eq!(
        denied(&check(&above, MemberAction::Ban)),
        "target member's highest role 'Mod' is above the bot's highest role 'Bot'"
    );
    assert_eq!(
        denied(&check(&same, MemberAction::Kick)),
        "target member's highest role 'Bot' is also the bot's highest role"
    );
    // The bot lacks Manage Nicknames: the permission and the hierarchy are
    // both reported.
    assert_eq!(
        denied(&check(&above, MemberAction::EditNickname)),
        "Manage Nicknames missing; target member's highest role 'Mod' is above the bot's \
         highest role 'Bot'"
    );
    assert_eq!(
        denied(&check(&below, MemberAction::EditNickname)),
        "Manage Nicknames missing"
    );
}

#[test]
fn a_bot_role_with_the_same_position_and_a_higher_id_ranks_lower() {
    let guild = guild();
    let peer_roles = [id(PEER)];
    let bot = MemberView::new(id(BOT), &peer_roles);
    let target = [id(BOT_ROLE)];
    let result = check_member(
        &guild,
        &bot,
        Target::Member(member(&target)),
        MemberAction::Kick,
        now(),
    );
    assert_eq!(
        denied(&result),
        "Kick Members missing; target member's highest role 'Bot' is above the bot's highest \
         role 'Peer'"
    );
}

#[test]
fn the_owner_cannot_be_targeted_and_an_owner_bot_skips_the_hierarchy() {
    let guild = guild();
    let owner = MemberView::new(id(OWNER), &[]);
    for action in [MemberAction::Ban, MemberAction::Kick, MemberAction::Timeout] {
        let result = check_member(&guild, &bot(), Target::Member(owner), action, now());
        assert_eq!(
            result.denial().unwrap().obstacle(),
            Some(&Obstacle::TargetIsOwner)
        );
    }
    // Even unknown roles: the owner is known by ID.
    let result = check_member(
        &guild,
        &bot(),
        Target::Unknown(id(OWNER)),
        MemberAction::Ban,
        now(),
    );
    assert_eq!(denied(&result), "the target member owns the server");

    let owned = Guild {
        owner: BOT,
        ..guild
    };
    let admins = [id(ADMIN)];
    let bot = MemberView::new(id(BOT), &[]);
    let result = check_member(
        &owned,
        &bot,
        Target::Member(member(&admins)),
        MemberAction::Ban,
        now(),
    );
    assert!(
        result.is_allowed(),
        "the owner has every permission and rank"
    );
}

#[test]
fn administrator_grants_permissions_but_not_rank() {
    let mut guild = guild();
    guild
        .roles
        .insert(BOT_ROLE, (2, "Bot", Permissions::ADMINISTRATOR));
    let above = [id(MOD)];
    let below = [id(MEMBER)];
    let result = check_member(
        &guild,
        &bot(),
        Target::Member(member(&above)),
        MemberAction::Ban,
        now(),
    );
    assert_eq!(
        denied(&result),
        "target member's highest role 'Mod' is above the bot's highest role 'Bot'"
    );
    let result = check_member(
        &guild,
        &bot(),
        Target::Member(member(&below)),
        MemberAction::EditNickname,
        now(),
    );
    assert!(result.is_allowed());
}

#[test]
fn administrators_cannot_be_timed_out() {
    let guild = guild();
    let admins = [id(ADMIN)];
    let below = [id(MEMBER)];
    let check = |roles: &[RoleId]| {
        check_member(
            &guild,
            &bot(),
            Target::Member(member(roles)),
            MemberAction::Timeout,
            now(),
        )
    };
    assert_eq!(
        denied(&check(&admins)),
        "the target member has Administrator and cannot be timed out"
    );
    assert!(check(&below).is_allowed());
}

#[test]
fn timeouts_follow_the_role_hierarchy() {
    let guild = guild();
    let below = [id(MEMBER)];
    let same = [id(BOT_ROLE)];
    let above = [id(MOD)];
    let check = |roles: &[RoleId]| {
        check_member(
            &guild,
            &bot(),
            Target::Member(member(roles)),
            MemberAction::Timeout,
            now(),
        )
    };
    assert!(check(&below).is_allowed());
    assert_eq!(
        denied(&check(&above)),
        "target member's highest role 'Mod' is above the bot's highest role 'Bot'"
    );
    assert_eq!(
        denied(&check(&same)),
        "target member's highest role 'Bot' is also the bot's highest role"
    );

    // A bot that owns the guild outranks everyone but administrators.
    let owned = Guild {
        owner: BOT,
        ..guild
    };
    let owner_bot = MemberView::new(id(BOT), &[]);
    let admins = [id(ADMIN)];
    let as_owner = |roles: &[RoleId]| {
        check_member(
            &owned,
            &owner_bot,
            Target::Member(member(roles)),
            MemberAction::Timeout,
            now(),
        )
    };
    assert!(as_owner(&above).is_allowed());
    assert_eq!(
        as_owner(&admins).denial().unwrap().obstacle(),
        Some(&Obstacle::TargetIsAdministrator)
    );
}

#[test]
fn unknown_targets_and_roles_are_unknown_unless_a_permission_is_missing() {
    let guild = guild();
    let unknown = Target::Unknown(id(USER));
    assert_eq!(
        check_member(&guild, &bot(), unknown, MemberAction::Ban, now()),
        Preflight::Unknown(UnknownReason::MemberMissing)
    );
    assert_eq!(
        denied(&check_member(
            &guild,
            &bot(),
            unknown,
            MemberAction::EditNickname,
            now()
        )),
        "Manage Nicknames missing"
    );
    // A user who is not a member can be banned without hierarchy.
    assert!(
        check_member(
            &guild,
            &bot(),
            Target::NotMember(id(USER)),
            MemberAction::Ban,
            now()
        )
        .is_allowed()
    );
    // An unknown role of the bot makes the hierarchy unknown; one of the
    // target is ignored.
    let ghost_bot_roles = [id(BOT_ROLE), id(GHOST)];
    let bot_with_ghost = MemberView::new(id(BOT), &ghost_bot_roles);
    let below = [id(MEMBER), id(GHOST)];
    assert_eq!(
        check_member(
            &guild,
            &bot_with_ghost,
            Target::Member(member(&below)),
            MemberAction::Kick,
            now()
        ),
        Preflight::Unknown(UnknownReason::RolesMissing)
    );
    assert!(
        check_member(
            &guild,
            &bot(),
            Target::Member(member(&below)),
            MemberAction::Kick,
            now()
        )
        .is_allowed()
    );
}

#[test]
fn a_view_without_roles_is_unknown_for_the_hierarchy() {
    struct NoRoles(Guild);
    impl GuildView for NoRoles {
        fn id(&self) -> GuildId {
            self.0.id()
        }
        fn owner_id(&self) -> Option<UserId> {
            self.0.owner_id()
        }
        fn role_permissions(&self, role: RoleId) -> Option<Permissions> {
            self.0.role_permissions(role)
        }
        fn channel(&self, channel: ChannelId) -> Option<ChannelView<'_>> {
            self.0.channel(channel)
        }
    }
    let guild = NoRoles(guild());
    let below = [id(MEMBER)];
    assert_eq!(
        check_member(
            &guild,
            &bot(),
            Target::Member(member(&below)),
            MemberAction::Ban,
            now()
        ),
        Preflight::Unknown(UnknownReason::RolesMissing)
    );
}

#[test]
fn a_timed_out_bot_can_do_almost_nothing() {
    let guild = guild();
    let until = Timestamp::from_unix_millis(2_000_000).unwrap();
    let bot = bot().timed_out_until(Some(until));
    let below = [id(MEMBER)];
    let result = check_member(
        &guild,
        &bot,
        Target::Member(member(&below)),
        MemberAction::Ban,
        now(),
    );
    assert_eq!(denied(&result), "Ban Members missing");
}

#[test]
fn role_actions_need_manage_roles_and_a_lower_role() {
    let guild = guild();
    for action in [
        RoleAction::Assign,
        RoleAction::Remove,
        RoleAction::Edit,
        RoleAction::Delete,
    ] {
        let check = |role: u64| check_role(&guild, &bot(), id(role), action, now());
        assert!(check(MEMBER).is_allowed());
        assert!(check(PEER).is_allowed());
        assert!(check(GUILD).is_allowed(), "@everyone is always lowest");
        assert_eq!(
            denied(&check(MOD)),
            "target role 'Mod' is above the bot's highest role 'Bot'"
        );
        assert_eq!(
            denied(&check(BOT_ROLE)),
            "target role 'Bot' is the bot's highest role"
        );
        assert_eq!(
            check(GHOST),
            Preflight::Unknown(UnknownReason::RolesMissing)
        );
    }
    let plain = MemberView::new(id(BOT), &[]);
    assert_eq!(
        denied(&check_role(
            &guild,
            &plain,
            id(MOD),
            RoleAction::Assign,
            now()
        )),
        "Manage Roles missing; target role 'Mod' is above the bot's highest role '@everyone'"
    );
}

#[test]
fn channel_actions_use_the_channel_permissions() {
    let guild = guild();
    let check = |channel: u64, action| check_channel(&guild, &bot(), id(channel), action, now());
    assert!(check(TEXT, ChannelAction::SendMessage).is_allowed());
    assert!(check(THREAD, ChannelAction::SendMessage).is_allowed());
    let pin = ChannelAction::Require(Permissions::PIN_MESSAGES);
    assert!(check(TEXT, pin).is_allowed());
    assert_eq!(
        denied(&check(NO_PINS, pin)),
        format!("Pin Messages missing in <#{NO_PINS}>")
    );
    assert_eq!(
        denied(&check(
            TEXT,
            ChannelAction::Require(Permissions::MANAGE_MESSAGES | Permissions::MANAGE_THREADS)
        )),
        format!("Manage Messages, Manage Threads missing in <#{TEXT}>")
    );
    let hidden = check(HIDDEN, ChannelAction::SendMessage);
    assert_eq!(hidden, Preflight::Unknown(UnknownReason::Obfuscated));
    assert_eq!(
        UnknownReason::Obfuscated.likely_missing(),
        Some(Permissions::VIEW_CHANNEL)
    );
    assert_eq!(
        check(555, ChannelAction::SendMessage),
        Preflight::Unknown(UnknownReason::ChannelMissing)
    );
}

#[test]
fn the_send_gate_depends_on_the_channel_type() {
    let mut guild = guild();
    guild.roles.insert(
        GUILD,
        (
            0,
            "@everyone",
            Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES,
        ),
    );
    let check = |channel: u64| {
        check_channel(
            &guild,
            &bot(),
            id(channel),
            ChannelAction::SendMessage,
            now(),
        )
    };
    assert!(check(TEXT).is_allowed());
    assert_eq!(
        denied(&check(THREAD)),
        format!("Send Messages In Threads missing in <#{THREAD}>")
    );
}

#[test]
fn creating_expressions_and_events_needs_the_split_permissions() {
    let mut guild = guild();
    let check = |guild: &Guild, action| check_guild(guild, &bot(), action, now());
    assert!(check(&guild, GuildAction::CreateExpression).is_allowed());
    assert_eq!(
        denied(&check(&guild, GuildAction::CreateEvent)),
        "Create Events missing"
    );
    assert!(
        check(
            &guild,
            GuildAction::EditExpression {
                created_by_bot: true
            }
        )
        .is_allowed()
    );
    assert_eq!(
        denied(&check(
            &guild,
            GuildAction::EditExpression {
                created_by_bot: false
            }
        )),
        "Manage Guild Expressions missing"
    );
    // Managing everyone's expressions does not allow creating them.
    guild.roles.insert(
        BOT_ROLE,
        (
            2,
            "Bot",
            Permissions::MANAGE_GUILD_EXPRESSIONS | Permissions::MANAGE_EVENTS,
        ),
    );
    assert_eq!(
        denied(&check(&guild, GuildAction::CreateExpression)),
        "Create Guild Expressions missing"
    );
    assert!(
        check(
            &guild,
            GuildAction::EditEvent {
                created_by_bot: false
            }
        )
        .is_allowed()
    );
    assert_eq!(
        denied(&check(
            &guild,
            GuildAction::Require(Permissions::BAN_MEMBERS | Permissions::MANAGE_GUILD)
        )),
        "Ban Members, Manage Guild missing"
    );
}

#[test]
fn checks_combine_and_unknown_bits_are_named() {
    let denial = Preflight::Denied(Denial::new(Permissions::BAN_MEMBERS, None, None));
    let unknown = Preflight::Unknown(UnknownReason::MemberMissing);
    assert_eq!(Preflight::Allowed.and(unknown.clone()), unknown);
    assert_eq!(unknown.clone().and(denial.clone()), denial);
    assert_eq!(
        Preflight::Allowed.and(Preflight::Allowed),
        Preflight::Allowed
    );
    let renamed = Denial::new(
        Permissions::MODERATE_MEMBERS | Permissions::USE_VAD,
        None,
        None,
    );
    assert_eq!(
        renamed.to_string(),
        "Use Voice Activity, Timeout Members missing",
        "the client's names"
    );
    let odd = Denial::new(Permissions::from_bits_retain(1 << 90), None, None);
    assert_eq!(
        odd.to_string(),
        "unknown permission 0x40000000000000000000000 missing"
    );
}
