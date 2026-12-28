//! Cooldowns and limits count for whom their scope says.

#![cfg(feature = "gateway")]

use std::time::Duration;

use rda::interaction::cooldown::{Cooldown, CooldownKey};
use rda::prelude::*;
use rda_test::bot::{TestBot, TestOutcome};

/// Once a minute for each member of each server
#[command(cooldown = per_member(mins(1)))]
async fn member(ctx: Ctx) -> Result {
    ctx.reply("done").await?;
    Ok(())
}

/// Once a minute in each channel
#[command(cooldown = per_channel(mins(1)))]
async fn channel(ctx: Ctx) -> Result {
    ctx.reply("done").await?;
    Ok(())
}

/// Asks, one at a time for each member
#[command(concurrency = per_member(1))]
async fn ask_member(ctx: Ctx) -> Result {
    ctx.confirm("Sure?").await?;
    Ok(())
}

/// Asks, one at a time in each channel
#[command(concurrency = per_channel(1))]
async fn ask_channel(ctx: Ctx) -> Result {
    ctx.confirm("Sure?").await?;
    Ok(())
}

fn bot() -> TestBot {
    TestBot::new(|router| {
        router
            .register(member)
            .register(channel)
            .register(ask_member)
            .register(ask_channel)
    })
}

fn text(outcome: &TestOutcome) -> String {
    let reply = outcome.last_reply().and_then(|reply| reply.content());
    reply.unwrap_or_default().to_owned()
}

fn ran(outcome: &TestOutcome) -> bool {
    text(outcome) == "done"
}

#[rda::test]
async fn a_cooldown_per_member_is_one_per_user_and_server() {
    let bot = bot();
    let used = async |guild: u64, place: u64, user: u64| {
        let sent = bot.slash("member").guild(guild).channel(place).user(user);
        ran(&sent.send().await)
    };
    assert!(used(1, 10, 7).await);
    assert!(!used(1, 11, 7).await, "in every channel of the server");
    assert!(used(1, 10, 8).await, "somebody else");
    assert!(used(2, 20, 7).await, "another server");
}

#[rda::test]
async fn a_cooldown_per_channel_is_one_for_everybody_there() {
    let bot = bot();
    let used = async |place: u64, user: u64| {
        let sent = bot.slash("channel").guild(1).channel(place).user(user);
        ran(&sent.send().await)
    };
    assert!(used(10, 7).await);
    assert!(!used(10, 8).await, "somebody else in the same channel");
    assert!(used(11, 7).await, "another channel");
}

#[rda::test]
async fn limits_at_once_are_kept_per_member_and_per_channel() {
    let bot = bot();
    let asked = async |command: &str, guild: u64, place: u64, user: u64| {
        let sent = bot.slash(command).guild(guild).channel(place).user(user);
        let outcome = sent.answered().await;
        text(&outcome).contains("Sure?")
    };
    assert!(asked("ask_member", 1, 10, 7).await);
    assert!(!asked("ask_member", 1, 11, 7).await, "still asked");
    assert!(asked("ask_member", 1, 10, 8).await, "somebody else");
    assert!(asked("ask_member", 2, 20, 7).await, "another server");

    assert!(asked("ask_channel", 1, 10, 7).await);
    assert!(!asked("ask_channel", 1, 10, 8).await, "the same channel");
    assert!(asked("ask_channel", 1, 11, 7).await, "another channel");
}

struct Votes {
    cooldown: Cooldown,
}

/// Votes for somebody
#[command]
async fn vote(ctx: Ctx, whom: i64) -> Result {
    let votes = ctx.state::<Votes>()?;
    let key = CooldownKey::Custom(u64::try_from(whom)?);
    ctx.check_cooldown_for(&votes.cooldown, key).await?;
    ctx.reply("done").await?;
    Ok(())
}

/// Takes the prize of the hour
#[command]
async fn prize(ctx: Ctx, again: bool) -> Result {
    let votes = ctx.state::<Votes>()?;
    if again {
        ctx.reset_cooldown(&votes.cooldown).await?;
    }
    let left = ctx.cooldown_left(&votes.cooldown).await?;
    if left.is_zero() {
        ctx.check_cooldown(&votes.cooldown).await?;
        ctx.reply("done").await?;
    } else {
        ctx.reply(format!("{} s left", left.as_secs_f64().ceil()))
            .await?;
    }
    Ok(())
}

#[rda::test]
async fn a_command_can_count_asked_and_forget_uses_itself() {
    let bot = TestBot::new(|router| {
        router
            .state(Votes {
                cooldown: Cooldown::per_user(Duration::from_secs(60)),
            })
            .register(vote)
            .register(prize)
    });
    let voted = async |whom: i64, user: u64| {
        let sent = bot.slash("vote").user(user).option("whom", whom);
        ran(&sent.send().await)
    };
    assert!(voted(5, 1).await);
    assert!(!voted(5, 2).await, "the key counts, not the user");
    assert!(voted(6, 1).await);

    let taken = async |user: u64, again: bool| {
        let sent = bot.slash("prize").user(user).option("again", again);
        text(&sent.send().await)
    };
    assert_eq!(taken(1, false).await, "done");
    assert_eq!(taken(1, false).await, "60 s left");
    assert_eq!(taken(2, false).await, "done");
    assert_eq!(taken(1, true).await, "done", "given back");
    assert_eq!(taken(2, false).await, "60 s left", "only to that user");
}
