use std::collections::HashMap;

use super::*;
use crate::id::{ChannelId, GuildId, RoleId, UserId};
use crate::permissions::{ChannelView, RoleView};
use crate::timestamp::Timestamp;

const GUILD: u64 = 1;
const OWNER: u64 = 2;
const BOT: u64 = 3;
const USER: u64 = 4;
const OTHER: u64 = 5;
// Roles, lowest to highest: Member (pos 1), Low Admin (pos 1, higher ID,
// so below Member), Bot (pos 2), Peer (pos 2, higher ID than Bot, so
// below it), Mod (pos 3), Admin (pos 4).
const MEMBER: u64 = 10;
const LOW_ADMIN: u64 = 11;
const BOT_ROLE: u64 = 20;
const PEER: u64 = 21;
const MOD: u64 = 30;
const ADMIN: u64 = 40;
const GHOST: u64 = 99;

fn id<M>(value: u64) -> crate::id::Id<M> {
    crate::id::Id::new(value).unwrap()
}

struct Guild {
    roles: HashMap<u64, (i64, &'static str, Permissions)>,
    all_roles: bool,
}

impl GuildView for Guild {
    fn id(&self) -> GuildId {
        id(GUILD)
    }
    fn owner_id(&self) -> Option<UserId> {
        Some(id(OWNER))
    }
    fn role_permissions(&self, role: RoleId) -> Option<Permissions> {
        self.roles.get(&role.get()).map(|role| role.2)
    }
    fn channel(&self, _: ChannelId) -> Option<ChannelView<'_>> {
        None
    }
    fn role(&self, role: RoleId) -> Option<RoleView<'_>> {
        let (position, name, _) = self.roles.get(&role.get())?;
        Some(RoleView::new(role, *position, name))
    }
    fn has_all_roles(&self) -> bool {
        self.all_roles
    }
}

fn guild() -> Guild {
    let moderation =
        Permissions::BAN_MEMBERS | Permissions::KICK_MEMBERS | Permissions::MODERATE_MEMBERS;
    Guild {
        roles: HashMap::from([
            (GUILD, (0, "@everyone", Permissions::VIEW_CHANNEL)),
            (MEMBER, (1, "Member", Permissions::empty())),
            (LOW_ADMIN, (1, "Low Admin", Permissions::ADMINISTRATOR)),
            (BOT_ROLE, (2, "Bot", moderation)),
            (PEER, (2, "Peer", moderation)),
            (MOD, (3, "Mod", moderation)),
            (ADMIN, (4, "Admin", Permissions::ADMINISTRATOR)),
        ]),
        all_roles: false,
    }
}

fn roles(ids: &[u64]) -> Vec<RoleId> {
    ids.iter().map(|&role| id(role)).collect()
}

/// The answer for `actor` with `actor_roles` doing `action` to `target`
/// with `target_roles`, at time 0.
fn check(
    actor: u64,
    actor_roles: &[u64],
    target: u64,
    target_roles: &[u64],
    action: ModerationAction,
) -> Result<Option<ModerationBlock>, UnknownReason> {
    let actor_roles = roles(actor_roles);
    let target_roles = roles(target_roles);
    check_moderation(
        &guild(),
        &MemberView::new(id(actor), &actor_roles),
        &MemberView::new(id(target), &target_roles),
        action,
        Wall::from_unix_millis(0),
    )
}

fn allowed(actor_roles: &[u64], target_roles: &[u64], action: ModerationAction) -> bool {
    check(BOT, actor_roles, USER, target_roles, action) == Ok(None)
}

fn hierarchy(target: &str, actor: &str) -> ModerationBlock {
    let name = |name: &str| {
        let (&role, _) = guild()
            .roles
            .iter()
            .find(|(_, role)| role.1 == name)
            .map(|(id, role)| (id, role.1))
            .unwrap();
        RoleName {
            id: id(role),
            name: name.to_owned(),
        }
    };
    ModerationBlock::RoleHierarchy {
        target_role: name(target),
        actor_role: name(actor),
    }
}

const ALL: [ModerationAction; 4] = [
    ModerationAction::Kick,
    ModerationAction::Ban,
    ModerationAction::Timeout,
    ModerationAction::Manage,
];

