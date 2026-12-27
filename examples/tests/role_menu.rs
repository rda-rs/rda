//! Uses the role menu recipe as staff would.

#![allow(dead_code)] // The bot's `main` is not used here.

include!(concat!(env!("OUT_DIR"), "/cookbook_role_menu.rs"));

use rda_test::client::{TestClient, TestGuild};

const GAMER: u64 = 201;
const STAFF: u64 = 202;
const ADMIN: u64 = 203;

/// A member with the staff role posts a menu with `roles`; returns what
/// the bot answered, and how many options the menu has.
async fn post_menu(roles: &[(&str, u64)]) -> (String, usize) {
    let server = TestGuild::new(100)
        .role(GAMER, "Gamer", Permissions::empty())
        .role(STAFF, "Staff", Permissions::MANAGE_ROLES)
        .role(ADMIN, "Admin", Permissions::BAN_MEMBERS)
        .member(7)
        .member_role(7, STAFF);
    let bot = TestClient::start_in([server], |client| {
        client.commands(role_menu).components(pick_roles)
    })
    .await;
    let mut menu = bot
        .slash("role-menu")
        .guild(100)
        .user(7)
        .member_roles([STAFF])
        .member_permissions(Permissions::MANAGE_ROLES)
        .app_permissions(Permissions::MANAGE_ROLES);
    for (option, role) in roles {
        menu = menu.role_option(option, *role);
    }
    let out = menu.send().await;
    let reply = out.reply().expect("the bot answers");
    let options = reply.message().map_or(0, |message| {
        message["components"][0]["components"][0]["options"]
            .as_array()
            .map_or(0, Vec::len)
    });
    let content = reply.content().unwrap_or_default().to_owned();
    bot.stop().await;
    (content, options)
}

#[rda::test]
async fn staff_can_offer_roles_below_their_own() {
    let (answer, options) = post_menu(&[("first", GAMER)]).await;
    assert_eq!(answer, "Choose the roles you want:");
    assert_eq!(options, 1);
}

#[rda::test]
async fn staff_cannot_offer_a_role_above_their_own() {
    let (answer, options) = post_menu(&[("first", GAMER), ("second", ADMIN)]).await;
    assert!(answer.contains("not below your highest role"), "{answer}");
    assert_eq!(options, 0);
}

#[rda::test]
async fn a_role_given_twice_is_offered_once() {
    let (answer, options) = post_menu(&[("first", GAMER), ("second", GAMER)]).await;
    assert_eq!(answer, "Choose the roles you want:");
    assert_eq!(options, 1);
}
