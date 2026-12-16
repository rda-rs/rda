//! Cookbook: a ticket system. `/ticket-panel` posts an "Open a ticket"
//! button; a click opens a private thread with the member, and a "Close"
//! button that only the member who opened it or staff can use archives
//! and locks it.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_tickets
//! ```

use rda::http::api::{CreateTextThreadWithoutMessageRequest, UpdateThreadRequestPartial};
use rda::model::channel::ChannelType;
use rda::prelude::*;

/// Posts the button that opens tickets
#[command(
    name = "ticket-panel",
    guild_only,
    default_permissions = MANAGE_THREADS,
    bot_permissions = CREATE_PRIVATE_THREADS | SEND_MESSAGES_IN_THREADS | MANAGE_THREADS,
)]
async fn ticket_panel(ctx: Ctx) -> Result {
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
    let channel = ctx
        .channel_id()
        .or_user("Tickets only work in a channel.")?;
    let api = ctx.http().api();
    let name = format!(
        "ticket-{}",
        ctx.interaction()
            .user()
            .map_or("member", |user| &user.username)
    );
    let thread = api
        .create_thread(
            channel,
            CreateTextThreadWithoutMessageRequest::new(name)
                .kind(ChannelType::PrivateThread)
                // Only staff can add more people.
                .invitable(false)
                .into(),
        )
        .reason("Ticket opened")
        .await?;
    // A private thread is visible to its members and to everyone with
    // Manage Threads: add the member, staff sees it already.
    api.add_thread_member(thread.id, opener).await?;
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
        .interaction()
        .member()
        .and_then(|member| member.permissions)
        .is_some_and(|granted| granted.contains(Permissions::MANAGE_THREADS));
    rda::ensure!(
        ctx.user_id() == opener || staff,
        "Only the member who opened this ticket or staff can close it."
    );
    let thread = ctx
        .channel_id()
        .or_user("This button only works in a ticket.")?;
    // Edit the message before archiving: an archived thread takes no edits.
    ctx.update(format!("Ticket closed by {}.", ctx.user_id().mention()))
        .clear_components()
        .await?;
    ctx.http()
        .api()
        .update_channel(
            thread,
            UpdateThreadRequestPartial::new()
                .archived(true)
                // Locked: only staff can reopen it.
                .locked(true)
                .into(),
        )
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
