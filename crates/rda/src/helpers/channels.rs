//! Whether a channel that someone chose may be used for them.
//!
//! A log, a welcome message or an announcement is posted by the bot, but a
//! person chooses the channel. Discord checks only the bot when it posts. A
//! bot that does not check the person lets everyone who may change its
//! settings write where they cannot write themselves.
//! [`check_channel_choice`] asks both, and tells at once when the bot could
//! not post there.

use rda_http::error::codes;
use rda_model::id::ChannelId;
use rda_model::permissions::Permissions;

use crate::context::InteractionContext;
use crate::error::{Error, Result};
use crate::texts::{self, Value};

/// Refuses `channel` when it is not in the server, or when the bot or the
/// member who used `ctx` lacks one of the permissions `needed` in it. Both
/// need View Channel in any case, so `needed` names what the bot will do
/// there: [`SEND_MESSAGES`](Permissions::SEND_MESSAGES) for messages, with
/// [`EMBED_LINKS`](Permissions::EMBED_LINKS) for embeds, or
/// [`CONNECT`](Permissions::CONNECT) for a voice channel. For a thread,
/// `SEND_MESSAGES` means
/// [`SEND_MESSAGES_IN_THREADS`](Permissions::SEND_MESSAGES_IN_THREADS),
/// which is what writing there needs.
///
/// Check when the channel is chosen. The permissions may change later, so
/// posting can still fail; the error says so then.
///
/// The server comes from the client's cache. A bot without one, such as in
/// HTTP mode, asks its external store or Discord instead; see
/// [`resolve`](crate::resolve). For answers of your own, use
/// [`Resolver::permissions_in`](crate::resolve::Resolver::permissions_in).
///
/// # Errors
///
/// A [user error](Error::is_user) that names the channel and what is missing
/// (the texts have the keys `rda-channel-..`, see [`crate::texts`]); "This
/// only works in a server." outside a guild. The REST error when the server
/// has to be asked for and Discord does not say.
///
/// # Examples
///
/// ```no_run
/// use rda::helpers::channels::check_channel_choice;
/// use rda::interaction::resolved::TextChannel;
/// use rda::prelude::*;
///
/// /// Chooses where the bot posts the news
/// #[command(guild_only, default_permissions = MANAGE_GUILD)]
/// async fn news_channel(ctx: Ctx, channel: TextChannel) -> Result {
///     let needed = Permissions::SEND_MESSAGES | Permissions::EMBED_LINKS;
///     check_channel_choice(&ctx, channel.id, needed).await?;
///     // .. save it ..
///     ctx.reply(format!("The news will be in {}.", channel.mention())).await?;
///     Ok(())
/// }
/// # let _ = news_channel;
/// ```
pub async fn check_channel_choice(
    ctx: &impl InteractionContext,
    channel: ChannelId,
    needed: Permissions,
) -> Result {
    let guild = ctx.guild_id()?;
    let member = ctx.member()?;
    let resolver = ctx.resolve();
    let mut needed = needed | Permissions::VIEW_CHANNEL;
    let code = |error: &Error| error.http_error().and_then(|error| error.code());
    match resolver.any_channel(channel).await {
        Ok(found) if found.guild_id() == guild => {
            // discord: developers/topics/permissions.mdx, "Inherited
            // Permissions (Threads)": SEND_MESSAGES is not inherited.
            if found.is_thread() && needed.contains(Permissions::SEND_MESSAGES) {
                needed -= Permissions::SEND_MESSAGES;
                needed |= Permissions::SEND_MESSAGES_IN_THREADS;
            }
        }
        Ok(_) => return Err(unknown()),
        Err(error) if code(&error) == Some(codes::UNKNOWN_CHANNEL) => return Err(unknown()),
        // discord: developers/topics/opcodes-and-status-codes.mdx, JSON
        // error code 50001: the bot does not see the channel.
        Err(error) if code(&error) == Some(codes::MISSING_ACCESS) => {
            return Err(lacking(channel, Permissions::VIEW_CHANNEL, true));
        }
        Err(error) => return Err(error),
    }
    let bot = resolver.bot_id().await?;
    let missing = needed - resolver.permissions_in(guild, bot, channel).await?;
    if !missing.is_empty() {
        return Err(lacking(channel, missing, true));
    }
    let missing = needed - resolver.permissions_of(guild, member, channel).await?;
    if !missing.is_empty() {
        return Err(lacking(channel, missing, false));
    }
    Ok(())
}

/// The error for a channel that is not in the server.
fn unknown() -> Error {
    Error::user_text(
        texts::CHANNEL_UNKNOWN,
        "This channel is not in this server.",
    )
}

/// The error for `missing` permissions in `channel`: the bot's, or those of
/// the member who chose it.
fn lacking(channel: ChannelId, missing: Permissions, bot: bool) -> Error {
    let place = channel.mention();
    let args = vec![
        ("channel", Value::Text(place.to_string())),
        ("permissions", Value::Text(missing.names().to_string())),
    ];
    let names = missing.names();
    if bot {
        let text = format!("I am missing permissions in {place}: {names}.");
        Error::user_text_with(texts::CHANNEL_BOT_LACKS, &text, args)
    } else {
        let text = format!("You are missing permissions in {place} yourself: {names}.");
        Error::user_text_with(texts::CHANNEL_USER_LACKS, &text, args)
    }
}
