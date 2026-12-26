//! Handlers for named schedules: Cloudflare Workers' Cron Triggers.

use std::fmt;
use std::sync::Arc;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_http::client::{Http, Priority};
use rda_model::timestamp::Timestamp;

use crate::error::Result;
use crate::sync::SharedFn;

/// What a [`CronTriggers`] handler gets: the REST client, the schedule
/// that fired and when it was due.
#[derive(Clone)]
pub struct ScheduledCtx {
    http: Http,
    cron: String,
    scheduled_at: Timestamp,
}

impl fmt::Debug for ScheduledCtx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScheduledCtx")
            .field("cron", &self.cron)
            .field("scheduled_at", &self.scheduled_at)
            .finish_non_exhaustive()
    }
}

impl ScheduledCtx {
    /// A context for the schedule `cron`, due at `scheduled_at`, whose
    /// handler talks to Discord through `http`. `rda::workers::scheduled`
    /// builds it from the Worker's event; build it yourself to drive the
    /// handlers from another scheduler or a test.
    pub fn new(http: Http, cron: impl Into<String>, scheduled_at: Timestamp) -> Self {
        Self {
            http,
            cron: cron.into(),
            scheduled_at,
        }
    }

    /// The REST client, built from the bot token.
    pub fn http(&self) -> &Http {
        &self.http
    }

    /// The cron expression that fired, as configured (for Workers, in
    /// `wrangler.toml`'s `[triggers] crons`).
    pub fn cron(&self) -> &str {
        &self.cron
    }

    /// When the run was due. A run can start a little later; use this,
    /// not the current time, to decide which period the run covers.
    pub fn scheduled_at(&self) -> Timestamp {
        self.scheduled_at
    }
}

/// A handler of a schedule, type-erased.
type Handler = Arc<dyn SharedFn<ScheduledCtx, BoxFuture<'static, Result>>>;

/// The handlers of a bot's schedules, by cron expression: what runs when
/// a Cloudflare Worker's Cron Trigger fires (with
/// `rda::workers::scheduled`, feature `worker-09`).
///
/// A Worker has no process that stays up, so the gateway client's
/// tasks (`rda::tasks`) and job workers do not exist there. Instead,
/// Cloudflare calls the Worker's `scheduled` handler for each cron
/// expression listed under `[triggers] crons` in `wrangler.toml`, with
/// that expression; `CronTriggers` routes it to the handlers registered
/// for it. Expressions are compared with their whitespace normalized, so
/// `"0  * * * *"` and `"0 * * * *"` are the same schedule.
///
/// # Examples
///
/// ```
/// use rda::http_mode::{CronTriggers, ScheduledCtx};
///
/// let triggers = CronTriggers::new()
///     .on("*/30 * * * *", |ctx: ScheduledCtx| async move {
///         // ctx.http() talks to Discord, for example to post a summary.
///         let _ = ctx.scheduled_at();
///         Ok(())
///     })
///     .on("0 4 * * *", |_ctx: ScheduledCtx| async { Ok(()) });
/// assert_eq!(triggers.crons().count(), 2);
/// ```
#[derive(Clone, Default)]
pub struct CronTriggers {
    routes: Vec<(String, Handler)>,
}

impl fmt::Debug for CronTriggers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.crons()).finish()
    }
}

/// `cron` with single spaces between its fields.
fn normalize(cron: &str) -> String {
    cron.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl CronTriggers {
    /// No handlers yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Runs `handler` whenever the schedule `cron` fires. Several handlers
    /// for one schedule run one after another, in the order they were
    /// added.
    pub fn on<F, Fut>(mut self, cron: &str, handler: F) -> Self
    where
        F: Fn(ScheduledCtx) -> Fut + MaybeSend + MaybeSync + 'static,
        Fut: Future<Output = Result> + MaybeSend + 'static,
    {
        let erased: Handler =
            Arc::new(move |ctx| -> BoxFuture<'static, Result> { Box::pin(handler(ctx)) });
        self.routes.push((normalize(cron), erased));
        self
    }

    /// The registered cron expressions, normalized, once each, in the
    /// order they were first added: the list for `wrangler.toml`.
    pub fn crons(&self) -> impl Iterator<Item = &str> {
        let mut crons: Vec<&str> = Vec::new();
        for (cron, _) in &self.routes {
            if !crons.contains(&cron.as_str()) {
                crons.push(cron);
            }
        }
        crons.into_iter()
    }

    /// Runs the handlers of `ctx`'s [schedule](ScheduledCtx::cron) and
    /// returns how many there were; 0 when none is registered for it.
    /// Every handler runs, even after one fails.
    ///
    /// # Errors
    ///
    /// The first handler error.
    pub async fn run(&self, ctx: ScheduledCtx) -> Result<usize> {
        let cron = normalize(&ctx.cron);
        let mut ran = 0;
        let mut failure = None;
        for (_, handler) in self.routes.iter().filter(|(route, _)| *route == cron) {
            ran += 1;
            // Scheduled work is background work, like a task.
            if let Err(error) = Priority::Background.scope(handler(ctx.clone())).await {
                tracing::error!(cron = %cron, %error, "a scheduled handler failed");
                failure.get_or_insert(error);
            }
        }
        match failure {
            Some(error) => Err(error),
            None => Ok(ran),
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
