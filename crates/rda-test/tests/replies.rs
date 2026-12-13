//! What interaction replies send to Discord.

use rda::Result;
use rda::interaction::Interaction;
use rda_http::builders::Reply;
use rda_test::bot::TestBot;

async fn close_vote(interaction: Interaction) -> Result {
    interaction
        .responder
        .update(
            Reply::new()
                .content("The vote has ended.")
                .clear_components(),
        )
        .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_update_can_remove_every_component() {
    let bot = TestBot::new(|router| router.component("vote:", close_vote));
    let out = bot.click("vote:close", 77).send().await;
    let update = out.reply().unwrap();
    assert_eq!(update.callback_type(), Some(7));
    assert_eq!(
        update.message().unwrap()["components"],
        serde_json::json!([])
    );
    assert!(
        update.message().unwrap().get("embeds").is_none(),
        "embeds are left alone"
    );
}
