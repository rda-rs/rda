//! Commands built without macros, through `TestBot`.

#![cfg(feature = "gateway")]

use std::sync::atomic::{AtomicU64, Ordering};

use rda::interaction::builder::CommandBuilder;
use rda::interaction::command::Command;
use rda::interaction::cooldown::Cooldown;
use rda::interaction::ctx::{Ctx, State};
use rda::model::command::{CommandOption, OptionKind};
use rda_base::time::mins;
use rda_model::id::MessageId;
use rda_test::bot::TestBot;

#[derive(Default)]
struct Counter(AtomicU64);

#[tokio::test(start_paused = true)]
async fn built_commands_read_options_and_extractors() {
    let roll = CommandBuilder::slash("roll", "Rolls a die")
        .option(
            CommandOption::new(OptionKind::Integer, "sides", "Number of sides")
                .value_range(Some(2.0), Some(100.0)),
        )
        .handler(async |ctx: Ctx| {
            let sides: Option<i64> = ctx.option("sides")?;
            ctx.reply(format!("d{}", sides.unwrap_or(6))).await?;
            Ok(())
        });
    let count = CommandBuilder::slash("count", "Counts uses")
        .ephemeral()
        .cooldown(Cooldown::per_user(mins(1)).uses(2))
        .handler(async |ctx: Ctx, State(counter): State<Counter>| {
            let total = counter.0.fetch_add(1, Ordering::Relaxed) + 1;
            ctx.reply(format!("Used {total} times")).await?;
            Ok(())
        });
    assert_eq!(roll.spec().name(), "roll");

    let bot = TestBot::new(|router| {
        router
            .state(Counter::default())
            .register(roll)
            .register(count)
    });
    let out = bot.slash("roll").option("sides", 20).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("d20"));
    let out = bot.slash("roll").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("d6"));

    for expected in ["Used 1 times", "Used 2 times"] {
        let out = bot.slash("count").send().await;
        let reply = out.reply().unwrap();
        assert_eq!(reply.content(), Some(expected));
        assert!(reply.ephemeral());
    }
    let out = bot.slash("count").send().await;
    assert!(
        out.reply()
            .unwrap()
            .content()
            .unwrap()
            .contains("Slow down")
    );
}

#[derive(rda::Modal)]
#[modal(title = "Rename")]
struct Rename {
    #[input(label = "New name", max_length = 32)]
    name: String,
}

#[tokio::test(start_paused = true)]
async fn built_components_and_modals_route_by_prefix() {
    use rda::interaction::builder::{ComponentBuilder, ModalHandlerBuilder};
    use rda::interaction::component::ComponentCtx;
    use rda::interaction::modal::ModalCtx;

    let vote = ComponentBuilder::new("vote:").handler(
        async |ctx: ComponentCtx, State(counter): State<Counter>| {
            counter.0.fetch_add(1, Ordering::Relaxed);
            let answer = ctx.custom_id().trim_start_matches("vote:").to_owned();
            ctx.reply(format!("Voted {answer}")).await?;
            Ok(())
        },
    );
    let rename = ModalHandlerBuilder::new("rename").handler(async |ctx: ModalCtx| {
        let form: Rename = ctx.form()?;
        ctx.reply(format!("Renamed to {}", form.name)).await?;
        Ok(())
    });
    let bot = TestBot::new(|router| {
        router
            .state(Counter::default())
            .register_component(vote)
            .register_modal(rename)
    });
    let out = bot.click("vote:yes", 5).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Voted yes"));
    let out = bot.submit("rename", &[("name", "General")]).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Renamed to General"));
}

