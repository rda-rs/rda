//! Cookbook: a command and its replies in English and German, from the
//! Fluent files in `examples/locales/cookbook`. Discord shows the command
//! as `/hallo` to users whose client is set to German.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_i18n
//! ```

use rda::i18n::Locales;
use rda::model::user::Locale;
use rda::prelude::*;

// Reads `locales/cookbook/<locale>/*.ftl` at compile time and makes a
// struct per message: `greeting` becomes `msg::Greeting`.
rda::i18n!("locales/cookbook");

/// Greets you
#[command]
async fn greet(
    ctx: Ctx,
    State(locales): State<Locales>,
    #[option(desc = "Visible to everyone in the channel")] public: Option<bool>,
) -> Result {
    let user = ctx.user_id().mention().to_string();
    if public.unwrap_or(false) {
        // Everyone reads it: in the server's language, not the user's.
        let server = ctx.guild_locale().map(Locale::value);
        ctx.reply(locales.translate(server, &msg::GreetingPublic { user: &user }))
            .await?;
    } else {
        // In the user's own language, falling back to English.
        ctx.reply(ctx.t(msg::Greeting { user: &user }))
            .ephemeral()
            .await?;
    }
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?
        .commands(greet)
        .locales(msg::locales()?)
        .run()
        .await
}
