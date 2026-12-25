# Cookbook

Short, complete bots for the things most servers ask for. Each recipe says
what it does, what the bot **needs** (intents, permissions), the code, and the
edge cases worth knowing.

## Add a recipe to your bot

1. Switch on what the recipe needs:
   [permissions](how-do-i.md#give-the-bot-a-permission) in the server,
   privileged [intents](intents.md) in the Developer Portal.
2. Copy everything except `main` into a new file, such as `src/role_menu.rs`,
   and write `pub` before what `main` uses and before the types that those
   functions take, such as `MenuRoles`.
3. In your `main.rs`, write `mod role_menu;` and `use role_menu::*;` at the
   top.
4. Copy the calls between `Client::from_env()?` and `.run()` into your `main`.
   If you have `.commands(..)` already, a second call adds to it.

## Try a recipe on its own

Every recipe is also an example in
[`examples/examples`](../../examples/examples), compiled with the rest of the
project:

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

## Recipes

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

To keep data between restarts, see [Use a database](database.md).