#[tokio::test(start_paused = true)]
async fn built_commands_run_checks_and_complete_options() {
    use rda::interaction::autocomplete::AutocompleteCtx;

    let colors = ["red", "green", "blue"];
    let paint = CommandBuilder::slash("paint", "Paints in a color")
        .option(
            CommandOption::new(OptionKind::String, "color", "The color")
                .required()
                .autocomplete(),
        )
        .check(async |ctx: Ctx| ctx.guild_id().map(|_| ()))
        .autocomplete(
            "color",
            move |_ctx: AutocompleteCtx, typed: String| async move {
                colors
                    .iter()
                    .filter(|color| color.starts_with(&typed))
                    .copied()
                    .collect::<Vec<_>>()
            },
        )
        .handler(async |ctx: Ctx| {
            let color: String = ctx.option("color")?;
            ctx.reply(format!("Painted {color}")).await?;
            Ok(())
        });
    let bot = TestBot::new(|router| router.register(paint));
    let out = bot.slash("paint").option("color", "red").send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ This only works in a server.")
    );
    let out = bot
        .slash("paint")
        .option("color", "red")
        .guild(4)
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("Painted red"));
    // The check runs on autocomplete too: outside a server, no
    // suggestions and no error message.
    let out = bot
        .autocomplete("paint")
        .focused("color", "gr")
        .send()
        .await;
    assert_eq!(out.responses().len(), 1);
    assert!(out.suggestions().is_empty());
    let out = bot
        .autocomplete("paint")
        .focused("color", "gr")
        .guild(4)
        .send()
        .await;
    let names: Vec<_> = out
        .suggestions()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(names, ["green"]);
}

#[tokio::test(start_paused = true)]
async fn built_groups_route_down_the_path_and_mix_with_macros() {
    use rda::interaction::builder::GroupBuilder;

    let add = CommandBuilder::slash("add", "Adds a tag")
        .option(CommandOption::new(OptionKind::String, "name", "Tag name").required())
        .handler(async |ctx: Ctx| {
            let name: String = ctx.option("name")?;
            ctx.reply(format!("Added {name}")).await?;
            Ok(())
        });
    let reset = CommandBuilder::slash("reset", "Resets the settings").handler(async |ctx: Ctx| {
        ctx.reply("Reset").await?;
        Ok(())
    });
    let config = GroupBuilder::new("config", "Tag settings")
        .subcommand(reset)
        .build();
    let tag = GroupBuilder::new("tag", "Manages tags")
        .subcommand(add)
        .subcommand(config)
        .ephemeral()
        .check(async |ctx: Ctx| ctx.guild_id().map(|_| ()))
        .build();
    let spec = tag.spec();
    assert_eq!(spec.name(), "tag");

    let bot = TestBot::new(|router| router.register(tag));
    let out = bot
        .subcommand("tag", &["add"])
        .option("name", "rules")
        .guild(1)
        .send()
        .await;
    let reply = out.reply().unwrap();
    assert_eq!(reply.content(), Some("Added rules"));
    assert!(reply.ephemeral(), "inherited from the group");
    let out = bot
        .subcommand("tag", &["config", "reset"])
        .guild(1)
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("Reset"));
    let out = bot.subcommand("tag", &["config", "reset"]).send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ This only works in a server.")
    );
}

#[test]
fn sixty_four_commands_register_as_one_tuple() {
    fn cmd(name: &'static str) -> rda::interaction::builder::BuiltCommand {
        CommandBuilder::slash(name, "A command").handler(async |ctx: Ctx| {
            ctx.reply("ok").await?;
            Ok(())
        })
    }
    let client =
        rda::client::Client::builder(rda::model::secret::Token::new("test.token").unwrap())
            .commands((
                cmd("c0"),
                cmd("c1"),
                cmd("c2"),
                cmd("c3"),
                cmd("c4"),
                cmd("c5"),
                cmd("c6"),
                cmd("c7"),
                cmd("c8"),
                cmd("c9"),
                cmd("c10"),
                cmd("c11"),
                cmd("c12"),
                cmd("c13"),
                cmd("c14"),
                cmd("c15"),
                cmd("c16"),
                cmd("c17"),
                cmd("c18"),
                cmd("c19"),
                cmd("c20"),
                cmd("c21"),
                cmd("c22"),
                cmd("c23"),
                cmd("c24"),
                cmd("c25"),
                cmd("c26"),
                cmd("c27"),
                cmd("c28"),
                cmd("c29"),
                cmd("c30"),
                cmd("c31"),
                cmd("c32"),
                cmd("c33"),
                cmd("c34"),
                cmd("c35"),
                cmd("c36"),
                cmd("c37"),
                cmd("c38"),
                cmd("c39"),
                cmd("c40"),
                cmd("c41"),
                cmd("c42"),
                cmd("c43"),
                cmd("c44"),
                cmd("c45"),
                cmd("c46"),
                cmd("c47"),
                cmd("c48"),
                cmd("c49"),
                cmd("c50"),
                cmd("c51"),
                cmd("c52"),
                cmd("c53"),
                cmd("c54"),
                cmd("c55"),
                cmd("c56"),
                cmd("c57"),
                cmd("c58"),
                cmd("c59"),
                cmd("c60"),
                cmd("c61"),
                cmd("c62"),
                cmd("c63"),
            ))
            .build()
            .unwrap();
    assert_eq!(client.commands().len(), 64);
}

