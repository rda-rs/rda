# Components and modals

Components are the interactive parts of a message: buttons and select
menus. Modals are pop-up forms with text inputs. In RDA both are
**routed**: each component carries a custom ID, and a handler registered
for a custom ID template receives the click. Because the data a handler
needs travels in the custom ID, buttons keep working after the bot
restarts.

All examples below assume `use rda::prelude::*;`.

## Buttons

Put buttons in a row and add the row to a reply:

```rust
let buttons = Component::row([
    Button::success("Yes", vote::id(number, true)),
    Button::danger("No", vote::id(number, false)),
]);
ctx.reply(
    Reply::new()
        .content(format!("Poll #{number}: {question}"))
        .component(buttons),
)
.await?;
```

Styles: `Button::primary`, `secondary`, `success`, `danger`, and
`Button::link(label, url)` for a link (which sends no click), and
`Button::premium(sku_id)` for a purchase button (Discord draws its label
and price). Add `.emoji("👍")`, `.custom_emoji(emoji_id, "party", false)`
for a server's own emoji, or `.disabled()` as needed.

## Handling clicks

`#[component("template")]` on an `async fn` makes a click handler:

```rust
#[component("vote:{number}:{yes}")]
async fn vote(ctx: ComponentCtx, number: u64, yes: bool) -> Result {
    let answer = if yes { "yes" } else { "no" };
    ctx.reply(
        Reply::new()
            .content(format!("You voted {answer} in poll #{number}."))
            .ephemeral(),
    )
    .await?;
    Ok(())
}
```

- The template starts with a fixed prefix (`vote:`) that routes the click.
  Each `{name}` placeholder is a parameter of the same name, parsed back
  from the custom ID. Integers, `bool` and IDs (`UserId`, `MessageId`,
  ...) work as placeholders.
- The macro generates `vote::id(number, yes)`, which builds the matching
  custom ID with the right types, so building and parsing cannot drift
  apart.
- Discord allows custom IDs of up to 100 characters. RDA computes the
  longest ID a template can produce and refuses to compile one that could
  be too long. A `String` placeholder has no bound; it must be the last
  one and needs the `unbounded` key.
- The handler can also take `State<T>`, `Arc<Cache>` and `Http`, like a
  command.

Register component handlers on the client:

```rust
Client::builder(Token::from_env()?)
    .commands(poll)
    .components((vote, pick_colors))
```

Two templates where one prefix starts the other (for example `vote` and
`vote:`) would steal each other's clicks; the client refuses to build
then.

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
ctx.update(poll_message(number, &question, counts)).await?;
```

See the [`buttons_poll`](../../examples/examples/buttons_poll.rs) example
for the complete bot. State kept only in memory is gone after a restart;
keep long-lived data in a database and only its key in the custom ID.

## Select menus

A string select offers a list of options; `min` and `max` set how many
can be chosen (both default to 1):

```rust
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
use `Selected<UserId>`, `Selected<RoleId>` and so on.
`.default_values([role_a, role_b])` shows items as already selected (for
example the roles a member has), and `.channel_types([ChannelType::GuildText])`
limits a channel select. RDA checks that the defaults fit the menu's kind
and its `min`/`max` range.

## Modals

A modal is a form with up to five text inputs. Describe it with a struct:

```rust
#[derive(Modal)]
#[modal(title = "Feedback")]
struct Feedback {
    #[input(label = "Subject", max_length = 100)]
    subject: String,
    #[input(label = "Details", paragraph, placeholder = "What happened?")]
    details: Option<String>,
}
```

A `String` field is a required input; `Option<String>` is optional
(`None` when left empty). Input keys: `label` (required), `description`,
`placeholder`, `paragraph` (a multi-line box), `min_length`, `max_length`.
Titles, labels and limits are checked at compile time.

A modal must be the **first** answer to an interaction, within three
seconds: open it before doing anything slow, and not after `reply` or
`defer`. There are two ways to receive the submission.

### Routed: `#[modal]` handlers

Open the form with a custom ID built by a `#[modal]` handler, which
receives the parsed form like a component handler:

