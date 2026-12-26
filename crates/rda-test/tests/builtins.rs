//! The ready-made `/help` and `/ping` commands, through `TestBot`.

#![cfg(feature = "gateway")]

use rda::builtins;
use rda::interaction::builder::{BuiltCommand, CommandBuilder, GroupBuilder};
use rda::interaction::ctx::Ctx;
use rda::model::command::{CommandOption, CommandSpec};
use rda::model::interaction::InteractionContextType;
use rda::model::permissions::Permissions;
use rda::model::user::Locale;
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

/// The commands of a bot with 45 commands in three categories, of which one is
/// for the staff.
fn large_bot() -> TestBot {
    TestBot::new(|mut router| {
        for (category, count) in [("Fun", 25), ("Moderation", 1), ("Tools", 19)] {
            for n in 0..count {
                let mut command =
                    CommandBuilder::slash(format!("{}-{n:02}", category.to_lowercase()), "A thing")
                        .category(category);
                if category == "Moderation" {
                    command = command.permissions(Permissions::BAN_MEMBERS);
                }
                router = router.register(command.handler(async |ctx: Ctx| {
                    ctx.reply("done").await?;
                    Ok(())
                }));
            }
        }
        router.register(builtins::help())
    })
}

/// The custom IDs of the buttons and menus below a message, with `!` before
/// those that are disabled.
fn below(message: &Value) -> Vec<String> {
    let rows = message["components"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    rows.iter()
        .flat_map(|row| row["components"].as_array().cloned().unwrap_or_default())
        .map(|part| {
            let off = if part["disabled"] == true { "!" } else { "" };
            format!("{off}{}", part["custom_id"].as_str().unwrap())
        })
        .collect()
}

/// A click of a member without special permissions.
async fn click(invocation: rda_test::bot::Invocation<'_>) -> rda_test::bot::TestOutcome {
    invocation
        .guild(1)
        .member_permissions(Permissions::SEND_MESSAGES)
        .send()
        .await
}

#[tokio::test(start_paused = true)]
async fn help_turns_its_pages_and_filters_by_category() {
    let bot = large_bot();
    let out = bot
        .slash("help")
        .guild(1)
        .member_permissions(Permissions::SEND_MESSAGES)
        .send()
        .await;
    let first = out.reply().unwrap().message().unwrap().clone();
    // The menu, "back" and "next". A member who may not ban does not learn
    // of the category that has nothing for them.
    assert_eq!(
        below(&first),
        ["rda:help:menu", "!rda:help:0:-", "rda:help:2:-"]
    );
    let menu = &first["components"][0]["components"][0]["options"];
    let labels: Vec<&str> = menu
        .as_array()
        .unwrap()
        .iter()
        .map(|option| option["label"].as_str().unwrap())
        .collect();
    assert_eq!(labels, ["All commands", "Fun", "Tools"]);
    assert_eq!(first["embeds"][0]["footer"]["text"], "Page 1 of 3");

    let out = click(bot.click("rda:help:3:-", 900)).await;
    let last = out.responses()[0].message().unwrap().clone();
    assert_eq!(last["embeds"][0]["footer"]["text"], "Page 3 of 3");
    assert_eq!(
        below(&last),
        ["rda:help:menu", "rda:help:2:-", "!rda:help:4:-"]
    );

    // "Tools": one page, but the menu stays to get back.
    let value = |label: &str| {
        let options = menu.as_array().unwrap();
        let option = options.iter().find(|option| option["label"] == label);
        option.unwrap()["value"].as_str().unwrap().to_owned()
    };
    let out = click(bot.select("rda:help:menu", 900, &[&value("Tools")])).await;
    let one = out.responses()[0].message().unwrap().clone();
    let text = one["embeds"][0]["description"].as_str().unwrap();
    assert!(text.starts_with("**Tools**\n`/tools-00`"), "{text}");
    assert!(!text.contains("fun-"), "{text}");
    assert_eq!(below(&one), ["rda:help:menu"]);
    let out = click(bot.select("rda:help:menu", 900, &[&value("Fun")])).await;
    let fun = out.responses()[0].message().unwrap().clone();
    let next = below(&fun)[2].clone();
    assert_eq!(next, format!("rda:help:2:{}", value("Fun")));

    // A release with another category that sorts first: the button still
    // means "Fun". One that knows no "Fun" shows everything.
    let later = TestBot::new(|router| {
        let command = |name: &str, category: &str| {
            CommandBuilder::slash(name, "A thing")
                .category(category)
                .handler(async |_: Ctx| Ok(()))
        };
        router
            .register(command("audit", "Admin"))
            .register(command("dance", "Fun"))
    });
    let out = click(later.click(&next, 900)).await;
    let text = out.responses()[0].message().unwrap()["embeds"][0]["description"].clone();
    assert_eq!(text, "**Fun**\n`/dance`: A thing");
    let out = click(later.click("rda:help:1:2", 900)).await;
    let text = out.responses()[0].message().unwrap()["embeds"][0]["description"].clone();
    assert!(text.as_str().unwrap().contains("audit"), "{text}");
}

#[tokio::test(start_paused = true)]
async fn help_shows_what_the_member_may_use() {
    let bot = large_bot();
    for (permissions, page, sees) in [
        (Permissions::BAN_MEMBERS, 2, true),
        (Permissions::ADMINISTRATOR, 2, true),
        (Permissions::SEND_MESSAGES, 2, false),
    ] {
        let out = bot
            .slash("help")
            .option("page", page)
            .guild(1)
            .member_permissions(permissions)
            .send()
            .await;
        let text = embed(&out)["description"].as_str().unwrap().to_owned();
        assert_eq!(text.contains("moderation-00"), sees, "{permissions:?}");
    }
    // Asked for by name it is no secret.
    let out = bot
        .slash("help")
        .option("command", "moderation-00")
        .guild(1)
        .send()
        .await;
    assert_eq!(embed(&out)["title"], "/moderation-00");
}

#[tokio::test(start_paused = true)]
async fn ping_answers_then_shows_the_round_trip() {
    let bot = TestBot::new(|router| router.register(builtins::ping()));
    let out = bot.slash("ping").send().await;
    out.assert_replied_with("Pong!");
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

#[tokio::test(start_paused = true)]
async fn help_leaves_hidden_commands_out_and_shows_them_to_owners_by_name() {
    use rda::interaction::command::Owners;
    use rda_model::id::UserId;

    let owner = UserId::new(42).unwrap();
    let tag = GroupBuilder::new("tag", "Manages tags")
        .subcommand(command("add", "Adds a tag"))
        .subcommand(
            CommandBuilder::slash("purge", "Removes every tag")
                .hidden()
                .handler(async |ctx: Ctx| {
                    ctx.reply("purged").await?;
                    Ok(())
                }),
        )
        .build();
    let bot = TestBot::new(|router| {
        router
            .state(Owners::new([owner]))
            .register(command("roll", "Rolls a die"))
            .register(tag)
            .register(builtins::help())
            .register(builtins::register())
            .register(builtins::servers().hidden_if(false))
    });
    // `servers` is listed, but only the owners may use it.
    let out = bot.slash("help").user(42).send().await;
    assert_eq!(
        embed(&out)["description"],
        "`/help`: Lists the bot's commands\n`/roll`: Rolls a die\n\
         `/servers`: Lists the servers the bot is in\n`/tag add`: Adds a tag"
    );
    let out = bot.slash("help").user(7).send().await;
    assert_eq!(
        embed(&out)["description"],
        "`/help`: Lists the bot's commands\n`/roll`: Rolls a die\n`/tag add`: Adds a tag"
    );

    // Asked for by name, only an owner sees a hidden command.
    let out = bot
        .slash("help")
        .option("command", "register")
        .user(7)
        .send()
        .await;
    assert_eq!(embed(&out)["description"], "There is no such command.");
    let out = bot
        .slash("help")
        .option("command", "tag purge")
        .user(7)
        .send()
        .await;
    assert_eq!(embed(&out)["description"], "There is no such command.");
    let out = bot
        .slash("help")
        .option("command", "tag")
        .user(7)
        .send()
        .await;
    assert_eq!(embed(&out)["description"], "`/tag add`: Adds a tag");

    let out = bot
        .slash("help")
        .option("command", "register")
        .user(42)
        .send()
        .await;
    assert_eq!(embed(&out)["title"], "/register");
    let out = bot
        .slash("help")
        .option("command", "tag")
        .user(42)
        .send()
        .await;
    assert_eq!(
        embed(&out)["description"],
        "`/tag add`: Adds a tag\n`/tag purge`: Removes every tag"
    );

    // Hidden commands still run.
    let out = bot.subcommand("tag", &["purge"]).user(7).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("purged"));
}

/// Hides itself
#[rda::command(hidden)]
async fn secret(ctx: Ctx) -> rda::Result {
    ctx.reply("found").await?;
    Ok(())
}

/// Shows something
#[rda::command(name = "show")]
async fn backstage_show(ctx: Ctx) -> rda::Result {
    ctx.reply("shown").await?;
    Ok(())
}

/// Backstage tools
#[rda::group(subcommands(backstage_show, secret))]
pub struct backstage;

/// Hidden tools
#[rda::group(hidden, subcommands(backstage_show))]
pub struct tools;

#[test]
fn the_hidden_key_marks_commands_and_groups() {
    use rda::interaction::command::Command;

    assert!(secret.is_hidden());
    assert!(!backstage_show.is_hidden());
    assert!(!backstage.is_hidden());
    assert!(!backstage.is_hidden_at(&["show"]));
    assert!(backstage.is_hidden_at(&["secret"]));
    assert!(tools.is_hidden());
    assert!(tools.is_hidden_at(&["show"]));
}

/// Shuts the bot down
#[rda::command(owners_only)]
async fn shutdown(ctx: Ctx) -> rda::Result {
    ctx.reply("bye").await?;
    Ok(())
}

/// Reloads the configuration
#[rda::command(name = "reload", owners_only)]
async fn admin_reload(ctx: Ctx) -> rda::Result {
    ctx.reply("reloaded").await?;
    Ok(())
}

/// Shows the configuration
#[rda::command(name = "show")]
async fn admin_show(ctx: Ctx) -> rda::Result {
    ctx.reply("config").await?;
    Ok(())
}

/// Configuration
#[rda::group(subcommands(admin_show, admin_reload))]
pub struct config;

/// Maintenance tools
#[rda::group(owners_only, subcommands(admin_show))]
pub struct maintenance;

#[tokio::test(start_paused = true)]
async fn help_shows_owner_only_commands_to_the_owners_only() {
    use rda::interaction::command::{Command, Owners};
    use rda_model::id::UserId;

    assert!(shutdown.is_owners_only_at(&[]));
    assert!(!config.is_owners_only_at(&["show"]));
    assert!(config.is_owners_only_at(&["reload"]));
    assert!(maintenance.is_owners_only_at(&["show"]));

    let bot = TestBot::new(|router| {
        router
            .state(Owners::new([UserId::new(42).unwrap()]))
            .register(command("roll", "Rolls a die"))
            .register(shutdown)
            .register(config)
            .register(maintenance)
            .register(builtins::help())
    });
    let out = bot.slash("help").user(42).send().await;
    assert_eq!(
        embed(&out)["description"],
        "`/config reload`: Reloads the configuration\n\
         `/config show`: Shows the configuration\n\
         `/help`: Lists the bot's commands\n\
         `/maintenance show`: Shows the configuration\n\
         `/roll`: Rolls a die\n`/shutdown`: Shuts the bot down"
    );
    let out = bot.slash("help").user(7).send().await;
    assert_eq!(
        embed(&out)["description"],
        "`/config show`: Shows the configuration\n\
         `/help`: Lists the bot's commands\n`/roll`: Rolls a die"
    );

    // By name: the owners see them, everyone else gets "no such command".
    for (query, owner_title) in [
        ("shutdown", "/shutdown"),
        ("config reload", "/config reload"),
        ("maintenance show", "/maintenance show"),
    ] {
        let out = bot
            .slash("help")
            .option("command", query)
            .user(7)
            .send()
            .await;
        assert_eq!(
            embed(&out)["description"],
            "There is no such command.",
            "{query}"
        );
        let out = bot
            .slash("help")
            .option("command", query)
            .user(42)
            .send()
            .await;
        assert_eq!(embed(&out)["title"], owner_title);
    }
    let out = bot
        .slash("help")
        .option("command", "maintenance")
        .user(7)
        .send()
        .await;
    assert_eq!(embed(&out)["description"], "There is no such command.");
    let out = bot
        .slash("help")
        .option("command", "config")
        .user(7)
        .send()
        .await;
    assert_eq!(
        embed(&out)["description"],
        "`/config show`: Shows the configuration"
    );
}

const GLOBAL_COMMANDS: &str = "/applications/{application_id}/commands";

#[tokio::test(start_paused = true)]
async fn register_clears_the_global_commands_only_when_confirmed() {
    use rda::interaction::command::Owners;
    use rda_http::route::Method;
    use rda_model::id::UserId;
    use rda_test::mock::MockResponse;

    let owner = UserId::new(42).unwrap();
    let bot = TestBot::new(|router| {
        router
            .state(Owners::new([owner]))
            .register(builtins::register())
    });
    bot.discord()
        .respond_always(Method::Get, GLOBAL_COMMANDS, MockResponse::json(200, "[]"));
    bot.discord()
        .respond_always(Method::Put, GLOBAL_COMMANDS, MockResponse::json(200, "[]"));

    let out = bot
        .slash("register")
        .option("target", "clear-global")
        .user(42)
        .send()
        .await;
    let answer = out.reply().unwrap();
    assert!(answer.ephemeral());
    let text = answer.content().unwrap();
    assert!(text.contains("`register clear-global confirm`"), "{text}");
    assert!(
        bot.discord()
            .calls_to(Method::Put, GLOBAL_COMMANDS)
            .is_empty()
    );

    // Someone else cannot clear them, confirmed or not.
    let out = bot
        .slash("register")
        .option("target", "clear-global")
        .option("confirm", true)
        .user(7)
        .send()
        .await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ Only the bot's owners can use this.")
    );
    assert!(
        bot.discord()
            .calls_to(Method::Put, GLOBAL_COMMANDS)
            .is_empty()
    );

    let out = bot
        .slash("register")
        .option("target", "clear-global")
        .option("confirm", true)
        .user(42)
        .locale("de")
        .send()
        .await;
    let text = out.reply().unwrap().content().unwrap();
    assert!(
        text.starts_with("Die globalen Befehle des Bots wurden entfernt."),
        "{text}"
    );
    let calls = bot.discord().calls_to(Method::Put, GLOBAL_COMMANDS);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].body.as_ref(), b"[]");
}

