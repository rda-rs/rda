# Tickets

`/ticket-panel` posts an "Open a ticket" button. A click opens a private
thread in that channel with the member who clicked, and posts a "Close"
button in it. Only the member who opened the ticket, or staff, can close
it; closing archives and locks the thread.

**Needs:** no intents. In the panel's channel, which must be a normal text
channel (Discord allows private threads only there), the bot needs
**Create Private Threads**, **Send Messages in Threads** and **Manage
Threads** (to lock the thread). `/ticket-panel` posts no panel where one of
these is missing, and says what is wrong. "Staff" means members with Manage Threads:
they see every private thread in the channel without being added. See
[Give the bot a permission](how-do-i.md#give-the-bot-a-permission). For a
ticket in a channel of its own, see
[Create channels and roles](channels-and-roles.md).

<!-- file: examples/examples/cookbook_tickets.rs -->
```rust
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
```

Notes:

- Both buttons work after a restart: "Open a ticket" has a fixed custom ID,
  and "Close" carries the opener's user ID in its custom ID, so the check
  needs no stored state.
- The staff check reads the clicker's permissions in the thread from the
  click itself (`member.has_permission(..)`, which counts Administrator
  as every permission); Discord has already applied the channel's
  overwrites.
- The ticket is not counted or remembered. To allow one open ticket per
  member, keep the open threads in a [store](settings.md#a-store) and look
  there before creating a new one.
- A locked thread can only be reopened by members with Manage Threads.
  Threads are archived by Discord too after a period without messages;
  sending a message in an archived thread that is not locked reopens it.

## Saving the conversation

`rda::ext::transcript` turns a channel or thread into a file:

```rust
# async fn save(ctx: Ctx, thread: ChannelId, log: ChannelId) -> Result {
let transcript = rda::ext::transcript(&ctx, thread).limit(500).await?;
log.send(&ctx, Reply::new().file(transcript.html_file("ticket.html")))
    .await?;
# Ok(())
# }
```

To keep the file yourself instead of posting it, see
[Keep transcripts and other files](blobs.md).

Without the *Message Content* intent the file shows who wrote when, but no
texts. `rda new my-bot --template community` has tickets with a staff role
and saved conversations.