```rust
/// Sends feedback to the developers
#[command]
async fn feedback(ctx: Ctx) -> Result {
    ctx.show_modal(Feedback::form(feedback_sent::id())).await
}

#[modal("feedback")]
async fn feedback_sent(ctx: ModalCtx, form: Feedback) -> Result {
    let details = form.details.as_deref().unwrap_or("no details");
    ctx.reply(
        Reply::new()
            .content(format!("Thanks! Got “{}” ({details}).", form.subject))
            .ephemeral(),
    )
    .await?;
    Ok(())
}

// Client::builder(token).commands(feedback).modals(feedback_sent)
```

Templates with placeholders work as for components
(`#[modal("feedback:{is_bug}")]`). This style works even if the bot
restarts while the user is typing.

### Inline: `ctx.modal()`

For a short exchange, open the form and wait for it in the same handler:

```rust
/// Suggests a nickname for yourself
#[command]
async fn rename(ctx: Ctx) -> Result {
    let (form, submitted) = ctx.modal::<Nickname>().timeout(mins(5)).await?;
    submitted
        .reply(format!("“{}” is a fine name.", form.name))
        .ephemeral()
        .await?;
    Ok(())
}
```

The second value is a `ModalCtx` for answering the submission. Closing the
form sends nothing to the bot, so a user who closes it is seen only when
the time runs out: the call then returns a timeout error, and nothing is
shown to the user. `.prefill(value)` fills the inputs with
earlier values. An inline wait does not survive a restart.

See the [`modal_feedback`](../../examples/examples/modal_feedback.rs)
example for both styles.

### Other modal inputs

Besides text inputs and selects, a modal label can hold a file picker
(`FileUpload::new("shots").max(3).file_types(["image"])`), a radio
group (`RadioGroup::new("severity", [ChoiceOption::new("Low", "low"), ..])`),
a checkbox group (`CheckboxGroup::new(..)`) or a single `Checkbox`. The
handler reads them from `ModalCtx`:

```rust
#[modal("report")]
async fn report_sent(ctx: ModalCtx) -> Result {
    let severity = ctx.choice("severity"); // Option<&str>
    let areas = ctx.values("areas");       // Vec<&str>
    let contact = ctx.checked("contact");  // bool
    let shots = ctx.files("shots")?;       // Vec<Attachment>
    ctx.reply(format!("Thanks! {} file(s) received.", shots.len())).await?;
    Ok(())
}
```

## Confirmations and pages

Two patterns need no component handler at all. `ctx.confirm(..)` asks
the invoking user a yes/no question with two buttons and waits for the
answer; a question nobody answers in time counts as "no":

```rust
#[command]
async fn purge(ctx: Ctx) -> Result {
    if !ctx.confirm("Delete the last 50 messages?").yes("Delete").danger().await? {
        return Ok(());
    }
    // ... delete them ...
    Ok(())
}
```

`ctx.paginate(pages)` shows a list one page at a time, with first,
previous, next and last buttons and a "Page 1 of 3" indicator:

```rust
let pages = vec![
    Embed::new().title("Rule 1").description("Be kind."),
    Embed::new().title("Rule 2").description("No spam."),
];
ctx.paginate(pages).await?;
```

Options go on the builders: `confirm(..).no(..).timeout(..).ephemeral(..)`,
and `Paginator::new(pages)` with `timeout` (time without clicks),
`only_invoker`, `start_at` and `ephemeral`. `Paginator::lazy(count, f)`
makes each page only when it is shown. Both answer every click, turn
away other users' clicks with "This menu isn't yours.", and disable or
remove their buttons when they end. They need an interaction, so they
do not work in prefix commands. See the
[`prompts`](../../examples/examples/prompts.rs) example.

## Views that survive a restart

A View (`rda::interaction::view`) is a message whose buttons drive a
state struct. `ctx.reply_view(view)` keeps it in memory: it closes after
five minutes without clicks and with the process. A **persistent View**
keeps its state in the message instead, so its buttons keep working after
a restart. It needs the feature `persistent-views`, serde for the state,
and a signing key that stays the same across restarts:

