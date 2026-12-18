//! The awaited reply builder and its `ReplyHandle`, through a `TestBot`.

#![cfg(feature = "gateway")]

use rda::prelude::*;
use rda_test::bot::TestBot;

/// Answers privately, chained
#[command]
async fn chained(ctx: Ctx) -> Result {
    ctx.reply("secret").ephemeral().await?;
    Ok(())
}

/// Answers privately, with a reply value
#[command]
async fn valued(ctx: Ctx) -> Result {
    ctx.reply(Reply::new().content("secret").ephemeral())
        .await?;
    Ok(())
}

/// Edits and deletes its answer
#[command]
async fn cleanup(ctx: Ctx) -> Result {
    let handle = ctx.reply("working").await?;
    let message = handle.message().await?;
    handle.edit("done").await?;
    ctx.followup(format!("message {}", message.id)).await?;
    handle.delete().await?;
    Ok(())
}

fn bot() -> TestBot {
    TestBot::new(|router| router.register(chained).register(valued).register(cleanup))
}

#[tokio::test(start_paused = true)]
async fn a_chained_option_and_a_reply_value_send_the_same_message() {
    let bot = bot();
    let first = bot.slash("chained").send().await;
    let second = bot.slash("valued").send().await;
    for outcome in [first, second] {
        let reply = outcome.reply().expect("an answer");
        assert_eq!(reply.content(), Some("secret"));
        assert!(reply.ephemeral());
    }
}

#[tokio::test(start_paused = true)]
async fn a_slash_reply_is_fetched_edited_and_deleted_through_its_handle() {
    let outcome = bot().slash("cleanup").send().await;
    let edits: Vec<_> = outcome.edits().collect();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].content(), Some("done"));
    let followup = outcome.replies().last().expect("a followup");
    assert_eq!(followup.content(), Some("message 900"));
    assert!(outcome.deleted());
}
