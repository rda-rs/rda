//! Commands built without macros, through `TestBot`.

use std::sync::atomic::{AtomicU64, Ordering};

use rda::interaction::builder::CommandBuilder;
use rda::interaction::command::Command;
use rda::interaction::cooldown::Cooldown;
use rda::interaction::ctx::{Ctx, State};
use rda::model::command::{CommandOption, OptionKind};
use rda_base::time::mins;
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
    use rda::interaction::builder::ComponentBuilder;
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
    let rename = ComponentBuilder::new("rename").handler(async |ctx: ModalCtx| {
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
    let out = bot
        .autocomplete("paint")
        .focused("color", "gr")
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