#[tokio::test(start_paused = true)]
async fn help_in_a_dm_leaves_out_what_only_servers_have() {
    let bot = TestBot::new(|router| {
        router
            .register(
                CommandBuilder::from_spec(
                    CommandSpec::slash("kick", "Kicks").contexts([InteractionContextType::Guild]),
                )
                .handler(async |_: Ctx| Ok(())),
            )
            .register(
                CommandBuilder::from_spec(
                    CommandSpec::slash("roll", "Rolls a die")
                        .name_localization(Locale::De, "wuerfeln")
                        .description_localization(Locale::De, "Wirft einen Würfel"),
                )
                .handler(async |_: Ctx| Ok(())),
            )
            .register(builtins::help())
    });
    let list =
        |out: rda_test::bot::TestOutcome| embed(&out)["description"].as_str().unwrap().to_owned();
    let dm = list(bot.slash("help").send().await);
    assert!(!dm.contains("kick") && dm.contains("roll"), "{dm}");
    let server = list(bot.slash("help").guild(1).send().await);
    assert!(server.contains("kick"), "{server}");

    // German users know the command by its German name.
    let german = list(bot.slash("help").locale("de").send().await);
    assert!(german.contains("`/wuerfeln`: Wirft"), "{german}");
    for name in ["wuerfeln", "roll"] {
        let out = bot
            .slash("help")
            .option("command", name)
            .locale("de")
            .send()
            .await;
        assert_eq!(embed(&out)["title"], "/wuerfeln", "{name}");
    }
}