#[test]
fn a_higher_role_allows_every_action() {
    for action in ALL {
        assert!(allowed(&[BOT_ROLE], &[MEMBER], action), "{action:?}");
        assert!(allowed(&[BOT_ROLE], &[], action), "{action:?}");
    }
}

#[test]
fn the_highest_of_several_roles_counts() {
    assert!(allowed(&[MEMBER, MOD], &[BOT_ROLE], ModerationAction::Ban));
    assert_eq!(
        check(
            BOT,
            &[BOT_ROLE],
            USER,
            &[MEMBER, MOD],
            ModerationAction::Ban
        ),
        Ok(Some(hierarchy("Mod", "Bot")))
    );
}

#[test]
fn a_lower_role_blocks_every_action() {
    for action in ALL {
        assert_eq!(
            check(BOT, &[BOT_ROLE], USER, &[MOD], action),
            Ok(Some(hierarchy("Mod", "Bot"))),
            "{action:?}"
        );
    }
}

#[test]
fn the_same_highest_role_blocks() {
    let block = check(BOT, &[MOD], USER, &[MOD], ModerationAction::Kick)
        .unwrap()
        .unwrap();
    assert_eq!(block, hierarchy("Mod", "Mod"));
    assert_eq!(
        block.to_string(),
        "the target member's highest role 'Mod' is also the acting member's highest role"
    );
}

#[test]
fn equal_positions_are_ordered_by_id() {
    // Bot and Peer share position 2; Bot has the lower ID and ranks higher.
    assert!(allowed(&[BOT_ROLE], &[PEER], ModerationAction::Ban));
    assert_eq!(
        check(BOT, &[PEER], USER, &[BOT_ROLE], ModerationAction::Ban),
        Ok(Some(hierarchy("Bot", "Peer")))
    );
}

#[test]
fn members_without_roles_do_not_outrank_each_other() {
    assert_eq!(
        check(BOT, &[], USER, &[], ModerationAction::Manage),
        Ok(Some(hierarchy("@everyone", "@everyone")))
    );
    assert!(allowed(&[MEMBER], &[], ModerationAction::Manage));
}

#[test]
fn a_missing_permission_is_named() {
    let block = check(BOT, &[MEMBER], USER, &[], ModerationAction::Kick)
        .unwrap()
        .unwrap();
    assert_eq!(
        block,
        ModerationBlock::MissingPermission(Permissions::KICK_MEMBERS)
    );
    assert_eq!(
        block.to_string(),
        "the acting member is missing Kick Members"
    );
    assert_eq!(
        check(BOT, &[MEMBER], USER, &[], ModerationAction::Timeout),
        Ok(Some(ModerationBlock::MissingPermission(
            Permissions::MODERATE_MEMBERS
        )))
    );
}

#[test]
fn a_missing_permission_comes_before_the_hierarchy() {
    assert_eq!(
        check(BOT, &[MEMBER], USER, &[MOD], ModerationAction::Ban),
        Ok(Some(ModerationBlock::MissingPermission(
            Permissions::BAN_MEMBERS
        )))
    );
}

#[test]
fn managing_needs_no_permission() {
    assert!(allowed(&[MEMBER], &[], ModerationAction::Manage));
}

#[test]
fn nobody_acts_on_themselves() {
    for action in ALL {
        assert_eq!(
            check(BOT, &[BOT_ROLE], BOT, &[BOT_ROLE], action),
            Ok(Some(ModerationBlock::TargetIsSelf)),
            "{action:?}"
        );
        assert_eq!(
            check(OWNER, &[], OWNER, &[], action),
            Ok(Some(ModerationBlock::TargetIsSelf)),
            "{action:?}"
        );
    }
}

#[test]
fn nobody_acts_on_the_owner() {
    for action in ALL {
        assert_eq!(
            check(BOT, &[ADMIN], OWNER, &[], action),
            Ok(Some(ModerationBlock::TargetIsOwner)),
            "{action:?}"
        );
    }
}

#[test]
fn the_owner_skips_the_hierarchy() {
    for action in [
        ModerationAction::Kick,
        ModerationAction::Ban,
        ModerationAction::Manage,
    ] {
        assert_eq!(
            check(OWNER, &[], USER, &[ADMIN], action),
            Ok(None),
            "{action:?}"
        );
    }
}