```rust
use rda::interaction::persistent::PersistentView;
use rda::interaction::view::Ui;

#[derive(serde::Serialize, serde::Deserialize)]
struct Counter {
    count: i64,
}

impl PersistentView for Counter {
    const NAME: &'static str = "counter";

    fn render(&self, ui: &mut Ui) {
        ui.content(format!("Count: **{}**", self.count));
        ui.buttons([("+1", "inc"), ("-1", "dec")]);
    }

    fn on_action<'a>(
        &'a mut self,
        action: &'a str,
        _interaction: &'a IncomingInteraction,
    ) -> BoxFuture<'a, rda::Result> {
        match action {
            "inc" => self.count += 1,
            "dec" => self.count -= 1,
            _ => {}
        }
        Box::pin(async { Ok(()) })
    }
}

#[command]
async fn counter(ctx: Ctx) -> Result {
    ctx.reply_persistent_view(Counter { count: 0 }).await?;
    Ok(())
}

let key = SigningKey::new('A', std::env::var("VIEW_SECRET")?.as_bytes())?;
Client::builder(token)
    .commands(counter)
    .view::<Counter>()
    .custom_id_signer(CustomIdSigner::new(key, clock))
    .store(store) // for states too large for a custom ID
```

Every button's custom ID carries the View's type, the action and the
state, signed with the key and an expiry (30 days by default; override
`ttl`). A click checks the signature, rebuilds the state, runs the action
and updates the message to the new render, which signs new IDs with a
fresh expiry. A state that does not fit Discord's 100-character custom
IDs (or a type with `STATE_IN_KV = true`) is kept in the store, and the
ID carries only the record's key.

- A click after the expiry gets an ephemeral "This menu expired.", one
  whose ID was altered gets "This button is no longer valid." Both are
  translatable (`rda-view-expired`, `rda-component-invalid`).
- `ctx.reply_persistent_view` makes the View the invoking user's; others
  get "This menu isn't yours.". `ctx.persistent_views()?.render(&view,
  None)` makes one anyone may click.
- To rotate the key, sign with the new key and keep the old one for
  verifying: `CustomIdSigner::new(new_key, clock).with_previous(old_key,
  retire_at)`.
- To update a View's message without a click (from a task, say), use
  `PersistentViews::edit_message`, which edits it by its message ID with
  the bot token; this works long after the 15-minute interaction token
  has expired, but not for ephemeral messages.
- Raise `VERSION` when old states can no longer be read as the type:
  clicks on old messages then get the expired note. Adding fields with
  `#[serde(default)]` needs no new version.
- An expired View keeps its buttons unless its type sets
  `REMOVE_ON_EXPIRY = true` and the bot's [jobs](jobs.md) run the
  `PersistentViewExpiry` job: `Jobs::new(store).register(PersistentViewExpiry)`.
  Each render then schedules the removal of its message's components at
  its expiry; a later click moves it.
- Signing proves a custom ID came from the bot, not that the clicker may
  do what it says: check permissions in the action as a command would.
  Anyone can read a custom ID, so never put secrets in a View's state.

For a conversation of several steps (a select, then a form, then a
confirmation) use a [flow](flows.md) instead.

## Components V2

The prelude also has `Container` and `Section`, the layout components of
Discord's Components V2 (`Component::text(..)` is a text block).
`MediaGallery::new([MediaItem::new(url).description("alt text")])` shows
up to ten images or videos, and `FileDisplay::new("report.pdf")` shows a
file uploaded with the same message. A message
that uses them cannot have plain content or embeds; RDA checks this before
sending. The rustdoc of `rda::builders::component` lists the builders.

## Accessibility

People using a screen reader hear an image's alt text and a button's
label. RDA checks every reply before sending it and, in debug builds,
logs a warning for:

- an attached image (`.png`, `.jpg`, `.gif`, `.webp`, `.avif`) or a
  thumbnail without a description: add `.description("...")`;
- a button or select option label with only emoji, such as `👍`: put a
  word in the label and keep the emoji with `.emoji("👍")`.

```rust
Reply::new()
    .file(Upload::path("chart.png")?.description("Sign-ups per week"))
    .component(Component::row([
        Button::primary("Like", "like").emoji("👍"),
    ]))
```

`Client::builder(token).strict_accessibility()` turns the warnings into
errors (nothing is sent), which is useful in tests and CI.
`Reply::accessibility_issues()` lists the problems without sending.

## Without macros

`ComponentBuilder` from `rda::interaction::builder` registers a handler
for a fixed custom ID with a closure; see the
[`basic_without_macros`](../../examples/examples/basic_without_macros.rs)
example.
