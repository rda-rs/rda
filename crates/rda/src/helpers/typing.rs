//! A typing indicator that lasts: [`TypingGuard`] shows "Bot is typing..."
//! in a channel until it is dropped.
//!
//! Discord shows the indicator for ten seconds after one request, or
//! until the bot sends a message. For work that takes longer, the guard
//! sends the request again every [`TYPING_INTERVAL`] in a task of the
//! client, and stops when it is dropped, when the client shuts down or
//! when Discord refuses the request for good (the bot cannot see the
//! channel, or it is gone).
//!
//! ```no_run
//! use rda::prelude::*;
//!
//! /// Builds a long report
//! #[command(prefix)]
//! async fn report(ctx: Ctx) -> Result {
//!     let typing = ctx.typing_guard();
//!     let text = String::from("Done."); // ... slow work ...
//!     drop(typing);
//!     ctx.reply(text).await?;
//!     Ok(())
//! }
//! ```
//!
//! `#[command(typing)]` keeps the indicator on while a prefix command
//! runs, without code in the handler.

use std::time::Duration;

use rda_base::rt::TaskHandle;
use rda_http::client::Http;
use rda_model::id::ChannelId;

use crate::context::Context;
use crate::error::Result;

// discord: developers/resources/channel.mdx, "Trigger Typing Indicator":
// the indicator expires after 10 seconds.
/// How often a [`TypingGuard`] sends the indicator again: eight seconds,
/// so a new request reaches Discord before the last one's ten seconds
/// run out even when it is slow.
pub const TYPING_INTERVAL: Duration = Duration::from_secs(8);

/// Keeps the typing indicator on in a channel until it is dropped: from
/// [`Ctx::typing_guard`](crate::interaction::ctx::Ctx::typing_guard) or
/// [`TypingExt::typing_guard`]. See the [module docs](self).
///
/// The indicator is sent at once and then every [`TYPING_INTERVAL`] by a
/// task of the client, which a shutdown stops too. A failed request is
/// logged; one Discord refuses for good (a 4xx answer, such as a channel
/// the bot cannot see) ends the task, so a guard never retries in vain.
/// Discord clients may go on showing the indicator for a few seconds
/// after the guard is dropped, or until the bot's next message.
#[must_use = "the typing indicator stops when the guard is dropped"]
#[derive(Debug)]
pub struct TypingGuard {
    task: TaskHandle,
}

impl TypingGuard {
    /// Starts the indicator in `channel` with `http`, in a task that
    /// `spawn` starts (the context's tracked task).
    pub(crate) fn start<E>(
        http: Http,
        channel: ChannelId,
        spawn: impl FnOnce(TypingTask) -> std::result::Result<TaskHandle, E>,
    ) -> std::result::Result<Self, E> {
        let task = spawn(TypingTask { http, channel })?;
        Ok(Self { task })
    }

    /// Stops the indicator now, as dropping the guard does.
    pub fn stop(self) {}
}

