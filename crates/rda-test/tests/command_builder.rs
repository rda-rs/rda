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
