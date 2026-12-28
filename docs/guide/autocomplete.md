# Autocomplete

For options with too many values for a choice list, suggest values while
the user types. A completer is an `async fn` that gets what was typed so
far and returns up to 25 suggestions (`Vec<&str>`, `Vec<String>`, or
`Vec<(name, value)>` pairs):

```rust
use rda::interaction::autocomplete::filter;

async fn complete_fruit(_ctx: AutocompleteCtx, typed: String) -> Vec<&'static str> {
    filter(["Apple", "Banana", "Cherry", "Grape"], &typed)
}

/// Finds a fruit
#[command]
async fn fruit(
    ctx: Ctx,
    #[option(desc = "Start typing", autocomplete = complete_fruit)] name: String,
) -> Result {
    ctx.reply(format!("You picked {name}.")).await?;
    Ok(())
}
```

- `filter(candidates, &typed)` picks the suggestions from a list: those
  starting with what was typed first, then those containing it, ignoring
  case, at most 25 (Discord's limit). `filter_by(candidates, &typed,
  |item| name)` does the same for pairs or structs, matching the text
  the closure returns.
- The completer can read the other options the user filled in so far with
  `ctx.partial::<T>("name")`, typed like the command's parameters: a
  `#[derive(Choice)]` enum, a number, a user, ... They arrive as partial
  values, so an option that is not filled in yet or does not parse yet is
  `None`:

  ```rust
  async fn complete_name(ctx: AutocompleteCtx, typed: String) -> Vec<&'static str> {
  # use rda::interaction::autocomplete::filter;
  # #[derive(Choice)]
  # enum Kind { Fruit, Vegetable }
  # const FRUITS: &[&str] = &["Apple", "Banana"];
  # const VEGETABLES: &[&str] = &["Carrot", "Leek"];
      let list = match ctx.partial::<Kind>("kind") {
          Some(Kind::Vegetable) => VEGETABLES,
          _ => FRUITS,
      };
      filter(list.iter().copied(), &typed)
  }
  ```
- It can return a `Result` of the list, to use `?` on a query. After an
  error the user gets an empty list; the error goes to the command's error
  handlers and the log.
- It must answer within about 2.5 seconds and cannot be deferred, so keep
  it fast (no slow requests).
- Discord does not force the user to pick a suggestion. Validate the final
  value in the command.

## Who gets suggestions

The command's cheap checks run on autocomplete too, before the completer:
its required permissions (`user_permissions`, `bot_permissions`),
`owners_only`, `requires_sku` and its `check` functions, and those of its
groups. A user who may not run the command gets an empty list, so the
suggestions of an owner-only command do not leak. The user never sees an
error message while typing; the reason is logged at debug level (a check
that fails with an internal error, at warning level). Cooldowns and
concurrency limits do not apply to autocomplete, so typing does not use up
a cooldown.

Since checks run while the user types, keep them fast and do not answer
from them. To skip them for one option, for suggestions that reveal
nothing, add `checks = false`:

```rust
# async fn complete_region(ctx: AutocompleteCtx, typed: String) -> Vec<String> { Vec::new() }
# /// Shows the weather
# #[command]
# async fn weather(
# ctx: Ctx,
#[option(desc = "Region", autocomplete = complete_region, checks = false)]
region: String,
# ) -> Result { Ok(()) }
```

The same key works on `#[derive(Args)]` fields. With the builders, use
`CommandBuilder::autocomplete_unchecked` instead of `autocomplete`.

See the [`autocomplete`](../../examples/examples/autocomplete.rs) example.
