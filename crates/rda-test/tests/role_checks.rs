//! Role checks (`requires_role`, `any_role`) on commands, groups, builders
//! and scopes, through `TestBot`.

#![cfg(feature = "gateway")]

use rda::interaction::builder::{CommandBuilder, GroupBuilder};
use rda::interaction::checks::requires_role;
use rda::interaction::ctx::Ctx;
use rda::interaction::scope::Scope;
use rda_model::id::RoleId;
use rda_test::bot::TestBot;

const MODERATOR: RoleId = RoleId::new(30).unwrap();
const ADMIN: RoleId = RoleId::new(31).unwrap();

const NO_ROLE: &str = "❌ You don't have the role needed to use this.";
const NO_ROLES: &str = "❌ You don't have any of the roles that can use this.";
const GUILD_ONLY: &str = "❌ This only works in a server.";

async fn is_user_1(ctx: Ctx) -> rda::Result {
    rda::ensure!(ctx.user_id().get() == 1, "Only user 1 can do that.");
    Ok(())
}

/// Warns a member
#[rda::command(check = requires_role(MODERATOR))]
async fn warn(ctx: Ctx) -> rda::Result {
    ctx.reply("Warned").await?;
    Ok(())
}

/// Kicks a member
#[rda::command(check = any_role(MODERATOR, ADMIN))]
async fn kick(ctx: Ctx) -> rda::Result {
    ctx.reply("Kicked").await?;
    Ok(())
}

/// Bans a member
#[rda::command(check = any(is_user_1, requires_role(ADMIN)))]
async fn ban(ctx: Ctx) -> rda::Result {
    ctx.reply("Banned").await?;
    Ok(())
}

/// Resets the settings
#[rda::command(name = "reset")]
async fn config_reset(ctx: Ctx) -> rda::Result {
    ctx.reply("Reset").await?;
    Ok(())
}

/// Changes the settings
#[rda::group(subcommands(config_reset), check = requires_role(ADMIN))]
pub struct config;

fn bot() -> TestBot {
    TestBot::new(|router| {
        router
            .register(warn)
            .register(kick)
            .register(ban)
            .register(config)
    })
}

#[tokio::test(start_paused = true)]
async fn members_need_one_of_the_roles() {
    let bot = bot();
    let out = bot.slash("warn").guild(1).member_roles(&[30]).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Warned"));
    let out = bot.slash("warn").guild(1).member_roles(&[31]).send().await;
    assert_eq!(out.reply().unwrap().content(), Some(NO_ROLE));
    assert!(out.reply().unwrap().ephemeral());

    let out = bot
        .slash("kick")
        .guild(1)
        .member_roles(&[5, 31])
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("Kicked"));
    let out = bot.slash("kick").guild(1).send().await;
    assert_eq!(out.reply().unwrap().content(), Some(NO_ROLES));
}

#[tokio::test(start_paused = true)]
async fn uses_outside_servers_are_refused() {
    let bot = bot();
    let out = bot.slash("warn").send().await;
    assert_eq!(out.reply().unwrap().content(), Some(GUILD_ONLY));
}

#[tokio::test(start_paused = true)]
async fn role_checks_combine_with_other_checks() {
    let bot = bot();
    let out = bot.slash("ban").guild(1).user(1).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Banned"));
    let out = bot
        .slash("ban")
        .guild(1)
        .user(2)
        .member_roles(&[31])
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("Banned"));
    let out = bot.slash("ban").guild(1).user(2).send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some(NO_ROLE),
        "the last rejection of `any` counts"
    );
}

#[tokio::test(start_paused = true)]
async fn a_groups_role_check_covers_its_subcommands() {
    let bot = bot();
    let out = bot
        .subcommand("config", &["reset"])
        .guild(1)
        .member_roles(&[31])
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("Reset"));
    let out = bot
        .subcommand("config", &["reset"])
        .guild(1)
        .member_roles(&[30])
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some(NO_ROLE));
}

#[tokio::test(start_paused = true)]
async fn builders_and_scopes_take_role_checks() {
    let reply = |text: &'static str| {
        move |ctx: Ctx| async move {
            ctx.reply(text).await?;
            Ok(())
        }
    };
    let bot = TestBot::new(|router| {
        router
            .register(
                CommandBuilder::slash("mute", "Mutes a member")
                    .requires_role(MODERATOR)
                    .handler(reply("Muted")),
            )
            .register(
                GroupBuilder::new("tag", "Manages tags")
                    .any_role([MODERATOR, ADMIN])
                    .subcommand(
                        CommandBuilder::slash("delete", "Deletes a tag").handler(reply("Deleted")),
                    )
                    .build(),
            )
            .scoped(Scope::new().middleware(requires_role(ADMIN)), |router| {
                router.register(
                    CommandBuilder::slash("purge", "Deletes messages").handler(reply("Purged")),
                )
            })
    });
    let out = bot.slash("mute").guild(1).member_roles(&[30]).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Muted"));
    let out = bot.slash("mute").guild(1).send().await;
    assert_eq!(out.reply().unwrap().content(), Some(NO_ROLE));

    let out = bot
        .subcommand("tag", &["delete"])
        .guild(1)
        .member_roles(&[31])
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("Deleted"));
    let out = bot.subcommand("tag", &["delete"]).guild(1).send().await;
    assert_eq!(out.reply().unwrap().content(), Some(NO_ROLES));

    let out = bot.slash("purge").guild(1).member_roles(&[31]).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Purged"));
    let out = bot.slash("purge").guild(1).member_roles(&[30]).send().await;
    assert_eq!(out.reply().unwrap().content(), Some(NO_ROLE));
    let out = bot.slash("purge").send().await;
    assert_eq!(out.reply().unwrap().content(), Some(GUILD_ONLY));
}