impl Drop for TypingGuard {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The work of a [`TypingGuard`]: what its task runs.
pub(crate) struct TypingTask {
    http: Http,
    channel: ChannelId,
}

impl TypingTask {
    /// Sends the indicator every [`TYPING_INTERVAL`] until a request is
    /// refused for good; the guard aborts it before that.
    pub(crate) async fn run(self) {
        let clock = std::sync::Arc::clone(self.http.clock());
        loop {
            if let Err(error) = self.http.api().trigger_typing_indicator(self.channel).await {
                let refused = error
                    .status()
                    .is_some_and(|status| (400..500).contains(&status));
                tracing::debug!(%error, channel = %self.channel, "the typing indicator failed");
                if refused {
                    return;
                }
            }
            clock.sleep(TYPING_INTERVAL).await;
        }
    }
}

/// Starts a lasting typing indicator in a channel; in the prelude.
///
/// Call these methods, but do not implement the trait: later versions add
/// methods to it.
pub trait TypingExt {
    /// Shows the typing indicator in the channel until the returned guard
    /// is dropped; see [`TypingGuard`]. `via` is the context whose client
    /// runs the task (a handler's, a task's or a job's).
    ///
    /// # Errors
    ///
    /// An internal error when `via` belongs to no client (a task runner or
    /// job worker started by hand), so there is nothing to run the task.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// # async fn run(ctx: EventCtx, channel: ChannelId) -> Result {
    /// let typing = channel.typing_guard(&ctx)?;
    /// // ... slow work ...
    /// typing.stop();
    /// channel.send(&ctx, "Done.").await?;
    /// # Ok(()) }
    /// ```
    fn typing_guard(self, via: &impl Context) -> Result<TypingGuard>;
}

impl TypingExt for ChannelId {
    fn typing_guard(self, via: &impl Context) -> Result<TypingGuard> {
        TypingGuard::start(via.http().clone(), self, |task| {
            let stop = via.cancelled();
            via.spawn(async move {
                race(task.run(), stop).await;
            })
        })
    }
}

/// Runs `work` until it or `stop` completes.
pub(crate) async fn race(
    work: impl std::future::Future<Output = ()>,
    stop: impl std::future::Future<Output = ()>,
) {
    let mut work = std::pin::pin!(work);
    let mut stop = std::pin::pin!(stop);
    std::future::poll_fn(|cx| {
        if work.as_mut().poll(cx).is_ready() || stop.as_mut().poll(cx).is_ready() {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
}

impl crate::interaction::ctx::Ctx {
    /// Shows the typing indicator in this use's channel until the
    /// returned guard is dropped; see [`TypingGuard`].
    ///
    /// Meant for prefix commands that work for more than a few seconds
    /// before they answer (`#[command(typing)]` does it for the whole
    /// command). A slash command shows "thinking..." with
    /// [`defer`](Self::defer) instead; the indicator works there too, but
    /// shows the bot typing in the channel, not in the command's answer.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Counts the members
    /// #[command(prefix)]
    /// async fn census(ctx: Ctx) -> Result {
    ///     let _typing = ctx.typing_guard();
    ///     let count = 42; // ... slow work ...
    ///     ctx.reply(format!("{count} members.")).await?;
    ///     Ok(())
    /// }
    /// ```
    ///
    /// # Panics
    ///
    /// When called outside a tokio runtime; handlers always run inside
    /// one.
    pub fn typing_guard(&self) -> TypingGuard {
        let stop = self.cancelled();
        let started = TypingGuard::start(self.http().clone(), self.channel_id(), |task| {
            Ok::<_, std::convert::Infallible>(self.spawn(async move {
                race(task.run(), stop).await;
            }))
        });
        match started {
            Ok(guard) => guard,
            Err(never) => match never {},
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::sync::Arc;

    use rda_base::time::Wall;
    use rda_http::route::Method;
    use rda_rt::test::TestClock;
    use rda_test::mock::{MockDiscord, MockResponse};

    use super::*;

    const TYPING: &str = "/channels/{channel_id}/typing";

    fn http(discord: &MockDiscord, clock: &TestClock) -> Http {
        let runtime = rda_rt::tokio::TokioRuntime::new(rda_rt::tokio::TaskTracker::new());
        let (http, _limiter) = Http::builder(rda_model::secret::Token::new("token").unwrap())
            .transport(discord.transport())
            .build(&runtime, Arc::new(clock.clone()))
            .unwrap();
        http
    }

    /// Lets the spawned task run until it waits on the clock.
    async fn settle() {
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
    }

    fn start(
        discord: &MockDiscord,
        clock: &TestClock,
        tracker: &crate::sync::TaskTracker,
    ) -> TypingGuard {
        let channel = ChannelId::new(20).unwrap();
        TypingGuard::start(http(discord, clock), channel, |task| {
            Ok::<_, std::convert::Infallible>(crate::interaction::background::spawn(
                tracker,
                task.run(),
            ))
        })
        .unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn the_indicator_is_sent_again_until_the_guard_is_dropped() {
        let discord = MockDiscord::new();
        discord.respond_always(Method::Post, TYPING, MockResponse::no_content());
        let clock = TestClock::new(Wall::from_unix_millis(0));
        let tracker = crate::sync::TaskTracker::new();
        let guard = start(&discord, &clock, &tracker);
        settle().await;
        assert_eq!(discord.calls_to(Method::Post, TYPING).len(), 1);
        clock.advance(TYPING_INTERVAL).await;
        settle().await;
        assert_eq!(discord.calls_to(Method::Post, TYPING).len(), 2);
        guard.stop();
        clock.advance(TYPING_INTERVAL * 3).await;
        settle().await;
        assert_eq!(discord.calls_to(Method::Post, TYPING).len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_indicator_is_not_retried() {
        let discord = MockDiscord::new();
        let missing_access = r#"{"code": 50001, "message": "Missing Access"}"#;
        discord.respond_always(
            Method::Post,
            TYPING,
            MockResponse::json(403, missing_access),
        );
        let clock = TestClock::new(Wall::from_unix_millis(0));
        let tracker = crate::sync::TaskTracker::new();
        let _guard = start(&discord, &clock, &tracker);
        settle().await;
        clock.advance(TYPING_INTERVAL * 3).await;
        settle().await;
        assert_eq!(discord.calls_to(Method::Post, TYPING).len(), 1);
    }
}
