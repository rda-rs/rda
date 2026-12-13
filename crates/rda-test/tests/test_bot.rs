//! `TestBot` drives a router like a user would.

use rda::interaction::Interaction;
use rda::{Result, bail};
use rda_base::time::Clock;
use rda_http::builders::Reply;
use rda_test::bot::TestBot;

async fn roll(interaction: Interaction) -> Result {
    let option = |key: &str| {
        let options = interaction.payload.get("data")?.get("options")?;
        let rda_model::raw::RawValue::Array(options) = options else {
            return None;
        };
        options
            .iter()
            .find(|option| option.get("name").and_then(|name| name.as_str()) == Some(key))?
            .get("value")?
            .as_i64()
    };
    let sides = option("sides") == Some(2);
    interaction
        .responder
        .reply(Reply::new().content(if sides { "🎲 2" } else { "🎲 6" }))
        .await?;
    Ok(())
}

async fn ban(_: Interaction) -> Result {
    bail!("You can't ban yourself.")
}

async fn slow(interaction: Interaction) -> Result {
    rda_rt::tokio::RealClock::new()
        .sleep(std::time::Duration::from_secs(5))
        .await;
    interaction
        .responder
        .reply(Reply::new().content("done"))
        .await?;
    Ok(())
}

async fn vote(interaction: Interaction) -> Result {
    interaction
        .responder
        .reply(Reply::new().content("Vote counted").ephemeral())
        .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn commands_and_clicks_report_what_was_sent() {
    let bot = TestBot::new(|router| {
        router
            .command("roll", roll)
            .command("ban", ban)
            .command("slow", slow)
            .component("vote:", vote)
    });

    let out = bot.slash("roll").option("sides", 2).send().await;
    let reply = out.reply().unwrap();
    assert_eq!(reply.content(), Some("🎲 2"));
    assert!(!reply.ephemeral());

    let out = bot.slash("ban").guild(5).send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ You can't ban yourself.")
    );
    assert!(out.reply().unwrap().ephemeral());

    let out = bot.slash("slow").send().await;
    assert!(out.deferred(), "the automatic defer ran");
    assert_eq!(out.replies().last().unwrap().content(), Some("done"));

    let out = bot.click("vote:yes", 77).send().await;
    assert!(out.reply().unwrap().ephemeral());
    assert_eq!(out.responses().len(), 1);
}
