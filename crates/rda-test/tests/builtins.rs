//! The ready-made `/help` and `/ping` commands, through `TestBot`.

use rda::builtins;
use rda::interaction::builder::{BuiltCommand, CommandBuilder, GroupBuilder};
use rda::interaction::ctx::Ctx;
use rda::model::command::CommandOption;
use rda_test::bot::TestBot;
use serde_json::Value;

fn command(name: &str, description: &str) -> BuiltCommand {
    CommandBuilder::slash(name, description).handler(async |ctx: Ctx| {
        ctx.reply("done").await?;
        Ok(())
    })
}

/// The first embed of the first reply.
fn embed(out: &rda_test::bot::TestOutcome) -> Value {
    out.reply().expect("a reply").message().expect("a message")["embeds"][0].clone()
}

#[tokio::test(start_paused = true)]
async fn help_lists_commands_and_subcommands_by_path() {
    let tag = GroupBuilder::new("tag", "Manages tags")
        .subcommand(
            CommandBuilder::slash("add", "Adds a tag")
                .option(CommandOption::string("name", "The tag's name").required())
                .handler(async |ctx: Ctx| {
                    ctx.reply("added").await?;
                    Ok(())
                }),
        )
        .subcommand(command("list", "Lists the tags"))
        .build();
    let bot = TestBot::new(|router| {
        router
            .register(command("roll", "Rolls a die"))
            .register(tag)
            .register(builtins::help())
    });
    let out = bot.slash("help").send().await;
    assert!(out.reply().unwrap().ephemeral());
    let shown = embed(&out);
    assert_eq!(shown["title"], "Commands");
    assert_eq!(
        shown["description"],
        "`/help`: Lists the bot's commands\n`/roll`: Rolls a die\n`/tag add`: Adds a tag\n\
         `/tag list`: Lists the tags"
    );
    assert!(shown.get("footer").is_none(), "one page has no footer");

    let out = bot.slash("help").option("command", "tag add").send().await;
    let shown = embed(&out);
    assert_eq!(shown["title"], "/tag add");
    assert_eq!(
        shown["description"],
        "Adds a tag\n\n**Options**\n`name`: The tag's name (required)"
    );

    let out = bot.slash("help").option("command", "/tag").send().await;
    let shown = embed(&out);
    assert_eq!(shown["title"], "/tag");
    assert_eq!(
        shown["description"],
        "`/tag add`: Adds a tag\n`/tag list`: Lists the tags"
    );

    let out = bot.slash("help").option("command", "ta").send().await;
    assert_eq!(embed(&out)["description"], "There is no such command.");
}

#[tokio::test(start_paused = true)]
async fn help_pages_long_lists_and_speaks_german() {
    let bot = TestBot::new(|mut router| {
        for n in 0..25 {
            router = router.register(command(&format!("command-{n:02}"), "Does a thing"));
        }
        router.register(builtins::help())
    });
    let first = embed(&bot.slash("help").send().await);
    assert_eq!(first["description"].as_str().unwrap().lines().count(), 20);
    assert_eq!(first["footer"]["text"], "Page 1 of 2");

    let out = bot
        .slash("help")
        .option("page", 7)
        .locale("de")
        .send()
        .await;
    let second = embed(&out);
    assert_eq!(second["title"], "Befehle");
    assert_eq!(second["footer"]["text"], "Seite 2 von 2");
    let lines: Vec<&str> = second["description"].as_str().unwrap().lines().collect();
    assert_eq!(lines.len(), 6);
    assert_eq!(lines[5], "`/help`: Zeigt die Befehle des Bots");
}

#[tokio::test(start_paused = true)]
async fn ping_answers_then_shows_the_round_trip() {
    let bot = TestBot::new(|router| router.register(builtins::ping()));
    let out = bot.slash("ping").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Pong!"));
    let edit = out.edits().last().expect("the answer is edited");
    let content = edit.content().unwrap();
    assert!(content.starts_with("Pong!\nREST round trip: "), "{content}");
    assert!(content.ends_with(" ms"), "{content}");
    assert!(
        !content.contains("Gateway"),
        "a bot without shards has no heartbeat: {content}"
    );

    let out = bot.slash("ping").locale("de").send().await;
    let content = out.edits().last().unwrap().content().unwrap().to_owned();
    assert!(content.contains("REST-Umlaufzeit: "), "{content}");
}

#[test]
fn builtins_carry_german_descriptions() {
    use rda::interaction::command::Command;
    let help = builtins::help().spec().normalized();
    assert_eq!(
        help.as_value()["description_localizations"]["de"],
        "Zeigt die Befehle des Bots"
    );
    let ping = builtins::ping().spec().normalized();
    assert_eq!(ping.name(), "ping");
    for spec in [builtins::help().spec(), builtins::ping().spec()] {
        spec.validate().expect("a definition Discord accepts");
    }
}
