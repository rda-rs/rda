//! The built-in middleware: [`IgnoreBots`], [`LogCommands`] and
//! [`Timeout`].

use std::time::Duration;

#[cfg(feature = "gateway")]
use rda_model::gateway::DispatchEvent;

use super::{Middleware, Next, point};
use crate::error::{Error, Result};
#[cfg(feature = "gateway")]
use crate::event::{AnyEvent, EventCtx};
use crate::interaction::ctx::Ctx;

/// Skips the handlers of events that other bots cause: messages they send
/// or edit, reactions they add and their typing.
///
/// ```
/// use rda::middleware::IgnoreBots;
/// use rda::prelude::*;
///
/// let client = Client::builder(Token::new("token").unwrap())
///     .middleware(IgnoreBots)
///     .build()
///     .unwrap();
/// # let _ = client;
/// ```
///
/// The bot is known from the payload: a message's `author`, or the
/// `member` of a reaction or typing event in a server. Events without such
/// a user (most of them), and reactions and typing in DMs, where Discord
/// sends no member, pass. The bot's own messages already reach no handler
/// unless
/// [`include_own_messages`](crate::client::ClientBuilder::include_own_messages)
/// is set; with it set, this middleware skips them too.
///
/// Like every event middleware it does not affect event streams, waits and
/// collectors, which see events first.
#[cfg(feature = "gateway")]
#[derive(Clone, Copy, Debug, Default)]
pub struct IgnoreBots;

#[cfg(feature = "gateway")]
impl IgnoreBots {
    /// Whether `event` is caused by a bot, as far as its payload tells.
    fn by_bot(event: &DispatchEvent) -> bool {
        // discord: developers/events/gateway-events.mdx, "Message Create"
        // (`author`), "Message Reaction Add" and "Typing Start" (`member`,
        // sent in guilds only); developers/resources/user.mdx (`bot`).
        let member_is_bot = |member: Option<&rda_model::guild::GuildMember>| {
            member.and_then(|member| member.user.bot).unwrap_or(false)
        };
        match event {
            DispatchEvent::MessageCreate(message) | DispatchEvent::MessageUpdate(message) => {
                message.author.is_bot()
            }
            DispatchEvent::MessageReactionAdd(reaction) => member_is_bot(reaction.member.as_ref()),
            DispatchEvent::TypingStart(typing) => member_is_bot(typing.member.as_ref()),
            _ => false,
        }
    }
}

#[cfg(feature = "gateway")]
impl Middleware<point::Event> for IgnoreBots {
    async fn call(&self, input: (AnyEvent, EventCtx), next: Next<point::Event>) -> Result {
        if Self::by_bot(&input.0) {
            return Ok(());
        }
        next.run(input).await
    }
}

/// Logs each command use at INFO, with the `tracing` target `rda::command`:
/// the command's name, the user, the server (if any), how long it took and
/// whether it failed.
///
/// ```text
/// INFO rda::command: command finished command="ban" user=7 guild=Some(500) millis=12 ok=true
/// ```
///
/// Add it as the first middleware to time everything after it. Failed uses
/// log the error's kind only; the error itself goes on to the error
/// handlers as usual. No option values or message text are logged.
#[derive(Clone, Copy, Debug, Default)]
pub struct LogCommands;

impl Middleware<point::Command> for LogCommands {
    async fn call(&self, ctx: Ctx, next: Next<point::Command>) -> Result {
        let clock = std::sync::Arc::clone(ctx.http().clock());
        let command = ctx.command_name().unwrap_or_default().to_owned();
        let user = ctx.user_id().get();
        let guild = ctx.guild_id().ok().map(|guild| guild.get());
        let start = clock.mono();
        let result = next.run(ctx).await;
        let millis = clock.mono().saturating_duration_since(start).as_millis();
        match &result {
            Ok(()) => tracing::info!(
                target: "rda::command",
                command,
                user,
                guild,
                millis,
                ok = true,
                "command finished"
            ),
            Err(error) => tracing::info!(
                target: "rda::command",
                command,
                user,
                guild,
                millis,
                ok = false,
                kind = ?error.kind(),
                "command failed"
            ),
        }
        result
    }
}

/// Stops a command that runs longer than its limit, and sends it to the
/// error handlers as [`ErrorKind::HandlerTimeout`](crate::error::ErrorKind::HandlerTimeout).
///
/// The client already stops every handler at the interaction's deadline;
/// this sets a shorter limit, for all commands it covers (register it on a
/// command, group or plugin to limit only those). The handler's future is
/// dropped at the limit, so it stops at its next `.await`; work it spawned
/// keeps running.
///
/// ```
/// use std::time::Duration;
/// use rda::middleware::Timeout;
/// use rda::prelude::*;
///
/// let client = Client::builder(Token::new("token").unwrap())
///     .middleware(Timeout(Duration::from_secs(5)))
///     .build()
///     .unwrap();
/// # let _ = client;
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeout(pub Duration);

impl Middleware<point::Command> for Timeout {
    async fn call(&self, ctx: Ctx, next: Next<point::Command>) -> Result {
        let limit = self.0;
        let sleep = ctx.http().clock().sleep(limit);
        let work = next.run(ctx);
        crate::interaction::router::before(work, sleep)
            .await
            .unwrap_or_else(|| Err(Error::timeout(limit)))
    }
}
