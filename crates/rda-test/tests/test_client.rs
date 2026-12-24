//! `TestClient`: a whole bot against the fake gateway and the mock.

#![cfg(all(feature = "gateway", feature = "cache"))]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use rda::event::{EventCtx, GuildCreate, GuildMemberAdd, MessageCreate};
use rda::model::gateway;
use rda::prelude::*;
use rda::tasks::TaskCtx;
use rda_base::time::Clock as _;
use rda_rt::tokio::RealClock;
use rda_test::client::{TestClient, TestGuild};
use serde_json::{Value, json};

const LOG: u64 = 20;

async fn log(ctx: &EventCtx, text: String) -> Result {
    ChannelId::new(LOG).unwrap().send(ctx, text).await?;
    Ok(())
}

async fn welcome(member: GuildMemberAdd, ctx: EventCtx) -> Result {
    // Long after the event has arrived.
    RealClock::new().sleep(Duration::from_secs(5)).await;
    log(&ctx, format!("Welcome, {}!", member.user.username)).await
}

async fn echo(message: MessageCreate, ctx: EventCtx) -> Result {
    log(&ctx, format!("echo: {}", message.content)).await
}

async fn joined(guild: GuildCreate, ctx: EventCtx) -> Result {
    let gateway::GuildCreate::Available(guild) = &*guild else {
        return Ok(());
    };
    log(&ctx, format!("in {}", guild.name)).await
}

/// Resets everything
#[command]
async fn reset(ctx: Ctx) -> Result {
    if ctx.confirm("Really?").await? {
        ctx.channel_id().send(&ctx, "Reset.").await?;
    }
    Ok(())
}

/// Counts its runs
#[task(every = hours(1), start_after = hours(1))]
async fn count(ctx: TaskCtx) -> Result {
    RealClock::new().sleep(Duration::from_millis(20)).await;
    ctx.state::<Arc<AtomicU32>>()?
        .fetch_add(1, Ordering::Relaxed);
    Ok(())
}

fn texts(bot: &TestClient) -> Vec<String> {
    let sent = bot.discord().sent_messages();
    sent.into_iter()
        .filter_map(|message| message.content)
        .collect()
}

fn ada() -> Value {
    json!({"guild_id": "100", "roles": [], "joined_at": "2026-01-01T00:00:00Z",
        "deaf": false, "mute": false, "flags": 0,
        "user": {"id": "7", "username": "ada", "discriminator": "0"}})
}

#[rda::test]
async fn an_event_is_over_when_its_handlers_are() {
    let guild = TestGuild::new(100).channel(LOG, "log");
    let bot = TestClient::start_in([guild], |client| client.on(welcome).on(joined)).await;
    assert_eq!(texts(&bot), ["in Test server"]);
    bot.dispatch("GUILD_MEMBER_ADD", &ada()).await;
    assert_eq!(texts(&bot), ["in Test server", "Welcome, ada!"]);
    bot.join(TestGuild::new(101).name("Second")).await;
    assert_eq!(texts(&bot).last().unwrap(), "in Second");
    bot.stop().await;
}

#[tokio::test]
async fn it_works_on_the_real_clock() {
    let guild = TestGuild::new(100).channel(LOG, "log");
    let bot = TestClient::start_in([guild], |client| client.on(echo)).await;
    bot.say(100, LOG, 7, "hi").await;
    assert_eq!(texts(&bot), ["echo: hi"]);
    for number in 0..50 {
        let member = json!({"n": number});
        bot.deliver("SOMETHING_NEW", &member);
    }
    bot.idle().await;
    bot.stop().await;
}

#[rda::test]
async fn a_command_can_wait_for_a_click() {
    let bot = TestClient::start(|client| client.commands(reset)).await;
    let out = bot.slash("reset").answered().await;
    let question = out.reply().unwrap().sent().unwrap();
    let yes = question.button("Yes").unwrap().custom_id.clone().unwrap();
    let click = bot.click(&yes, 900).send().await;
    assert_eq!(click.responses()[0].callback_type(), Some(7));
    bot.idle().await;
    assert_eq!(texts(&bot), ["Reset."]);
}

#[rda::test]
async fn a_task_runs_when_the_test_says() {
    let runs = Arc::new(AtomicU32::new(0));
    let state = Arc::clone(&runs);
    let bot = TestClient::start(|client| client.tasks(count).state(state)).await;
    bot.run_task("count").await;
    assert_eq!(runs.load(Ordering::Relaxed), 1);
    bot.run_task("count").await;
    assert_eq!(runs.load(Ordering::Relaxed), 2);
}

#[rda::test]
async fn servers_are_in_the_cache() {
    let guild = TestGuild::new(100)
        .role(201, "Moderator", Permissions::KICK_MEMBERS)
        .role(202, "Admin", Permissions::ADMINISTRATOR)
        .member(7, &[201])
        .owner(8);
    let bot = TestClient::start_in([guild], |client| client).await;
    let cache = bot.client().cache().unwrap();
    let guild = cache.guild(GuildId::new(100).unwrap()).unwrap();
    let guild = guild.structure();
    assert_eq!(guild.owner_id(), UserId::new(8));
    let positions: Vec<_> = [100, 201, 202, 4]
        .map(|id| guild.role(RoleId::new(id).unwrap()).unwrap().position)
        .into();
    assert_eq!(positions, [0, 1, 2, 3]);
}

#[rda::test]
#[should_panic(expected = "the bot cannot be built")]
async fn a_bot_that_cannot_be_built_says_why() {
    let _ = TestClient::start(|client| client.commands((reset, reset))).await;
}
