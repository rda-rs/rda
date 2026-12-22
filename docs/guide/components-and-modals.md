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
and price). Add `.emoji("👍")`, `.custom_emoji(emoji_id, "party", false)`
for a server's own emoji, or `.disabled()` as needed.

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
# #[derive(Modal)]
# #[modal(title = "Feedback")]
# struct Feedback {
#     #[input(label = "Subject", max_length = 100)]
#     subject: String,
#     #[input(label = "Details", paragraph)]
#     details: Option<String>,
# }
/// Sends feedback to the developers
#[command]
async fn feedback(ctx: Ctx) -> Result {
    ctx.show_modal(Feedback::form(feedback_sent::id())).await
}

#[modal("feedback")]
async fn feedback_sent(ctx: ModalCtx, form: Feedback) -> Result {
    let details = form.details.as_deref().unwrap_or("no details");
    ctx.reply(format!("Thanks! Got “{}” ({details}).", form.subject))
        .ephemeral()
        .await?;
    Ok(())
}

// Client::from_env()?.commands(feedback).modals(feedback_sent)
```

Templates with placeholders work as for components
(`#[modal("feedback:{is_bug}")]`). This style works even if the bot
restarts while the user is typing.

### Inline: `ctx.modal()`

For a short exchange, open the form and wait for it in the same handler:

