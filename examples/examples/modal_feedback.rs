//! Modals (pop-up forms) in two styles:
//!
//! - `/feedback` opens a form whose submission goes to a `#[modal]`
//!   handler, routed by custom ID like a button. It works even if the bot
//!   restarts while the user is typing.
//! - `/rename` opens a form and waits for it inline with `ctx.modal()`,
//!   which reads top to bottom but is lost on a restart.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example modal_feedback
//! ```

// An example prints to the terminal; the library itself never does.
#![allow(clippy::print_stdout)]

use rda::prelude::*;

/// The feedback form. Each field is one text input: `String` is required,
/// `Option<String>` optional (`None` when left empty). Titles, labels and
/// limits are checked against Discord's rules at compile time.
#[derive(Modal)]
#[modal(title = "Feedback")]
struct Feedback {
    #[input(label = "Subject", max_length = 100)]
    subject: String,
    #[input(
        label = "Details",
        paragraph,
        placeholder = "What happened? What did you expect?",
        max_length = 1000
    )]
    details: Option<String>,
}

/// What kind of feedback it is; it travels in the form's custom ID.
#[derive(Choice, Clone, Copy, Debug)]
enum Topic {
    Bug,
    Idea,
}

/// Sends feedback to the developers
#[command]
async fn feedback(ctx: Ctx, #[option(desc = "What it is about")] topic: Topic) -> Result {
    // A modal must be the first answer to an interaction, within three
    // seconds: open it before doing anything slow.
    let is_bug = matches!(topic, Topic::Bug);
    ctx.show_modal(Feedback::form(feedback_sent::id(is_bug)))
        .await
}

/// A submitted feedback form; `form` is parsed from the submission and
/// `is_bug` from the custom ID.
#[modal("feedback:{is_bug}")]
async fn feedback_sent(ctx: ModalCtx, form: Feedback, is_bug: bool) -> Result {
    let kind = if is_bug { "bug report" } else { "idea" };
    println!(
        "New {kind} from {}: {} / {}",
        ctx.user_id(),
        form.subject,
        form.details.as_deref().unwrap_or("-")
    );
    ctx.reply(
        Reply::new()
            .content(format!("Thanks for the {kind} “{}”!", form.subject))
            .ephemeral(),
    )
    .await?;
    Ok(())
}

/// The rename form, used inline.
#[derive(Modal)]
#[modal(title = "Pick a nickname")]
struct Nickname {
    #[input(label = "Nickname", min_length = 2, max_length = 32)]
    name: String,
}

/// Suggests a nickname for yourself
#[command]
async fn rename(ctx: Ctx) -> Result {
    // Opens the form and waits up to five minutes for it. `prefill` could
    // fill the inputs with earlier values.
    let (form, submitted) = ctx.modal::<Nickname>().timeout(mins(5)).await?;
    // Answer the submission through its own context.
    submitted
        .reply(
            Reply::new()
                .content(format!("“{}” is a fine name.", form.name))
                .ephemeral(),
        )
        .await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    Client::builder(Token::from_env()?)
        .commands((feedback, rename))
        // Routed modal handlers are registered like components.
        .modals(feedback_sent)
        .on(async |ready: Ready| {
            println!("Logged in as {}", ready.user.username);
            Ok(())
        })
        .run()
        .await
        .map_err(|error| error.to_string())?;
    Ok(())
}
