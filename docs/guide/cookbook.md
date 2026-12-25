# Cookbook

Short, complete bots for the things most servers ask for. Each recipe says
what it does, what the bot needs (gateway intents, permissions), the code,
and the edge cases worth knowing. Every recipe is also an example in
[`examples/examples`](../../examples/examples), compiled and linted with
the rest of the project, so the code of every recipe builds. To run one, get the repository first:

```sh
git clone --branch v0.1.1 https://github.com/rda-rs/rda
cd rda
export RDA_TOKEN=your-token        # PowerShell: $env:RDA_TOKEN = "your-token"
cargo run -p rda-examples --example cookbook_welcome
```

Set `RDA_DEV_GUILD` to the ID of a test server while you try them, so new
commands show there at once (see [Your first bot](first-bot.md#3-run-it)).

For a whole bot to start from, `rda new` has
[templates](cli.md#rda-new-create-a-project), such as `community`
(tickets, giveaways, a starboard and more) and `music`.

Recipes:

- [Welcome message](recipe-welcome.md)
- [Role menu](recipe-role-menu.md)
- [Reaction roles](recipe-reaction-roles.md)
- [Tickets](recipe-tickets.md)
- [Moderation commands](recipe-moderation.md)
- [Reminders](recipe-reminders.md)
- [Leaderboard](recipe-leaderboard.md)
- [Autocomplete from a list](recipe-autocomplete.md)
- [Cooldowns](recipe-cooldowns.md)
- [Translated commands and replies](recipe-translations.md)
- [A database](database.md)