#[tokio::test(start_paused = true)]
async fn register_asks_before_it_removes_a_servers_own_commands() {
    use rda::interaction::command::Owners;
    use rda_http::route::Method;
    use rda_model::id::UserId;
    use rda_test::mock::MockResponse;

    const GUILD: &str = "/applications/{application_id}/guilds/{guild_id}/commands";
    let bot = TestBot::new(|router| {
        router
            .state(Owners::new([UserId::new(42).unwrap()]))
            .register(builtins::register())
    });
    bot.discord().respond_always(
        Method::Get,
        GUILD,
        MockResponse::json(
            200,
            r#"[{"id": "5", "name": "faq", "type": 1, "description": "x"}]"#,
        ),
    );
    bot.discord()
        .respond_always(Method::Put, GUILD, MockResponse::json(200, "[]"));
    for target in ["clear-guild", "guild"] {
        let out = bot
            .slash("register")
            .option("target", target)
            .guild(1)
            .user(42)
            .send()
            .await;
        let text = out.reply().unwrap().content().unwrap().to_owned();
        assert!(
            text.contains("`faq`") && text.contains(&format!("`register {target} confirm`")),
            "{text}"
        );
        assert!(bot.discord().calls_to(Method::Put, GUILD).is_empty());
    }
    let out = bot
        .slash("register")
        .option("target", "clear-guild")
        .option("confirm", true)
        .guild(1)
        .user(42)
        .send()
        .await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("Removed this server's commands.")
    );
    assert_eq!(bot.discord().calls_to(Method::Put, GUILD).len(), 1);
}

