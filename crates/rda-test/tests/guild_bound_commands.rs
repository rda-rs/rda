//! Commands that belong to certain servers only
//! (`ClientBuilder::guild_commands`).

#![cfg(feature = "gateway")]

use rda::client::{Client, ClientBuilder};
use rda::interaction::commands::CommandInfo;
use rda::prelude::*;
use rda_http::route::Method;
use rda_model::gateway::Intents;
use rda_model::secret::Token;
use rda_test::client::{TestClient, TestGuild};
use serde_json::Value;

const GLOBAL: &str = "/applications/{application_id}/commands";
const GUILD: &str = "/applications/{application_id}/guilds/{guild_id}/commands";
const SUPPORT: GuildId = GuildId::new(100).unwrap();
const OTHER: GuildId = GuildId::new(200).unwrap();

/// Anyone's command
#[command]
async fn ping(ctx: Ctx) -> Result {
    ctx.reply("Pong!").await?;
    Ok(())
}

/// The team's command
#[command(prefix)]
async fn staff(ctx: Ctx) -> Result {
    ctx.reply("Hello, team!").await?;
    Ok(())
}

/// Lists what can be used here
#[command]
async fn list(ctx: Ctx) -> Result {
    let commands = ctx.available_commands().await?;
    let names: Vec<_> = commands.iter().map(CommandInfo::mention).collect();
    ctx.reply(names.join(" ")).await?;
    Ok(())
}

/// A server's own commands.
async fn custom(ctx: Ctx) -> Result {
    let name = ctx.command_name().unwrap_or_default();
    ctx.reply(format!("custom {name}")).await?;
    Ok(())
}

fn my_bot(client: ClientBuilder) -> ClientBuilder {
    client
        .commands((ping, list))
        .intents(Intents::MESSAGE_CONTENT)
        .prefix(PrefixConfig::new().prefix("!"))
        .guild_commands([SUPPORT], staff)
}

/// The bot in both servers.
async fn started(setup: impl FnOnce(ClientBuilder) -> ClientBuilder) -> TestClient {
    let servers = [100, 200].map(|id| TestGuild::new(id).channel(id + 1, "general"));
    TestClient::start_in(servers, setup).await
}

fn names(body: &[u8]) -> Vec<String> {
    let commands: Vec<Value> = serde_json::from_slice(body).unwrap();
    let name = |command: &Value| command["name"].as_str().unwrap().to_owned();
    commands.iter().map(name).collect()
}

#[rda::test]
async fn they_are_synced_to_their_server_and_answer_only_there() {
    let bot = started(my_bot).await;

    let own = bot.discord().calls_to(Method::Put, GUILD);
    assert_eq!(own.len(), 1);
    assert!(own[0].path_and_query.contains("/guilds/100/"));
    assert_eq!(names(&own[0].body), ["staff"]);
    for call in bot.discord().calls_to(Method::Put, GLOBAL) {
        assert!(!names(&call.body).contains(&"staff".to_owned()));
    }

    let here = bot.slash("staff").guild(100).send().await;
    here.assert_replied_with("Hello, team!");
    // Another server's own command with that name is not this one.
    let there = bot.slash("staff").guild(200).send().await;
    assert_ne!(there.reply().unwrap().content(), Some("Hello, team!"));

    let here = bot.slash("list").guild(100).send().await;
    let listed = here.reply().unwrap().content().unwrap().to_owned();
    assert!(listed.contains("</staff:"), "{listed}");
    let there = bot.slash("list").guild(200).send().await;
    let listed = there.reply().unwrap().content().unwrap().to_owned();
    assert!(!listed.contains("staff"), "{listed}");
    bot.stop().await;
}

#[rda::test]
async fn prefix_uses_work_only_there_too() {
    let bot = started(my_bot).await;
    bot.say(200, 201, 7, "!staff").await;
    assert!(bot.discord().sent_messages().is_empty());
    bot.say(100, 101, 7, "!staff").await;
    let sent = bot.discord().sent_messages();
    assert_eq!(sent[0].content.as_deref(), Some("Hello, team!"));
    bot.stop().await;
}

#[rda::test]
async fn commands_made_at_run_time_stay() {
    let bot = started(|client| my_bot(client).unknown_command(custom)).await;

    // Replacing the list would remove them.
    assert!(bot.discord().calls_to(Method::Put, GUILD).is_empty());
    let added = bot.discord().calls_to(Method::Post, GUILD);
    assert_eq!(added.len(), 1);
    let there = bot.slash("staff").guild(200).send().await;
    there.assert_replied_with("custom staff");
    bot.stop().await;
}

#[test]
fn names_are_unique_across_the_bot() {
    let build = |client: ClientBuilder| client.build().unwrap_err().to_string();
    let client = || Client::builder(Token::new("test.token").unwrap());
    let error = build(client().commands(ping).guild_commands([SUPPORT], ping));
    assert!(error.contains("`ping` is registered twice"), "{error}");
    let twice = client().guild_commands([SUPPORT], staff);
    let error = build(twice.guild_commands([OTHER], staff));
    assert!(error.contains("`staff` is registered twice"), "{error}");
    assert!(
        client()
            .guild_commands([SUPPORT, OTHER], staff)
            .build()
            .is_ok()
    );
}
