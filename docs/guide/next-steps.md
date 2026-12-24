# Where to go next

You have a bot with a command, buttons and a form, and it runs on a server.
Most bots are more of the same. You do not have to read the rest of this
guide in order: pick what you need.

## Grow the project

When `main.rs` gets long, move commands into modules and register them from
there. A command in another module needs `pub`:

```rust,ignore
mod suggestions;

Client::from_env()?
    .commands((suggestions::suggest, suggestions::list))
    .components((suggestions::approve, suggestions::reject))
```

`rda new my-bot` from the [`rda` tool](cli.md) creates a project laid out
like this, with tests and a CI workflow.

## I want to ...

| | Read |
|---|---|
| give a command more options, or choices | [Command options](options.md) |
| react when somebody joins or writes | [Events](events.md) |
| let each server change settings | [Per-guild settings](settings.md) |
| remind users later | [Background jobs](jobs.md) |
| do something every day | [Recurring tasks](tasks.md) |
| ban, kick and time out members | [Moderation](moderation.md) |
| play files and radio in voice | [Voice](voice.md) |
| play music by search or from video sites | [Music with Lavalink](music.md) |
| use data from a website | [Call a web API](web-requests.md) |
| see complete bots | [Cookbook](cookbook.md) |
| test commands without Discord | [Test your commands](testing.md) |
| test events and plugins | [Test events, plugins and tasks](test-whole-bot.md) |

## Stuck?

[How do I ...?](how-do-i.md) answers common questions, and
[Troubleshooting](troubleshooting.md) lists the usual problems. If yours is
not there, [open an issue](https://github.com/rda-rs/rda/issues).
Questions are welcome.
