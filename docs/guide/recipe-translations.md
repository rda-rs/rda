# A bot in two languages

`/greet` replies in the user's language, or in the server's language when
everyone should read it. In German the command is shown as `/hallo`.

**Needs:** no intents and no permissions. The `i18n` feature of `rda`:

```toml
[dependencies]
rda = { version = "0.1", features = ["i18n"] }
```

The texts are [Fluent](https://projectfluent.org) files, one folder per
Discord locale. English, the default locale, holds the replies; the
command's English name and description are in the code:

<!-- file: examples/locales/cookbook/en-US/cookbook.ftl -->
```ftl
# Replies of the cookbook_i18n example. The command's English name and
# description are in the code; translations add the other languages.
greeting = Hello, { $user }! Nice to see you.
greeting-public = Everyone, say hello to { $user }!
```

The German folder translates the command, its option and the replies:

<!-- file: examples/locales/cookbook/de/cookbook.ftl -->
```ftl
# The command, translated: Discord shows these names and descriptions to
# users whose client is set to German.
cmd-greet-name = hallo
cmd-greet-desc = Begrüßt dich
cmd-greet-opt-public-name = öffentlich
cmd-greet-opt-public-desc = Für alle im Kanal sichtbar

# The replies.
greeting = Hallo, { $user }! Schön, dich zu sehen.
greeting-public = Alle zusammen, sagt { $user } Hallo!
```

<!-- file: examples/examples/cookbook_i18n.rs -->
```rust
//! Cookbook: a command and its replies in English and German, from the
//! Fluent files in `examples/locales/cookbook`. Discord shows the command
//! as `/hallo` to users whose client is set to German.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_i18n
//! ```

use rda::prelude::*;

// Reads `locales/cookbook/<locale>/*.ftl` at compile time and makes a
// struct per message: `greeting` becomes `msg::Greeting`.
rda::i18n!("locales/cookbook");

/// Greets you
#[command]
async fn greet(
    ctx: Ctx,
    #[option(desc = "Visible to everyone in the channel")] public: Option<bool>,
) -> Result {
    let user = ctx.user_id().mention().to_string();
    if public.unwrap_or(false) {
        // Everyone reads it: in the server's language, not the user's.
        ctx.reply(ctx.t_guild(msg::GreetingPublic { user: &user }))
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
```

Notes:

- `ctx.t(..)` picks the user's language (`ctx.locale()`) and
  `ctx.t_guild(..)` the server's (`ctx.guild_locale()`), for messages
  everyone reads; both fall back to the default locale.
  `Locales::translate` (take `State<Locales>`) translates into any
  locale.
- A misspelled message or a missing `$variable` does not compile: the
  `msg` structs come from the default locale's files. `rda i18n check`
  also checks the other languages, for CI.
- Command texts follow their keys: `cmd-<command>-name`, `-desc`, and
  `cmd-<command>-opt-<option>-name` and `-desc`. Translated names must
  still be lowercase; the client refuses to build otherwise.
- RDA's own texts (cooldowns, missing permissions, "Something went wrong")
  can be translated too. See [Translations](translations.md).