```rust
# #[derive(Modal)]
# #[modal(title = "Nickname")]
# struct Nickname {
#     #[input(label = "Nickname", max_length = 32)]
#     name: String,
# }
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
a checkbox group (`CheckboxGroup::new(..)`), a single `Checkbox` or a
color picker (`ColorPicker::new("accent").initial(Color::BLURPLE)`). The
handler reads them from `ModalCtx`:

```rust
#[modal("report")]
async fn report_sent(ctx: ModalCtx) -> Result {
    let severity = ctx.choice("severity"); // Option<&str>
    let areas = ctx.values("areas");       // Vec<&str>
    let contact = ctx.checked("contact");  // bool
    let accent = ctx.color("accent");      // Option<Color>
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
/// Deletes the last 50 messages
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
# let ctx: Ctx = any();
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

## Views

A View is a message whose buttons drive a state struct. Put `#[view]`
on an impl block of the struct: `render` builds the message, and each
`#[action] async fn` is something a button or select does. Actions get
the click's `ComponentCtx`, return `Result` like any handler, and may
take extractors after the context:

```rust
struct Counter {
    count: i64,
}

#[view]
impl Counter {
    fn render(&self, ui: &mut Ui<Self>) {
        ui.content(format!("Count: **{}**", self.count));
        ui.button("+1", Self::inc).button("-1", Self::dec);
        ui.button_with(CounterAction::Reset, |id| Button::danger("Reset", id));
    }

    #[action]
    async fn inc(&mut self, _ctx: ComponentCtx) -> Result {
        self.count += 1;
        Ok(())
    }

    #[action]
    async fn dec(&mut self, _ctx: ComponentCtx) -> Result {
        ensure!(self.count > 0, "The count cannot go below zero.");
        self.count -= 1;
        Ok(())
    }

    #[action]
    async fn reset(&mut self, ctx: ComponentCtx) -> Result {
        self.count = 0;
        ctx.reply("Reset.").ephemeral().await?;
        Ok(())
    }
}

/// Shows a counter
#[command]
async fn counter(ctx: Ctx) -> Result {
    ctx.reply_view(Counter { count: 0 }).await?;
    Ok(())
}
```

- After an action the message is updated to the new render. If the
  action answered itself (`ctx.reply(..)`), the message is edited to the
  new render by its ID instead.
- `ui.button("+1", Self::inc)` names the action by its method, so
  go-to-definition works. The macro also generates `CounterAction` with
  one variant per action (`Inc`, `Dec`, `Reset`); use it where a value
  is easier, as in `button_with`. Buttons share a row until it holds
  five; `ui.select(action, |id| Select::string(id)..)` gets a row of its
  own, and the action reads the choice with `ctx.values::<T>()`.
- An error from an action goes to your error handlers like a command's
  (`❌ The count cannot go below zero.` by default), and the message
  keeps its old render.
- Clicks on one View run one at a time, so `&mut self` needs no lock.
  `ctx.reply_view` makes the View the invoking user's: others get "This
  menu isn't yours.". `ctx.views()?.open(view, None)` opens one anyone
  may click.
- A View is kept in memory: it closes after five minutes without clicks
  and with the process, and later clicks get "This menu expired.".

Without the macro, implement `View` yourself: `type Action` (an enum
with `#[derive(ViewAction)]`, a type of your own that implements
`ViewAction` for actions that carry data, or `String`), `render` and an
`async fn on_action(&mut self, ctx: ComponentCtx, action: Self::Action)
-> Result` that matches on the action.

## Views that survive a restart

A **persistent View** keeps its state in the message instead of in
memory, so its buttons keep working after a restart. It needs the
`gateway` feature (on by default), serde for the state, `#[view(persistent)]`
and a signing key that stays the same across restarts:

```rust
# let store: Store = any();
#[derive(serde::Serialize, serde::Deserialize)]
struct Tally {
    count: i64,
}

#[view(persistent, name = "tally")]
impl Tally {
    fn render(&self, ui: &mut Ui<Self>) {
        ui.content(format!("Tally: **{}**", self.count));
        ui.button("+1", Self::add);
    }

    #[action]
    async fn add(&mut self, _ctx: ComponentCtx) -> Result {
        self.count += 1;
        Ok(())
    }
}

/// Shows a tally
#[command]
async fn tally(ctx: Ctx) -> Result {
    ctx.reply_persistent_view(Tally { count: 0 }).await?;
    Ok(())
}

Client::from_env()?
    .commands(tally)
    .view::<Tally>()
    // The signing key: VIEW_SECRET, or a file named by VIEW_SECRET_FILE.
    .views_secret_from_env("VIEW_SECRET")
    .store(store) // for states too large for a custom ID
```

`views_secret_from_env("VIEW_SECRET")` reads the key from the variable,
or from the file `VIEW_SECRET_FILE` names (for Docker and Kubernetes
secrets). Use at least 32 random bytes, such as the output of
`openssl rand -base64 48`, and the same value in every process of the
bot. When it is missing, empty, unreadable or too short, `build()` fails
with a message naming the variable, so the bot does not start with
buttons it cannot sign. The same key signs [flows](flows.md).

The block is the same as for an in-memory View; `#[view(persistent)]`
also implements `PersistentView`, whose keys are `name` (the type's name
in custom IDs; default the type name), `version`, `state_in_kv` and
`remove_on_expiry`, and a `fn ttl(&self) -> Duration` in the block sets
the expiry.

Every button's custom ID carries the View's type, the action and the
state, signed with the key and an expiry (30 days by default; override
`ttl`). A click checks the signature, rebuilds the state, runs the action
and updates the message to the new render, which signs new IDs with a
fresh expiry. A state that does not fit Discord's 100-character custom
IDs (or a type with `state_in_kv`) is kept in the store, and the
ID carries only the record's key.

- A click after the expiry gets an ephemeral "This menu expired.", one
  whose ID was altered gets "This button is no longer valid." Both are
  translatable (`rda-view-expired`, `rda-component-invalid`).
- `ctx.reply_persistent_view` makes the View the invoking user's; others
  get "This menu isn't yours.". `ctx.persistent_views()?.render(&view,
  None)` makes one anyone may click.
- To rotate the key, build the signer yourself instead of
  `views_secret_from_env`: sign with the new key and keep the old one
  for verifying, `.custom_id_signer(CustomIdSigner::new(new_key,
  clock).with_previous(old_key, retire_at))`.
- To update a View's message without a click (from a task, say), use
  `PersistentViews::edit_message`, which edits it by its message ID with
  the bot token; this works long after the 15-minute interaction token
  has expired, but not for ephemeral messages.
- Raise `version` when old states can no longer be read as the type:
  clicks on old messages then get the expired note. Adding fields with
  `#[serde(default)]` needs no new version. Renaming or removing an
  action method makes the old buttons that name it answer "This button
  is no longer valid.".
- An expired View keeps its buttons unless its type sets
  `remove_on_expiry` (`REMOVE_ON_EXPIRY = true` by hand) and the bot's [jobs](jobs.md) run the
  `PersistentViewExpiry` job: `Jobs::new(store).register(PersistentViewExpiry)`.
  Each render then schedules the removal of its message's components at
  its expiry; a later click moves it.
- Signing proves a custom ID came from the bot, not that the clicker may
  do what it says: check permissions in the action as a command would.
  Anyone can read a custom ID, so never put secrets in a View's state.

For a conversation of several steps (a select, then a form, then a
confirmation) use a [flow](flows.md) instead.

## Components V2

Components V2 lay a whole message out with components: text blocks,
boxes, images and files take the place of `content` and embeds. The
builders live in `rda::builders::component`; `Container` and `Section`
are also in the prelude.

| Component | Builder | What it shows |
|---|---|---|
| Text display | `Component::text("**Markdown**")` | A block of Markdown text |
| Container | `Container::new([..]).accent_color(Color::BLURPLE)` | A box around other components with an optional colored bar, like an embed; `.spoiler()` blurs it |
| Collapsible | `Collapsible::new([CollapsibleItem::new("Label", [..])])` | Up to ten items users click to see what is inside |
| Section | `Section::new(["text", ..], accessory)` | One to three texts next to a thumbnail, a button or an overflow menu |
| Thumbnail | `Thumbnail::new(url).description("alt text")` | A small image, as a section's accessory; `.size(..)` picks one of five sizes |
| Media gallery | `MediaGallery::new([MediaItem::new(url).description("alt text")])` | One to ten images or videos |
| File | `FileDisplay::new("report.pdf")` | A file uploaded with the same message |
| Separator | `Separator::new()`, `.large()`, `.invisible()` | Space between components, with a line unless invisible |

Action rows with buttons and select menus work in V2 messages too, at the
top or inside a container.

```rust
# let (ctx, logo_url): (Ctx, String) = any();
use rda::builders::component::{Separator, Thumbnail};

let notes = Container::new([
    Component::from(Section::new(
        ["# Version 1.4", "Faster startup and fewer pings."],
        Thumbnail::new(logo_url).description("The project logo"),
    )),
    Separator::new().large().into(),
    Component::text("**Fixed**\n- Duplicate pings"),
    Section::new(
        ["Read the whole changelog."],
        Button::link("Changelog", "https://github.com/rda-rs/rda"),
    )
    .into(),
])
.accent_color(Color::BLURPLE);

ctx.reply(Reply::new().component(notes)).await?;
```

A container takes a list of one type, so mixed components go through
`Component::from(..)` or `.into()`.

### Overflow menus

An overflow menu is a button that opens a menu of up to eight actions. It
sits next to buttons in an action row, or beside the text of a section:

```rust
use rda::builders::component::{MenuItem, OverflowMenu};

let actions = Component::row([
    Component::from(Button::primary("Mute", "case:mute")),
    OverflowMenu::new([MenuItem::new("Kick", "case:kick"), MenuItem::danger("Ban", "case:ban")])
        .group("More", [MenuItem::link("Rules", "https://example.com/rules")])
        .into(),
]);
```

Choosing an item works like clicking a button: a `#[component]` handler
receives it by its custom ID.

### Rules of a V2 message

**The `IS_COMPONENTS_V2` flag.** A reply with any of these components is
sent with the `IS_COMPONENTS_V2` message flag; RDA sets it for you
(`reply.is_v2()` tells whether it will). Setting the flag changes the
message's rules, and RDA checks them before sending:

- No `content`, embeds or poll: put text in text displays and containers.
- Attachments are not shown by themselves; show each with a
  `FileDisplay`, a `MediaGallery` item or a `Thumbnail` pointing at
  `attachment://<filename>`:

  ```rust
  # let text = String::new();
  # use rda::builders::component::FileDisplay;
  Reply::new()
      .component(Component::text("Your report is ready:"))
      .component(FileDisplay::new("report.txt"))
      .file(Upload::bytes("report.txt", text.into_bytes()))
  ```

- Up to 40 components in all, nested ones and section texts included,
  and up to 4000 characters across all text displays.
- Buttons and overflow menus sit in action rows or as a section's
  accessory, select menus
  in action rows, thumbnails only as an accessory; a container holds no
  other container.
- Alt text (`.description(..)`) of thumbnails and gallery items has up to
  1024 characters.

Discord never removes the flag again: an edit of a V2 message must stay
V2, and an edit that turns a classic message into V2 clears its content
and embeds. The [`components_v2`](../../examples/examples/components_v2.rs)
example shows a release note, a gallery and a file report.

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

`Client::from_env()?.strict_accessibility()` turns the warnings into
errors (nothing is sent), which is useful in tests and CI.
`Reply::accessibility_issues()` lists the problems without sending.

## Without macros

`ComponentBuilder` from `rda::interaction::builder` registers a handler
for a fixed custom ID with a closure; see the
[`basic_without_macros`](../../examples/examples/basic_without_macros.rs)
example.