#[test]
fn administrators_cannot_be_timed_out_even_by_the_owner() {
    assert_eq!(
        check(OWNER, &[], USER, &[ADMIN], ModerationAction::Timeout),
        Ok(Some(ModerationBlock::TargetIsAdministrator))
    );
    // Administrator by a low role is still Administrator.
    assert_eq!(
        check(BOT, &[MOD], USER, &[LOW_ADMIN], ModerationAction::Timeout),
        Ok(Some(ModerationBlock::TargetIsAdministrator))
    );
    // Other actions on that member follow the hierarchy.
    assert!(allowed(&[MOD], &[LOW_ADMIN], ModerationAction::Ban));
}

#[test]
fn administrator_grants_permissions_but_not_rank() {
    assert!(allowed(&[ADMIN], &[MOD], ModerationAction::Ban));
    assert_eq!(
        check(BOT, &[LOW_ADMIN], USER, &[BOT_ROLE], ModerationAction::Ban),
        Ok(Some(hierarchy("Bot", "Low Admin")))
    );
}

#[test]
fn a_timed_out_actor_loses_its_permissions() {
    let actor_roles = roles(&[MOD]);
    let target_roles = roles(&[MEMBER]);
    let until = Timestamp::from_unix_millis(60_000);
    let actor = MemberView::new(id(BOT), &actor_roles).timed_out_until(until);
    let target = MemberView::new(id(USER), &target_roles);
    let at = |millis| {
        check_moderation(
            &guild(),
            &actor,
            &target,
            ModerationAction::Kick,
            Wall::from_unix_millis(millis),
        )
    };
    assert_eq!(
        at(0),
        Ok(Some(ModerationBlock::MissingPermission(
            Permissions::KICK_MEMBERS
        )))
    );
    assert_eq!(at(60_000), Ok(None));
}

#[test]
fn a_bot_can_be_the_target_like_any_member() {
    assert_eq!(
        check(USER, &[MOD], BOT, &[BOT_ROLE], ModerationAction::Kick),
        Ok(None)
    );
    assert_eq!(
        check(OTHER, &[PEER], BOT, &[BOT_ROLE], ModerationAction::Kick),
        Ok(Some(hierarchy("Bot", "Peer")))
    );
}

#[test]
fn unknown_roles_of_the_actor_make_the_answer_unknown() {
    assert_eq!(
        check(BOT, &[BOT_ROLE, GHOST], USER, &[], ModerationAction::Manage),
        Err(UnknownReason::RolesMissing)
    );
}

#[test]
fn a_view_with_all_roles_skips_a_deleted_role_of_the_actor() {
    let guild = Guild {
        all_roles: true,
        ..guild()
    };
    let (held, low) = (roles(&[BOT_ROLE, GHOST]), roles(&[MEMBER]));
    let check = |target: &[RoleId]| {
        check_moderation(
            &guild,
            &MemberView::new(id(BOT), &held),
            &MemberView::new(id(USER), target),
            ModerationAction::Ban,
            Wall::from_unix_millis(0),
        )
    };
    assert_eq!(check(&low), Ok(None));
    assert_eq!(check(&roles(&[MOD])), Ok(Some(hierarchy("Mod", "Bot"))));
}

#[test]
fn unknown_roles_of_the_target_are_skipped() {
    assert!(allowed(
        &[BOT_ROLE],
        &[GHOST, MEMBER],
        ModerationAction::Ban
    ));
}

#[test]
fn blocks_read_as_sentences() {
    assert_eq!(
        ModerationBlock::TargetIsOwner.to_string(),
        "the target member owns the server"
    );
    assert_eq!(
        ModerationBlock::TargetIsSelf.to_string(),
        "the target member is the acting member"
    );
    assert_eq!(
        ModerationBlock::TargetIsAdministrator.to_string(),
        "the target member has Administrator and cannot be timed out"
    );
    assert_eq!(
        hierarchy("Mod", "Bot").to_string(),
        "the target member's highest role 'Mod' is above the acting member's highest role 'Bot'"
    );
}
