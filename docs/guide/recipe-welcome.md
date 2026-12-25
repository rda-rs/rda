# Welcome message

Greets every member who joins with an embed. The message goes to the
channel in the `WELCOME_CHANNEL` environment variable when it is set, and
otherwise to the server's system channel (the one Discord posts its own
join messages in, set under Server Settings › Overview).

**Needs:** the **Server Members** intent. It is privileged: turn it on in
the Developer Portal (Bot › Privileged Gateway Intents), or the bot stops
at start-up with an error that says so. The handler asks for the intent by
itself. In the welcome channel the bot needs View Channel, Send Messages
and Embed Links.

In a server with rules to accept (Membership Screening), a new member has
`member.pending == true` and cannot write yet. To act only when they have
accepted, for example to give them a role, wait for the `GuildMemberUpdate`
with `pending == Some(false)`; the `welcome` plugin of
`rda new --template community` does that.

<!-- file: examples/examples/cookbook_welcome.rs -->
```rust
//! Cookbook: greets every member who joins with an embed, in the channel
//! named by `WELCOME_CHANNEL` or else in the server's system channel.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_welcome
//! ```

use std::sync::Arc;

use rda::prelude::*;

/// The channel set in `WELCOME_CHANNEL`, if any; it wins over the system
/// channel of every server.
struct WelcomeChannel(Option<ChannelId>);

#[rda::main]
async fn main() -> Result {
    let configured = std::env::var("WELCOME_CHANNEL")
        .ok()
        .and_then(|id| id.parse().ok());
    Client::from_env()?
        .state(WelcomeChannel(configured))
        // A `GuildMemberAdd` handler adds the Server Members intent by
        // itself; it must also be turned on in the Developer Portal.
        .on(
            async |member: GuildMemberAdd,
                   cache: Arc<Cache>,
                   ctx: EventCtx,
                   State(welcome): State<WelcomeChannel>| {
                // The server's system channel, where Discord posts its own
                // join messages, comes from the cache.
                let system = || cache.guild(member.guild_id)?.structure().guild()?.system_channel_id;
                let Some(channel) = welcome.0.or_else(system) else {
                    return Ok(());
                };
                let embed = Embed::new()
                    // The member's display name and avatar at the top.
                    .author(&member.user)
                    .title("Welcome!")
                    .description(format!(
                        "Glad to have you here, {}. Say hello and have a look around.",
                        member.user.id.mention()
                    ))
                    .color(Color::GREEN);
                channel.send(&ctx, embed).await?;
                Ok(())
            },
        )
        .run()
        .await
}
```

Notes:

- A server without a system channel, and no `WELCOME_CHANNEL`, gets no
  message. To let each server pick its own channel, keep it in
  [per-guild settings](settings.md).
- The mention in the embed shows the member's name but pings nobody: RDA's
  messages ping no one unless you ask for it with `Reply::ping`.
- Members who join while the bot is offline get no welcome; Discord does
  not replay member events.
