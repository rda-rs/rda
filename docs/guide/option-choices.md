# Choices and option groups

You need this page when an option has a few fixed values, or when several
commands share the same [options](options.md).

## Choices

For a few texts or numbers, list them where the option is:

```rust
/// Buys tickets
#[command]
async fn tickets(
    ctx: Ctx,
    /// Where to sit
    #[option(choices = ["window", "aisle"])]
    seat: String,
    /// How many tickets
    #[option(choices = [1, 2, 5], default = 1)]
    count: u8,
) -> Result {
    ctx.reply(format!("{count} at the {seat}")).await?;
    Ok(())
}
```

The list goes with a `String`, an integer or an `f64`. Discord shows the
values as they are and lets users pick nothing else.

When the names should differ from the values, or a `match` should cover every
choice, use an enum. A fieldless enum with `#[derive(Choice)]` is an option
with one choice per variant. The user sees the variant name (or
`#[choice(name = "..")]`);
Discord sends back a stable value, the variant name in snake_case (or
`#[choice(value = "..")]`), so reordering variants is safe.

```rust
#[derive(Choice, Clone, Copy, Debug)]
enum Tone {
    Friendly,
    Formal,
    #[choice(name = "Like a pirate")]
    Pirate,
}

/// Greets someone
#[command(guild_only)]
async fn greet(
    ctx: Ctx,
    #[option(desc = "Who to greet")] user: UserId,
    #[option(desc = "How to greet them")] tone: Tone,
) -> Result {
    let text = match tone {
        Tone::Friendly => format!("Hi {}!", user.mention()),
        Tone::Formal => format!("Good day, {}.", user.mention()),
        Tone::Pirate => format!("Ahoy, {}!", user.mention()),
    };
    ctx.reply(text).await?;
    Ok(())
}
```

`tone.choice_name()` gives the name shown for a value. A list or an enum has
at most 25 choices; use autocomplete for more.

The enum also works in other places:

```rust
#[derive(Choice, Clone, Copy, Debug)]
enum Size {
    Small,
    Large,
}

let menu = Select::string("size").options(Size::select_options());
```

- It is an option of [prefix commands](prefix-options.md).
- `Size::CHOICES` has all variants, and `Size::select_options()` fills a
  select menu. The menu's handler takes `SelectedOne(size): SelectedOne<Size>`.
- It can stand in a custom ID: `#[component("buy:{size}")]`.

## Option groups

Options used by several commands can live in a struct with
`#[derive(Args)]`. Its fields are flattened into the command; each field's
doc comment is its description:

```rust
#[derive(Args)]
struct Target {
    /// The channel to look at
    channel: ChannelId,
    /// A role to mention in the answer
    role: Option<RoleId>,
}

/// Points at a channel
#[command(guild_only)]
async fn point(ctx: Ctx, target: Target) -> Result {
    ctx.reply(format!("Look over there: <#{}>", target.channel)).await?;
    Ok(())
}
```

With `#[args(prefix)]` on the struct, commands with a prefix form take the
group too and read its fields from the message in order.
