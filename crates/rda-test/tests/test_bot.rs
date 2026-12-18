//! `TestBot` drives a router like a user would.

#![cfg(feature = "gateway")]

use rda::interaction::IncomingInteraction;
use rda::{Result, bail};
use rda_base::time::Clock;
use rda_http::builders::Reply;
use rda_test::bot::TestBot;

async fn roll(interaction: IncomingInteraction) -> Result {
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

async fn ban(_: IncomingInteraction) -> Result {
    bail!("You can't ban yourself.")
}

async fn slow(interaction: IncomingInteraction) -> Result {
    rda_rt::tokio::RealClock::new()
        .sleep(std::time::Duration::from_secs(5))
        .await;
    interaction
        .responder
        .reply(Reply::new().content("done"))
        .await?;
    Ok(())
}

async fn vote(interaction: IncomingInteraction) -> Result {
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
    let refusal = out.assert_replied_with("❌ You can't ban yourself.");
    assert!(refusal.ephemeral());

    let out = bot.slash("slow").send().await;
    assert!(out.deferred(), "the automatic defer ran");
    assert_eq!(out.last_reply().unwrap().content(), Some("done"));

    let out = bot.click("vote:yes", 77).send().await;
    assert!(out.reply().unwrap().ephemeral());
    assert_eq!(out.responses().len(), 1);
}

struct Greet;

impl rda::interaction::command::Command for Greet {
    fn spec(&self) -> rda_model::command::CommandSpec {
        use rda::interaction::command::SlashOption;
        rda_model::command::CommandSpec::slash("greet", "Say hello")
            .option(<String as SlashOption>::option("name", "Who"))
    }

    fn call(&self, interaction: IncomingInteraction) -> rda_base::rt::BoxFuture<'static, Result> {
        Box::pin(async move {
            let name: String = rda::interaction::command::Options::of(&interaction).get("name")?;
            interaction
                .responder
                .reply(Reply::new().content(format!("Hello, {name}!")))
                .await?;
            Ok(())
        })
    }
}

#[tokio::test(start_paused = true)]
async fn registered_commands_read_typed_options() {
    let bot = TestBot::new(|router| {
        let router = router.register(Greet);
        assert_eq!(router.specs()[0].name(), "greet");
        router
    });
    let out = bot.slash("greet").option("name", "Ada").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Hello, Ada!"));
    let out = bot.slash("greet").send().await;
    assert!(
        out.reply()
            .unwrap()
            .content()
            .unwrap()
            .starts_with("Something went wrong")
    );
}

#[tokio::test]
async fn view_clicks_complete_without_reaching_the_handler() {
    let bot = TestBot::new(|router| router);
    // No View is open, so the store answers that the menu expired.
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        bot.click("v:1:inc", 900).send(),
    )
    .await
    .expect("a View click completes");
    let reply = out.reply().expect("the View store answered");
    assert!(reply.ephemeral());
}

async fn poll(interaction: IncomingInteraction) -> Result {
    use rda_http::builders::Embed;
    use rda_http::builders::component::{Button, Component};

    let buttons = Component::row([
        Button::primary("Yes", "poll:yes"),
        Button::danger("No", "poll:no"),
    ]);
    interaction
        .responder
        .reply(
            Reply::new()
                .embed(Embed::new().title("Lunch?"))
                .component(buttons),
        )
        .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn replies_read_as_typed_messages() {
    let bot = TestBot::new(|router| router.command("poll", poll));
    let out = bot.slash("poll").send().await;
    let sent = out.last_reply().unwrap().sent().unwrap();
    assert_eq!(sent.embeds[0].title.as_deref(), Some("Lunch?"));
    assert_eq!(sent.button_labels(), ["Yes", "No"]);
    assert_eq!(sent.custom_ids(), ["poll:yes", "poll:no"]);
    assert!(sent.content.is_none() && !sent.ephemeral());

    let failed = std::panic::catch_unwind(|| {
        out.assert_replied_with("Dinner?");
    })
    .unwrap_err();
    let message = failed.downcast_ref::<String>().unwrap();
    assert!(
        message.starts_with(
            "expected a reply with the text \"Dinner?\", but the bot sent these 1 responses:"
        ),
        "{message}"
    );
}