#[tokio::test(start_paused = true)]
async fn guild_state_is_one_value_per_guild() {
    use rda::interaction::ctx::GuildState;

    let count = CommandBuilder::slash("count", "Counts uses in this server").handler(
        async |ctx: Ctx, GuildState(counter): GuildState<Counter>| {
            let total = counter.0.fetch_add(1, Ordering::Relaxed) + 1;
            ctx.reply(format!("Used {total} times here")).await?;
            Ok(())
        },
    );
    let maybe = CommandBuilder::slash("maybe", "Works everywhere").handler(
        async |ctx: Ctx, counter: Option<GuildState<Counter>>| {
            let text = match counter {
                Some(counter) => format!("{} here", counter.0.0.load(Ordering::Relaxed)),
                None => "no server".to_owned(),
            };
            ctx.reply(text).await?;
            Ok(())
        },
    );
    let bot = TestBot::new(|router| router.register(count).register(maybe));

    for (guild, expected) in [
        (1, "Used 1 times here"),
        (1, "Used 2 times here"),
        (2, "Used 1 times here"),
    ] {
        let out = bot.slash("count").guild(guild).send().await;
        assert_eq!(out.reply().unwrap().content(), Some(expected));
    }
    let out = bot.slash("count").send().await;
    let text = out.reply().unwrap().content().unwrap().to_owned();
    assert!(text.ends_with("This only works in a server."), "{text}");
    let out = bot.slash("maybe").guild(1).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("2 here"));
    let out = bot.slash("maybe").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("no server"));
}

#[tokio::test(start_paused = true)]
async fn built_components_take_the_limits_of_the_macro() {
    use rda::interaction::builder::ComponentBuilder;
    use rda::interaction::command::Defer;
    use rda::interaction::component::ComponentCtx;
    use rda::model::permissions::Permissions;

    let close = ComponentBuilder::new("close:")
        .defer(Defer::Off)
        .user_permissions(Permissions::MANAGE_THREADS)
        .check(async |ctx: Ctx| {
            if ctx.user_id().get() == 13 {
                rda::bail!("Not today.");
            }
            Ok(())
        })
        .cooldown(Cooldown::per_user(mins(1)))
        .handler(async |ctx: ComponentCtx| {
            ctx.reply("Closed").await?;
            Ok(())
        });
    let bot = TestBot::new(|router| router.register_component(close));
    let click = async |user: u64, permissions: Permissions| {
        let click = bot.click("close:1", 900).guild(5).user(user);
        let out = click.member_permissions(permissions).send().await;
        out.reply().unwrap().content().unwrap().to_owned()
    };
    let refused = click(7, Permissions::SEND_MESSAGES).await;
    assert!(refused.contains("Manage Threads"), "{refused}");
    assert!(
        click(13, Permissions::MANAGE_THREADS)
            .await
            .contains("Not today.")
    );
    assert_eq!(click(7, Permissions::MANAGE_THREADS).await, "Closed");
    let again = click(7, Permissions::MANAGE_THREADS).await;
    assert!(again.contains("Slow down"), "{again}");
}

#[tokio::test(start_paused = true)]
async fn built_commands_can_have_several_cooldowns() {
    let vote = CommandBuilder::slash("vote", "Votes")
        .cooldown(Cooldown::per_user(mins(1)))
        .cooldown(Cooldown::per_guild(mins(4)).uses(2))
        .handler(async |ctx: Ctx| {
            ctx.reply("Voted").await?;
            Ok(())
        });
    let bot = TestBot::new(|router| router.register(vote));
    let vote = async |user: u64| {
        let out = bot.slash("vote").guild(5).user(user).send().await;
        out.reply().unwrap().content().unwrap().to_owned()
    };
    assert_eq!(vote(1).await, "Voted");
    assert!(vote(1).await.contains("60 seconds"), "the user's own");
    assert_eq!(vote(2).await, "Voted");
    let refused = vote(3).await;
    assert!(refused.contains("2 minutes"), "the server's: {refused}");
}

