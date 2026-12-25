# Where to go next

You have a bot with a command, buttons and a form, and it runs on a server.
Most bots are more of the same. You do not have to read the rest of this
guide in order: pick what you need.

## Grow the project

When `main.rs` gets long, move everything except `main` into a new file
`src/suggestions.rs`. Start that file with `use rda::prelude::*;` and write
`pub` before each `async fn` and before `struct Rejection`. This stays in
`main.rs`:

```rust,ignore
mod suggestions; // reads src/suggestions.rs

use rda::prelude::*;

#[rda::main]
async fn main() -> Result {
    rda::telemetry::init()?;
    Client::from_env()?
        .commands(suggestions::suggest)
        .components((suggestions::approve, suggestions::reject))
        .modals(suggestions::rejected)
        .run()
        .await
}
```

For a second command, write both: `.commands((suggestions::suggest, tags::tag))`.
`rda new my-bot` from the [`rda` tool](cli.md) creates a project with
modules, tests and a CI workflow.

## I want to ...

**Commands and messages**

| | Read |
|---|---|
| give a command more options, or choices | [Command options](options.md) |
| limit who may use a command, or how often | [Who can use a command](command-permissions.md), [Checks and cooldowns](checks.md) |
| have a `/help` command | [Ready-made commands](plugins.md#ready-made-commands) |
| use commands with `!` | [Prefix commands](prefix-commands.md) |
| send embeds and pictures | [Embeds and files](embeds-and-files.md) |
| use more buttons and menus | [Buttons and select menus](components-and-modals.md) |

**Servers**

| | Read |
|---|---|
| react when somebody joins or writes | [Events](events.md) |
| ban, kick and time out members | [Moderation](moderation.md) |
| create channels and roles | [Create channels and roles](channels-and-roles.md) |
| play files and radio in voice | [Voice](voice.md) |
| play music by search or from video sites | [Music with Lavalink](music.md) |

**Data and time**

| | Read |
|---|---|
| let each server change settings | [Per-guild settings](settings.md) |
| keep points, tickets or other data | [Use a database](database.md) |
| use data from a website | [Call a web API](web-requests.md) |
| remind users later | [Background jobs](jobs.md) |
| do something every day | [Recurring tasks](tasks.md) |

**Running**

| | Read |
|---|---|
| see what the bot does | [Logs](logs.md) |
| read settings from a file | [Configuration](configuration.md) |
| test commands without Discord | [Test your commands](testing.md) |
| test events and plugins | [Test events, plugins and tasks](test-whole-bot.md) |

The [Cookbook](cookbook.md) has complete bots to copy from.

## Stuck?

[How do I ...?](how-do-i.md) answers common questions, and
[Troubleshooting](troubleshooting.md) lists the usual problems. If yours is
not there, [open an issue](https://github.com/rda-rs/rda/issues).
Questions are welcome.
