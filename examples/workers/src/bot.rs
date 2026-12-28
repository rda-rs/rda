//! The Worker: commands, a plugin and the `fetch` entry point.

use rda::crypto::PublicKey;
use rda::http_mode::HttpBot;
use rda::jobs::Jobs;
use rda::prelude::*;
use worker::{Context, Env, Request, Response, event};

/// Answers with pong
#[command]
async fn ping(ctx: Ctx) -> Result {
    ctx.reply("Pong!").await?;
    Ok(())
}

/// Rolls a die
#[command]
async fn roll(
    ctx: Ctx,
    #[option(desc = "Number of sides", min = 2, max = 100)] sides: Option<i64>,
) -> Result {
    let seed = ctx.id().get();
    ctx.reply(rolled(sides.unwrap_or(6), seed)).await?;
    Ok(())
}

/// A click on "Roll again"; the custom ID carries the number of sides.
#[component("again:{sides}")]
async fn again(ctx: ComponentCtx, sides: i64) -> Result {
    let seed = ctx.id().get();
    // `update` edits the message the button is on.
    ctx.update(rolled(sides, seed)).await?;
    Ok(())
}

/// A roll of a die with `sides` sides, with a button to roll again.
fn rolled(sides: i64, seed: u64) -> Reply {
    // Interaction IDs differ for every use, which is random enough for a
    // die; mixed so that consecutive IDs give unrelated rolls.
    let mixed = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29);
    let sides_u64 = u64::try_from(sides.max(1)).unwrap_or(1);
    let value = mixed % sides_u64 + 1;
    Reply::new()
        .content(format!("Rolled {value} (d{sides})"))
        .component(Component::row([Button::primary(
            "Roll again",
            again::id(sides),
        )]))
}

/// The die as a plugin: its command and its button in one value, which a bot
/// with a gateway can add as well.
struct Dice;

impl Plugin for Dice {
    fn build(self, app: &mut App) -> Result {
        app.commands(roll).components(again);
        Ok(())
    }
}

/// The Worker's entry point: every request to the Worker's URL.
#[event(fetch)]
async fn fetch(request: Request, env: Env, context: Context) -> worker::Result<Response> {
    // What the bot logs goes to the console: see it with `wrangler tail`.
    rda::workers::init_logs(&env);
    rda::workers::handle(request, env, context, |env| {
        // A plain variable (`[vars]` in wrangler.toml): the public key is
        // not a secret. The bot token is read from the `DISCORD_TOKEN`
        // secret by the adapter.
        let key: PublicKey = env.var("DISCORD_PUBLIC_KEY")?.to_string().parse()?;
        // Jobs are saved in the `BotJobs` Durable Object, which runs them.
        let jobs = crate::reminders::register(Jobs::new(rda::workers::job_store(env, "JOBS")?));
        Ok(HttpBot::builder(key)
            .commands((ping, crate::reminders::remindme))
            .plugin(Dice)
            .state(jobs))
    })
    .await
}
