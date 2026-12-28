//! Uses the tutorial's bot as a member and a moderator would.

#![allow(dead_code)] // The bot's `main` is not used here.

include!(concat!(env!("OUT_DIR"), "/suggestion_box.rs"));

use rda_test::bot::TestBot;

include!(concat!(env!("OUT_DIR"), "/tutorial.rs"));

fn suggestion_box() -> TestBot {
    TestBot::new(|router| {
        router
            .register(suggest)
            .register_component(approve)
            .register_component(reject)
            .register_modal(rejected)
    })
}

/// Sends an idea as user 7 and returns the posted message.
async fn send_idea(bot: &TestBot) -> rda_test::sent::SentMessage {
    let out = bot
        .slash("suggest")
        .guild(1)
        .user(7)
        .option("idea", "A channel for photos of pets")
        .send()
        .await;
    assert!(out.last_reply().unwrap().ephemeral());
    out.reply().unwrap().sent().unwrap()
}

#[rda::test]
async fn a_moderator_approves_an_idea() -> Result {
    let bot = suggestion_box();
    let message = send_idea(&bot).await;
    assert_eq!(message.button_labels(), ["Approve", "Reject"]);
    let id = message
        .button("Approve")
        .unwrap()
        .custom_id
        .clone()
        .unwrap();
    assert_eq!(id, "approve:7");

    let member = bot
        .click(&id, 900)
        .guild(1)
        .member_permissions(Permissions::SEND_MESSAGES)
        .send()
        .await;
    let refusal = member.reply().unwrap();
    assert!(refusal.ephemeral());
    assert!(refusal.content().unwrap().contains("You need the Manage"));

    let moderator = bot
        .click(&id, 900)
        .guild(1)
        .user(8)
        .member_permissions(Permissions::MANAGE_GUILD)
        .send()
        .await;
    let update = moderator.responses()[0].message().unwrap();
    assert_eq!(update["content"], "✅ <@8> approved the idea of <@7>.");
    assert_eq!(update["components"], serde_json::json!([]));
    assert!(update.get("embeds").is_none(), "the idea stays");
    Ok(())
}

#[rda::test]
async fn a_moderator_rejects_an_idea_with_a_reason() -> Result {
    let bot = suggestion_box();
    let click = bot
        .click("reject:7", 900)
        .guild(1)
        .member_permissions(Permissions::MANAGE_GUILD)
        .send()
        .await;
    let form = click.modal().unwrap();
    assert_eq!(form["custom_id"], "rejected:7");

    let out = bot
        .submit("rejected:7", &[("reason", "We have one already.")])
        .on_message(900)
        .guild(1)
        .user(8)
        .send()
        .await;
    let update = out.responses()[0].message().unwrap();
    assert_eq!(
        update["content"],
        "❌ <@8> rejected the idea of <@7>: We have one already."
    );
    Ok(())
}
