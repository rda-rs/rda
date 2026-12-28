//! The commands of `rda new --template moderation` through a running client.
//! The module is the file the template writes.

#![cfg(all(feature = "gateway", feature = "cache"))]
// The file is written for a binary of its own.
#![allow(unreachable_pub)]

use rda::model::permissions::Permissions;
use rda_http::route::Method;
use rda_test::client::{TestClient, TestGuild};
use rda_test::mock::MockResponse;

#[path = "../../rda-cli/templates/moderation/moderation.rs.tmpl"]
mod moderation;

const GUILD: u64 = 100;
const MODERATOR: u64 = 7;
const SENIOR: u64 = 8;
/// Is not in the server.
const GONE: u64 = 9;
const BANS: &str = "/guilds/{guild_id}/bans/{user_id}";

async fn start() -> TestClient {
    let server = TestGuild::new(GUILD)
        .role(201, "Moderator", Permissions::BAN_MEMBERS)
        .role(202, "Senior", Permissions::empty())
        .member(MODERATOR)
        .member_role(MODERATOR, 201)
        .member(SENIOR)
        .member_role(SENIOR, 202);
    let bot = TestClient::start_in([server], |client| {
        client.commands((moderation::ban, moderation::kick, moderation::timeout))
    })
    .await;
    bot.discord()
        .respond_always(Method::Put, BANS, MockResponse::no_content());
    bot
}

#[rda::test]
async fn someone_who_left_can_be_banned() {
    let bot = start().await;
    let out = bot
        .slash("ban")
        .guild(GUILD)
        .user(MODERATOR)
        .member_roles([201])
        .member_permissions(Permissions::BAN_MEMBERS)
        .app_permissions(Permissions::BAN_MEMBERS)
        .user_option("user", GONE)
        .answered()
        .await;
    let question = out.reply().unwrap().sent().unwrap();
    assert!(bot.discord().calls_to(Method::Put, BANS).is_empty());
    let yes = question.button("Ban").unwrap().custom_id.clone().unwrap();
    bot.click(&yes, 900)
        .guild(GUILD)
        .user(MODERATOR)
        .send()
        .await;
    bot.idle().await;
    let bans = bot.discord().calls_to(Method::Put, BANS);
    assert_eq!(bans.len(), 1);
    assert!(bans[0].path_and_query.ends_with("/guilds/100/bans/9"));
    bot.stop().await;
}

#[rda::test]
async fn a_member_above_the_moderator_cannot_be_banned() {
    let bot = start().await;
    let out = bot
        .slash("ban")
        .guild(GUILD)
        .user(MODERATOR)
        .member_roles([201])
        .member_permissions(Permissions::BAN_MEMBERS)
        .app_permissions(Permissions::BAN_MEMBERS)
        .member_option("user", SENIOR)
        .send()
        .await;
    let reply = out.reply().unwrap().sent().unwrap();
    assert!(reply.button("Ban").is_none());
    assert!(bot.discord().calls_to(Method::Put, BANS).is_empty());
    bot.stop().await;
}
