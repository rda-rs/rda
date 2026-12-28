# Buttons and select menus

Components are the interactive parts of a message: buttons and select
menus. Modals are pop-up forms with text inputs. In RDA both are
**routed**: each component carries a custom ID, and a handler registered
for a custom ID template receives the click. Because the data a handler
needs travels in the custom ID, buttons keep working after the bot
restarts.

This page is about buttons and menus, also called dropdowns. There is more on
[forms](forms.md), on [views](views.md), which keep the state of a message
with buttons in one struct, and on [layouts](components-v2.md) with text,
pictures and boxes.

All examples below assume `use rda::prelude::*;`.

## Buttons

Put buttons in a row and add the row to a reply:

```rust
# #[component("vote:{number}:{yes}")]
# async fn vote(ctx: ComponentCtx, number: u64, yes: bool) -> Result { Ok(()) }
# let (ctx, number, question): (Ctx, u64, String) = any();
let buttons = Component::row([
    Button::success("Yes", vote::id(number, true)),
    Button::danger("No", vote::id(number, false)),
]);
ctx.reply(format!("Poll #{number}: {question}"))
    .component(buttons)
    .await?;
```

Styles: `Button::primary`, `secondary`, `success`, `danger`, and
`Button::link(label, url)` for a link (which sends no click), and
`Button::premium(sku_id)` for a purchase button (Discord draws its label
and price). Add `.emoji("👍")`, `.emoji(&emoji)` for a server's own emoji,
or `.disabled()` as needed. `emoji(..)` also takes what a user wrote: ask for it with an option or form field of the type
`AnyEmoji` (in `rda::model::utils::args`),
which refuses text that is no emoji.

## Handling clicks

`#[component("template")]` on an `async fn` makes a click handler:

```rust
#[component("vote:{number}:{yes}")]
async fn vote(ctx: ComponentCtx, number: u64, yes: bool) -> Result {
    let answer = if yes { "yes" } else { "no" };
    ctx.reply(format!("You voted {answer} in poll #{number}."))
        .ephemeral()
        .await?;
    Ok(())
}
```

- The template starts with a fixed prefix (`vote:`) that routes the click.
  Each `{name}` placeholder is a parameter of the same name, parsed back
  from the custom ID. Integers, `bool`, IDs (`UserId`, `MessageId`,
  ...), enums with `#[derive(Choice)]` and an `Option` of these work as
  placeholders.
- The macro generates `vote::id(number, yes)`, which builds the matching
  custom ID with the right types, so building and parsing cannot drift
  apart.
