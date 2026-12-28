# The RDA guide

RDA is a library for writing Discord bots in Rust. This is a whole bot:

```rust
use rda::prelude::*;

/// Says hello
#[command]
async fn hello(ctx: Ctx) -> Result {
    ctx.reply("Hello!").await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?.commands(hello).run().await
}
```

## Where to start

- **New to Discord bots, or to RDA:** follow the six short pages of
  "Start here", beginning with [Create your app](create-app.md). In about
  half an hour you have a bot with a command, buttons and a form, running
  on a server.
- **Coming from discord.js, discord.py, Serenity, Poise or Twilight:** see what your
  usual tools are called here in
  [Coming from another library](coming-from.md).
- **Looking for something specific:** use the menu or the search (press
  `S`). You never need to read this guide from front to back; "Large bots"
  is only for bots in thousands of servers.

You should know basic Rust: functions, structs, `Result` and a little
`async`. If you do not yet, start with
[The Rust Book](https://doc.rust-lang.org/book/).

Every method is described in the [API reference](https://docs.rs/rda).
RDA is before 1.0; [Versions and stability](stability.md) says what that
means in practice. Questions and problems go to the
[issues](https://github.com/rda-rs/rda/issues).

Reading this on GitHub? The files of the `main` branch also describe what is
not released yet; [rda.rs/guide](https://rda.rs/guide/) is the guide of the
latest release.

## Examples

Every example is a small bot with a comment at the top saying how to run
it. Run one with:

```sh
git clone --branch v0.1.1 https://github.com/rda-rs/rda
cd rda
export RDA_TOKEN=your-token        # PowerShell: $env:RDA_TOKEN = "your-token"
cargo run -p rda-examples --example hello
```

| Example | Shows |
|---|---|
| `hello` | The smallest bot: one command and a log line |
| `slash_options` | Typed options, limits, choices, option groups (`Args`) |
| `groups_tags` | Subcommands, checks, cooldowns, user errors |
| `context_menu` | User and message context menu commands |
| `embeds` | Embeds: fields, footers and authors, colors, several embeds in one message |
| `autocomplete` | Suggestions while the user types |
| `buttons_poll` | Routed buttons that update a message, a select menu |
| `persistent_view` | A View in the store: a sign-up list whose buttons work after a restart |
| `components_v2` | Components V2 layouts: containers, sections, thumbnails, galleries, files |
| `prompts` | A yes/no confirmation and a paginated list |
| `modal_feedback` | Forms: routed `#[modal]` handlers and inline `ctx.modal()` |
| `welcome_events` | Member and message events, collecting reactions |
| `scheduled_tasks` | Recurring tasks: a status, a reminder, a command that pauses it |
| `music` | A Lavalink music bot with a queue per server |
| `basic` | A bit of everything in one bot |
| `basic_without_macros` | The same building blocks without procedural macros |
| `cookbook_*` | The recipes of the [cookbook](cookbook.md), one per example |
| `suggestion_box` | The finished bot of the [tutorial](buttons-and-forms.md) |
