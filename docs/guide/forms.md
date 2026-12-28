# Forms

A modal is a form with up to five inputs. Describe it with a struct:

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

## Routed: `#[modal]` handlers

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

## Inline: `ctx.modal()`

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
shown to the user. With `concurrency = per_user(1)` they need not wait for
that: using the command again ends the first use. `.prefill(value)` fills the inputs with
earlier values. An inline wait does not survive a restart. A value that does
not fit its field (`abc` for a number) is explained to the user by itself, and
the call returns an error: `?` ends the handler without a second message.

Answer the form with that `ModalCtx`, because the user waits there. It answers
like the command: an `ephemeral` command makes the reply to its form ephemeral
too. An error your handler returns after the form is shown there as well.

See the [`modal_feedback`](../../examples/examples/modal_feedback.rs)
example for both styles.

## Other modal inputs

The type of a field decides its input:

```rust
#[derive(Choice)]
enum Severity {
    Low,
    High,
}

#[derive(Modal)]
#[modal(title = "Report")]
struct Report {
    #[input(label = "Who is it about?")]
    user: UserId, // a menu to pick a user
    #[input(label = "How bad is it?")]
    severity: Severity, // radio buttons
    #[input(label = "Screenshots", types = ["image"], max = 3)]
    proof: Vec<Attachment>, // up to 3 pictures, or none
    #[input(label = "Stay anonymous")]
    anonymous: bool, // a checkbox
    #[input(label = "How often?", min = 1, max = 100)]
    times: Option<u32>, // a text box that takes a number
}

/// Reports someone
#[command]
async fn report(ctx: Ctx) -> Result {
    let (form, answer) = ctx.modal::<Report>().await?;
    let files = form.proof.len();
    answer.reply(format!("Thanks! {files} file(s) received.")).ephemeral().await?;
    Ok(())
}
```

`Duration` (`1h30m`), `RoleId`, `ChannelId`, `Color`, lists of IDs and an
`Option` of any of these work as well; `ModalField` lists them all. Numbers and
durations take `min` and `max` (`max = hours(48)`). Discord checks neither, so
a wrong value is answered with a message that names the field. On a `Vec` they
say how many to choose; with `min = 1` the field must be filled in.

Texts that only the running bot knows are set when the form opens:
`ctx.modal::<Report>().form(|form| form.title(title).relabel("user", "Wer?"))`,
where `"user"` is the name of the struct's field.

For more control, build the form by hand with
`rda::builders::modal`. A label can hold a file picker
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
