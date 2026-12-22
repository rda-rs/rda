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

/// Leaves a note for a moment
#[command]
async fn note(ctx: Ctx) -> Result {
    ctx.reply("Saved.")
        .ephemeral()
        .delete_after(secs(5))
        .await?;
    Ok(())
}

/// Always fails
#[command]
async fn refuse(_ctx: Ctx) -> Result {
    Err(rda::Error::internal("broken"))
}

/// Posts a note in the channel for a moment
#[command]
async fn post(ctx: Ctx) -> Result {
    let message = rda::ext::MessageRef::new(ctx.channel_id(), MessageId::new(77).unwrap());
    message.delete_after(&ctx, secs(5))?;
    ctx.reply("Posted.").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_message_is_deleted_after_its_time_without_holding_the_handler() {
    use rda_http::route::Method;

    let bot = TestBot::new(|router| {
        router
            .register(note)
            .register(post)
            .register(refuse)
            .on_error(async |ctx: rda::interaction::router::ErrorCtx| {
                ctx.reply("No.").delete_after(secs(5)).await?;
                Ok(())
            })
    });
    let clock = bot.http().clock();
    let deletions = || {
        let calls = bot.discord().calls();
        let deleted = calls.iter().filter(|call| call.method == Method::Delete);
        deleted
            .map(|call| call.path_and_query.clone())
            .collect::<Vec<_>>()
    };

    let outcome = bot.slash("note").send().await;
    assert!(outcome.reply().unwrap().ephemeral());
    clock.sleep(secs(4)).await;
    assert!(deletions().is_empty());
    clock.sleep(secs(2)).await;
    assert_eq!(deletions().len(), 1);
    assert!(deletions()[0].ends_with("/messages/@original"));

    bot.slash("refuse").send().await;
    clock.sleep(secs(4)).await;
    assert_eq!(deletions().len(), 1);
    clock.sleep(secs(2)).await;
    assert!(deletions()[1].ends_with("/messages/@original"));

    bot.slash("post").send().await;
    clock.sleep(secs(4)).await;
    assert_eq!(deletions().len(), 2);
    clock.sleep(secs(2)).await;
    assert!(
        deletions()[2].ends_with("/messages/77"),
        "{:?}",
        deletions()
    );
}