#[derive(rda::Choice, Clone, Copy, Debug)]
#[choice(integer)]
enum Step {
    Down = -1,
    Up = 1,
}

/// Moves the pointer
#[rda::command]
async fn step(ctx: Ctx, to: Step) -> rda::Result {
    ctx.reply(format!("{to:?}")).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_integer_choice_can_be_negative() {
    let bot = TestBot::new(|router| router.register(step));
    let out = bot.slash("step").option("to", -1).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Down"));
    let choices = step.spec().normalized().as_value()["options"][0]["choices"].clone();
    assert_eq!(choices[0]["value"], -1);
    assert_eq!(choices[1]["value"], 1);
}

#[tokio::test(start_paused = true)]
async fn commands_made_by_servers_get_suggestions() {
    use rda::interaction::autocomplete::AutocompleteCtx;

    let bot = TestBot::new(|router| {
        router
            .unknown_autocomplete(async |ctx: AutocompleteCtx, typed: String| {
                vec![format!("{}: {typed}", ctx.command_name())]
            })
            .register(CommandBuilder::slash("known", "Known").handler(async |_: Ctx| Ok(())))
    });
    let out = bot.autocomplete("faq").focused("topic", "ru").send().await;
    let names: Vec<String> = out
        .suggestions()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(names, ["faq: ru"]);
}

/// Bans a member
#[rda::command]
async fn ban(ctx: Ctx) -> rda::Result {
    ctx.reply("banned").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_server_cannot_take_the_name_of_a_command_of_the_bot() {
    use rda::model::command::CommandSpec;
    use rda_http::route::Method;
    use rda_test::mock::MockResponse;

    const GUILD: &str = "/applications/{application_id}/guilds/{guild_id}/commands";

    /// Adds a command of the server's own
    #[rda::command]
    async fn add(ctx: Ctx, name: String) -> rda::Result {
        let spec = CommandSpec::slash(name, "Made by a server");
        ctx.guild_commands().await?.set(&spec).await?;
        ctx.reply("added").await?;
        Ok(())
    }

    let bot = TestBot::new(|router| router.register(ban).register(add));
    let created = r#"{"id": "13", "application_id": "1", "version": "1", "type": 1,
        "name": "faq", "description": "Made by a server"}"#;
    bot.discord()
        .respond_always(Method::Post, GUILD, MockResponse::json(201, created));
    let out = bot.slash("add").guild(5).option("name", "faq").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("added"));

    let use_ = bot.slash("add").guild(5).option("name", "ban");
    let out = use_.send().await;
    let text = out.reply().unwrap().content().unwrap();
    assert!(text.contains("`ban` is a command of the bot"), "{text}");
    let out = bot
        .slash("add")
        .guild(5)
        .locale("de")
        .option("name", "ban")
        .send()
        .await;
    let text = out.reply().unwrap().content().unwrap();
    assert!(text.contains("ist ein Befehl des Bots"), "{text}");
    assert_eq!(bot.discord().calls_to(Method::Post, GUILD).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_built_component_can_be_for_servers_only() {
    use rda::interaction::builder::ComponentBuilder;
    use rda::interaction::component::ComponentCtx;

    let panel = ComponentBuilder::new("panel")
        .guild_only()
        .handler(async |ctx: ComponentCtx| {
            ctx.reply("Open").await?;
            Ok(())
        });
    let bot = TestBot::new(|router| router.register_component(panel));
    let out = bot
        .click("panel", MessageId::new(5).unwrap())
        .guild(rda_model::id::GuildId::new(6).unwrap())
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("Open"));
    let out = bot
        .click("panel", MessageId::new(5).unwrap())
        .context(rda_model::interaction::InteractionContextType::BotDm)
        .send()
        .await;
    let answer = out.reply().unwrap().content().unwrap().to_owned();
    assert!(answer.contains("only works in a server"), "{answer}");
}
