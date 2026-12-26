//! A confirmation that asks somebody in a direct message.

#![cfg(feature = "gateway")]

use rda::prelude::*;
use rda_http::route::Method;
use rda_test::client::TestClient;
use rda_test::mock::MockResponse;

const DMS: &str = "/users/@me/channels";

/// Invites somebody to a team
#[command]
async fn invite(ctx: Ctx, player: UserId) -> Result {
    ctx.reply("I asked them.").await?;
    let joined = ctx.confirm("Join the team?").user(player).in_dm().await;
    let text = match joined {
        Ok(true) => "They joined.",
        Ok(false) => "They did not join.",
        Err(error) if error.is_dm_closed() => "They take no messages.",
        Err(error) => return Err(error),
    };
    ctx.followup(text).await?;
    Ok(())
}

#[rda::test]
async fn the_question_goes_to_the_direct_messages() {
    let bot = TestClient::start(|client| client.commands(invite)).await;
    let channel = r#"{"id":"77","type":1,"flags":0,"last_message_id":null,"recipients":[]}"#;
    bot.discord()
        .respond_always(Method::Post, DMS, MockResponse::json(200, channel));

    let asking = bot.slash("invite").option("player", "8").user(7).send();
    let answering = async {
        let question = loop {
            if let Some(message) = bot.discord().sent_messages().pop() {
                break message;
            }
            tokio::task::yield_now().await;
        };
        assert_eq!(question.channel_id, ChannelId::new(77));
        assert_eq!(question.content.as_deref(), Some("Join the team?"));
        let yes = question.button("Yes").unwrap().custom_id.clone().unwrap();
        let message = question.id.unwrap().get();
        bot.click(&yes, message).user(8).send().await
    };
    let (asked, clicked) = tokio::join!(asking, answering);
    assert_eq!(asked.last_reply().unwrap().content(), Some("They joined."));
    let shown = clicked.last_reply().unwrap().sent().unwrap();
    assert_eq!(shown.button_labels(), ["Yes", "No"]);
    bot.stop().await;
}

#[rda::test]
async fn closed_direct_messages_are_an_error() {
    let bot = TestClient::start(|client| client.commands(invite)).await;
    let refused = r#"{"message":"Cannot send messages to this user","code":50007}"#;
    bot.discord()
        .respond_always(Method::Post, DMS, MockResponse::json(403, refused));
    let out = bot.slash("invite").option("player", "8").send().await;
    let last = out.last_reply().unwrap();
    assert_eq!(last.content(), Some("They take no messages."));
    bot.stop().await;
}