- No variable or parameter in the module may be called like the handler:
  `let vote = ..` is now a
  [type mismatch](troubleshooting.md#a-variable-is-called-like-a-handler).
  Handlers with verbs as names (`choose_channel`, not `channel`) avoid it.
- Discord allows custom IDs of up to 100 characters. RDA computes the
  longest ID a template can produce and refuses to compile one that could
  be too long. A `String` placeholder has no bound; it must be the last
  one and needs the `unbounded` key.
- The handler can also take `State<T>`, `Arc<Cache>` and `Http`, like a
  command.
- Everyone who sees a message can click its buttons. Say who may with the
  keys of `#[command]`: `#[component("panel", user_permissions = MANAGE_GUILD)]`.
  `guild_only`, `bot_permissions`, `owners_only`, `requires_sku`, `check`,
  `cooldown` and `concurrency` work too, also on `#[modal]`
  ([Checks and cooldowns](checks.md)).

Register component handlers on the client:

```rust
# /// Starts a poll
# #[command]
# async fn poll(ctx: Ctx) -> Result { Ok(()) }
# #[component("vote:{number}:{yes}")]
# async fn vote(ctx: ComponentCtx, number: u64, yes: bool) -> Result { Ok(()) }
# #[component("colors")]
# async fn pick_colors(ctx: ComponentCtx) -> Result { Ok(()) }
Client::from_env()?
    .commands(poll)
    .components((vote, pick_colors))
```

Two templates where one prefix starts the other (for example `vote` and
`vote:`) would steal each other's clicks; the client refuses to build
then.

Buttons of old messages keep the ID they were sent with. Never edit a
template that is out: a new placeholder makes every old button answer "This
button is no longer valid.", and a new prefix makes it answer "This isn't
available right now.". Add a second handler with a new prefix instead
([Changing a bot that is running](changing-a-running-bot.md)).

### Answering a click

`ComponentCtx` has everything `Ctx` has, plus:

| Call | What it does |
|---|---|
| `ctx.update(..)` | Edits the message the component is on, instead of sending a new one. Awaited, a `ReplyHandle` to that message. |
| `ctx.defer_update()` | Acknowledges the click without changing anything yet. |
| `ctx.reply(..)` | Sends a new message (often `.ephemeral()`, visible only to the clicker). |
| `ctx.message_id()` | The message the component is on. |

A poll that shows live counts updates its own message:

```rust
# fn poll_message(number: u64, question: &str, counts: (u32, u32)) -> Reply { Reply::new() }
# let (ctx, number, question, counts): (ComponentCtx, u64, String, (u32, u32)) = any();
ctx.update(poll_message(number, &question, counts)).await?;
```

When many people click at once, an edit for every click runs into Discord's
rate limit. Give the client `.state(Refresher::new(secs(5)))` and let it edit
the message at most once in that time, always with the newest counts:

```rust
use rda::helpers::refresher::Refresher;
# fn poll_message(number: u64, question: &str, counts: (u32, u32)) -> Reply { Reply::new() }
# async fn load(number: u64) -> Result<(String, (u32, u32))> { Ok(Default::default()) }
# let (ctx, number, message, messages): (ComponentCtx, u64, Message, State<Refresher>) = any();
messages.refresh(&ctx, &message, async move {
    let (question, counts) = load(number).await?;
    Ok(poll_message(number, &question, counts))
})?;
```

`Refresher::new(secs(5)).on_gone(..)` runs your function when somebody has
deleted the message, so that the bot can forget it.

See the [`buttons_poll`](../../examples/examples/buttons_poll.rs) example
for the complete bot. State kept only in memory is gone after a restart;
keep long-lived data in a database and only its key in the custom ID.

## Select menus

A string select offers a list of options; `min` and `max` set how many
can be chosen (both default to 1):

```rust
# #[component("colors")]
# async fn pick_colors(ctx: ComponentCtx) -> Result { Ok(()) }
# let ctx: Ctx = any();
let menu = Select::string(pick_colors::id())
    .options([
        SelectOption::new("Red", "red"),
        SelectOption::new("Green", "green"),
        SelectOption::new("Blue", "blue").description("The best one"),
    ])
    .placeholder("Choose up to two")
    .min(1)
    .max(2);
ctx.reply("Which colours do you like?")
    .component(Component::row([menu]))
    .await?;
```

The handler receives the chosen values with a `Selected<T>` parameter
(from `rda::interaction::component`):

```rust
use rda::interaction::component::Selected;

#[component("colors")]
async fn pick_colors(ctx: ComponentCtx, Selected(picked): Selected<String>) -> Result {
    ctx.update(format!("You like: {}", picked.join(", "))).await?;
    Ok(())
}
```

For user, role, channel and mentionable selects (`Select::users(id)`,
`Select::roles(id)`, `Select::channels(id)`, `Select::mentionables(id)`),
use `Selected<UserId>`, `Selected<RoleId>` and so on. When the user picks
one, `SelectedOne(role): SelectedOne<RoleId>` gives it without a list.
`User`, `Member`, `Role` and `ResolvedChannel` work in place of the ID and give
the object itself, which Discord sends along.
`.default_values([role_a, role_b])` shows items as already selected (for
example the roles a member has), and `.channel_types([ChannelType::GuildText])`
limits a channel select. RDA checks that the defaults fit the menu's kind
and its `min`/`max` range.

## Without macros

`ComponentBuilder` (for clicks) and `ModalHandlerBuilder` (for submitted
forms) from `rda::interaction::builder` make a handler from a closure; see the
[`basic_without_macros`](../../examples/examples/basic_without_macros.rs)
example.
