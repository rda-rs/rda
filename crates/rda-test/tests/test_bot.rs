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
            .starts_with("This command was changed")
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

/// Pins a message, for which the test sets no answer.
#[rda::command]
async fn pin(ctx: rda::interaction::ctx::Ctx) -> Result {
    let path = "/channels/20/messages/pins/5";
    ctx.http().raw(rda_http::route::Method::Put, path).await?;
    ctx.reply("Pinned.").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_missing_answer_is_named_when_a_check_fails() {
    let bot = TestBot::new(|router| router.register(pin));
    let out = bot.slash("pin").send().await;
    let route = "PUT /channels/{channel_id}/messages/pins/{message_id}";
    assert_eq!(bot.discord().unanswered(), [route]);
    let failed = std::panic::catch_unwind(|| {
        out.assert_replied_with("Pinned.");
    })
    .unwrap_err();
    let message = failed.downcast_ref::<String>().unwrap();
    assert!(
        message.contains("The handler ended with an error: "),
        "{message}"
    );
    assert!(message.contains("`discord().respond(..)`"), "{message}");
    assert!(message.ends_with(route), "{message}");
}

#[tokio::test(start_paused = true)]
async fn an_outcome_has_the_error_of_its_handler() {
    use rda::error::ResultExt as _;
    use rda::interaction::router::ErrorCtx;

    let bot = TestBot::new(|router| {
        router
            .command("roll", roll)
            .command("import", async |_: IncomingInteraction| -> Result {
                "x".parse::<u8>().user_context("That is no number.")?;
                Ok(())
            })
            .command("crash", async |_: IncomingInteraction| -> Result {
                panic!("out of dice")
            })
            .on_error(async |ctx: ErrorCtx| -> Result {
                ctx.reply(Reply::new().content("Sorry!")).await?;
                Ok(())
            })
    });
    let failed = bot.slash("import").send().await;
    // Also when the bot's own error handler has answered.
    failed.assert_replied_with("Sorry!");
    assert_eq!(
        failed.error(),
        Some("That is no number.\n  caused by: invalid digit found in string")
    );
    let crashed = bot.slash("crash").answered().await;
    assert!(crashed.error().unwrap().contains("out of dice"));
    let fine = bot.slash("roll").option("sides", 2).send().await;
    assert_eq!(fine.error(), None);
}

/// Tells what it knows about an interaction.
async fn describe(interaction: IncomingInteraction) -> Result {
    let text = |path: &[&str]| {
        let mut value = Some(&interaction.payload);
        for key in path {
            value = value.and_then(|value| value.get(key));
        }
        value.map(|value| serde_json::to_string(value).unwrap())
    };
    let line = [
        text(&["message", "content"]),
        text(&["message", "channel_id"]),
        text(&["context"]),
        text(&["guild_id"]),
        text(&["user", "id"]),
        text(&["authorizing_integration_owners"]),
        text(&["data", "component_type"]),
        text(&["attachment_size_limit"]),
    ]
    .map(|part| part.unwrap_or_else(|| "-".to_owned()))
    .join(" ");
    let reply = Reply::new().content(line);
    interaction.responder.reply(reply).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_interaction_can_come_from_anywhere() {
    use rda_model::component::MessageComponentType;
    use rda_model::interaction::InteractionContextType;

    let bot = TestBot::new(|router| {
        router
            .command("where", describe)
            .component("pick", describe)
    });
    let message = serde_json::json!({"content": "Request 12"});
    bot.click("pick", 77)
        .guild(5)
        .channel(9)
        .message_fields(message)
        .send()
        .await
        .assert_replied_with(r#""Request 12" "9" - "5" - - 2 -"#);
    bot.select("pick", 77, &["8"])
        .select_kind(MessageComponentType::UserSelect)
        .edit(|interaction| interaction["attachment_size_limit"] = 1024.into())
        .send()
        .await
        .assert_replied_with(r#"- - - - "42" - 5 1024"#);
    // An app that the user has installed, among friends.
    bot.slash("where")
        .guild(5)
        .context(InteractionContextType::PrivateChannel)
        .send()
        .await
        .assert_replied_with(r#"- - 2 - "42" {"1":"42"} - -"#);
    bot.slash("where")
        .context(InteractionContextType::BotDm)
        .send()
        .await
        .assert_replied_with(r#"- - 1 - "42" {"0":"0"} - -"#);
    bot.slash("where")
        .guild(5)
        .user(8)
        .user_installed()
        .send()
        .await
        .assert_replied_with(r#"- - - "5" - {"1":"8"} - -"#);
}

async fn quiz(interaction: IncomingInteraction) -> Result {
    let reply = |text: &str| Reply::new().content(text);
    interaction.responder.reply(reply("Quiz")).await?;
    interaction.responder.followup(reply("One")).await?;
    interaction.responder.followup(reply("Two")).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn followups_get_ids_of_their_own_when_asked_for() {
    let ids = async |bot: TestBot| {
        let out = bot.slash("quiz").send().await;
        let sent = out.replies().filter_map(|reply| reply.sent());
        let ids: Vec<_> = sent.filter_map(|message| message.id).collect();
        assert_eq!(ids.len(), 3, "{out:?}");
        ids
    };
    let bot = || TestBot::new(|router| router.command("quiz", quiz));
    let same = ids(bot()).await;
    assert!(same.iter().all(|id| id.get() == 900), "{same:?}");
    let own = ids(bot().own_message_ids()).await;
    assert_eq!(own[0].get(), 900, "the first answer keeps it");
    assert!(own[1] != own[2] && own[1].get() != 900, "{own:?}");
}
