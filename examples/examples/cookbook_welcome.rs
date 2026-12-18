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
