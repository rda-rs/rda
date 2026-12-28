//! Cookbook: a ticket system. `/ticket-panel` posts an "Open a ticket"
//! button; a click opens a private thread with the member, and a "Close"
//! button that only the member who opened it or staff can use archives
//! and locks it.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_tickets
//! ```

use rda::prelude::*;

/// Posts the button that opens tickets
#[command(
    name = "ticket-panel",
    guild_only,
    default_permissions = MANAGE_THREADS,
    bot_permissions = CREATE_PRIVATE_THREADS | SEND_MESSAGES_IN_THREADS | MANAGE_THREADS,
)]
async fn ticket_panel(ctx: Ctx) -> Result {
    // discord: developers/topics/threads.mdx, "Public & Private Threads".
    rda::ensure!(
        ctx.channel().await?.kind() == ChannelType::GuildText,
        "A ticket is a private thread, which only a text channel can have. \
         Use the command in one."
    );
    ctx.reply("Need help? Open a ticket and the team will answer you privately.")
        .component(Component::row([Button::primary(
            "Open a ticket",
            open_ticket::id(),
        )]))
        .await?;
    Ok(())
}

/// A click on "Open a ticket": a private thread in the panel's channel.
#[component("ticket-open")]
async fn open_ticket(ctx: ComponentCtx) -> Result {
    let opener = ctx.user_id();
    let channel = ctx.channel_id();
    let name = format!(
        "ticket-{}",
        ctx.interaction()
            .user()
            .map_or("member", |user| &user.username)
    );
    let thread = channel
        .create_thread(&ctx, name)
        .private()
        // Only staff can add more people.
        .invitable(false)
        .reason("Ticket opened")
        .await?;
    // A private thread is visible to its members and to everyone with
    // Manage Threads: add the member, staff sees it already.
    thread.id.add_thread_member(&ctx, opener).await?;
    thread
        .id
        .send(
            &ctx,
            Reply::new()
                .content(format!(
                    "{} Tell us what you need; staff will be with you soon.",
                    opener.mention()
                ))
                .component(Component::row([Button::danger(
                    "Close",
                    close_ticket::id(opener),
                )])),
        )
        .await?;
    ctx.reply(format!("Your ticket is open: {}", thread.id.mention()))
        .ephemeral()
        .await?;
    Ok(())
}

/// A click on "Close". The custom ID carries who opened the ticket, so
/// the check works after a restart too.
#[component("ticket-close:{opener}")]
async fn close_ticket(ctx: ComponentCtx, opener: UserId) -> Result {
    let staff = ctx
        .member()
        .is_ok_and(|member| member.has_permission(Permissions::MANAGE_THREADS));
    rda::ensure!(
        ctx.user_id() == opener || staff,
        "Only the member who opened this ticket or staff can close it."
    );
    let thread = ctx.channel_id();
    // Edit the message before archiving: an archived thread takes no edits.
    ctx.update(format!("Ticket closed by {}.", ctx.user_id().mention()))
        .clear_components()
        .await?;
    thread
        .archive(&ctx)
        // Locked: only staff can reopen it.
        .locked(true)
        .reason("Ticket closed")
        .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?
        .commands(ticket_panel)
        .components((open_ticket, close_ticket))
        .run()
        .await
}