#[derive(rda::Choice, Clone, Copy, Debug)]
enum List {
    Short,
    Long,
}

/// Bans somebody
#[rda::command(help = "The reason is shown in the audit log.\nExample: `/ban user:@sam`")]
async fn ban(
    ctx: Ctx,
    #[option(desc = "How long", min = 1, max = 7)] days: i64,
    #[option(desc = "Which list")] list: Option<List>,
) -> rda::Result {
    let _ = (ctx, days, list);
    Ok(())
}

/// Keeps order
#[rda::group(subcommands(ban), help = "For moderators.")]
struct staff;

#[tokio::test(start_paused = true)]
async fn help_shows_the_longer_text_of_a_command() {
    use rda::interaction::command::Command as _;

    let bot = TestBot::new(|router| {
        router
            .register(ban)
            .register(staff)
            .register(builtins::help())
    });
    let out = bot.slash("help").option("command", "ban").send().await;
    let text = embed(&out)["description"].as_str().unwrap().to_owned();
    assert!(
        text.starts_with(
            "Bans somebody\n\nThe reason is shown in the audit log.\nExample: `/ban user:@sam`\n\n"
        ),
        "{text}"
    );

    assert_eq!(staff.help_at(&[]).as_deref(), Some("For moderators."));
    assert!(staff.help_at(&["ban"]).unwrap().starts_with("The reason"));
    assert_eq!(staff.help_at(&["kick"]), None);
    let built = GroupBuilder::new("built", "Made at run time")
        .subcommand(command("add", "Adds"))
        .help("Text")
        .build();
    assert_eq!(built.help_at(&[]).as_deref(), Some("Text"));
    assert_eq!(built.help_at(&["add"]), None);
}

/// Tells about the options of `ban`
#[rda::command]
async fn describe(ctx: Ctx) -> rda::Result {
    let all = ctx.commands();
    let found = all.iter().find(|command| command.name == "ban").unwrap();
    let [days, list] = found.options.as_slice() else {
        panic!("{found:?}");
    };
    assert_eq!(days.kind, rda::model::command::OptionKind::Integer);
    assert_eq!((days.min_value, days.max_value), (Some(1.0), Some(7.0)));
    assert!(days.required && days.choices.is_empty() && !days.autocomplete);
    let choices: Vec<_> = list.choices.iter().map(|one| one.name.as_str()).collect();
    assert_eq!(choices, ["Short", "Long"]);
    ctx.reply("fine").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn the_list_of_commands_knows_what_an_option_takes() {
    let bot = TestBot::new(|router| router.register(ban).register(describe));
    let out = bot.slash("describe").send().await;
    out.assert_replied_with("fine");
}
