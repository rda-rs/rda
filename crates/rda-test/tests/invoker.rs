//! Who used a command, read from the use itself: `Ctx::user`,
//! `Ctx::member` and `Ctx::id`.

use rda::interaction::ctx::Ctx;
use rda_model::permissions::Permissions;
use rda_test::bot::TestBot;

const GUILD: u64 = 500;

/// Says who used it
#[rda::command]
async fn whoami(ctx: Ctx) -> rda::Result {
    let member = match ctx.member() {
        Some(member) => format!(
            "member {} {:?}",
            member.display_name(),
            member.permissions.map(|permissions| permissions.bits())
        ),
        None => "no member".to_owned(),
    };
    ctx.reply(format!(
        "{} {} {member} {} {:?}",
        ctx.user().username,
        ctx.user().id == ctx.user_id(),
        ctx.id(),
        ctx.interaction_id().map(|id| id.get()),
    ))
    .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn the_user_is_read_from_a_dm_use() {
    let bot = TestBot::new(|router| router.register(whoami));

    let outcome = bot.slash("whoami").send().await;

    let content = outcome.reply().and_then(|reply| reply.content()).unwrap();
    // The first interaction a `TestBot` sends has the ID 1000.
    assert_eq!(content, "tester true no member 1000 Some(1000)");
}

#[tokio::test(start_paused = true)]
async fn the_user_and_member_are_read_from_a_guild_use() {
    let bot = TestBot::new(|router| router.register(whoami));

    let outcome = bot
        .slash("whoami")
        .guild(GUILD)
        .member_permissions(Permissions::SEND_MESSAGES)
        .send()
        .await;

    let content = outcome.reply().and_then(|reply| reply.content()).unwrap();
    let bits = Permissions::SEND_MESSAGES.bits();
    assert_eq!(
        content,
        format!("tester true member tester Some({bits}) 1000 Some(1000)")
    );
}
