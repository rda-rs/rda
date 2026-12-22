//! The suggestion box from the guide's tutorial: `/suggest` posts an idea,
//! moderators approve it with a button or reject it with a reason. The
//! buttons keep working after a restart, because all they need is in their
//! custom ID.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example suggestion_box
//! ```

use rda::prelude::*;

/// Sends an idea to the server
#[command(guild_only)]
async fn suggest(
    ctx: Ctx,
    #[option(desc = "Your idea", min_length = 10, max_length = 1000)] idea: String,
) -> Result {
    let author = ctx.user_id();
    ctx.reply(
        Embed::new()
            .title("New suggestion")
            .description(idea)
            .field("From", author.mention().to_string()),
    )
    .component(Component::row([
        Button::success("Approve", approve::id(author)),
        Button::danger("Reject", reject::id(author)),
    ]))
    .await?;
    ctx.followup("Thanks! The moderators will look at it.")
        .ephemeral()
        .await?;
    Ok(())
}

/// Stops anyone who cannot manage the server.
fn ensure_moderator(ctx: &Ctx) -> Result {
    let moderator = ctx
        .user_permissions()
        .is_some_and(|permissions| permissions.contains(Permissions::MANAGE_GUILD));
    ensure!(moderator, "Only moderators can decide about suggestions.");
    Ok(())
}

/// A click on "Approve".
#[component("approve:{author}")]
async fn approve(ctx: ComponentCtx, author: UserId) -> Result {
    ensure_moderator(&ctx)?;
    ctx.update(format!(
        "✅ {} approved the idea of {}.",
        ctx.user_id().mention(),
        author.mention()
    ))
    .clear_components()
    .await?;
    Ok(())
}

/// The form a moderator fills in to reject an idea.
#[derive(Modal)]
#[modal(title = "Reject the suggestion")]
struct Rejection {
    #[input(label = "Reason", paragraph, max_length = 500)]
    reason: String,
}

/// A click on "Reject": opens the form.
#[component("reject:{author}")]
async fn reject(ctx: ComponentCtx, author: UserId) -> Result {
    ensure_moderator(&ctx)?;
    ctx.show_modal(Rejection::form(rejected::id(author))).await
}

/// The submitted form.
#[modal("rejected:{author}")]
async fn rejected(ctx: ModalCtx, form: Rejection, author: UserId) -> Result {
    ctx.update(format!(
        "❌ {} rejected the idea of {}: {}",
        ctx.user_id().mention(),
        author.mention(),
        form.reason
    ))
    .clear_components()
    .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    rda::telemetry::init()?;
    Client::from_env()?
        .commands(suggest)
        .components((approve, reject))
        .modals(rejected)
        .run()
        .await
}
