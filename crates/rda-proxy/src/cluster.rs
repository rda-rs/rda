//! Running several REST proxies side by side: the bots' buckets and global
//! limits are shared through Redis ([`RedisRateLimits`]), and while Redis
//! cannot be reached each proxy falls back to a share of the global limit
//! or refuses, as configured.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use rda_base::time::{Clock, Mono};
use rda_http::ratelimit::{RateLimitHeaders, TooMany};
use rda_http::route::Route;
use rda_model::secret::Token;
use rda_redis::{RedisRateLimits, SharedGrant};
use rda_store::StoreError;

use crate::metrics::Metrics;

/// How long after a failed call the proxy stops asking Redis and uses its
/// fallback. Each call to an unreachable server can take seconds before it
/// fails, so requests must not each wait for that; one request tries again
/// after this pause.
pub(crate) const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(1);

/// What a proxy does while the shared limits cannot be reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unavailable {
    /// Go on alone with `1 / cluster size` of each bot's global limit (and
    /// its own view of the buckets): every proxy doing so together stays
    /// within the global limit.
    Local {
        /// The global requests per second this proxy allows per bot.
        per_second: u32,
    },
    /// Answer `503` with `X-Rda-Proxy: unavailable`; clients retry or fail
    /// over as their policy says.
    Refuse,
}

/// The name of a bot in the shared keys: a keyed hash of its token, never
/// the token, and the same in every proxy.
pub(crate) fn bot_name(token: &Token) -> String {
    let hash =
        rda_rt::crypto::hmac_sha256(b"rda-proxy-shared-limits", token.expose_secret().as_bytes());
    hash[..8].iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The shared limits of one bot and its local fallback window.
pub(crate) struct SharedBot {
    limits: RedisRateLimits,
    fallback: Mutex<Window>,
}

impl SharedBot {
    pub(crate) fn new(limits: RedisRateLimits) -> Self {
        Self {
            limits,
            fallback: Mutex::new(Window::default()),
        }
    }
}

/// A one-second global window kept by this proxy alone.
#[derive(Debug, Default)]
struct Window {
    start: Option<Mono>,
    used: u32,
}

impl Window {
    /// Takes a slot at `now`, or returns how long until one is free.
    fn take(&mut self, now: Mono, per_second: u32) -> Option<Duration> {
        let start = match self.start {
            Some(start) if now < start + Duration::from_secs(1) => start,
            _ => {
                self.start = Some(now);
                self.used = 0;
                now
            }
        };
        if self.used >= per_second.max(1) {
            return Some(start + Duration::from_secs(1) - now);
        }
        self.used += 1;
        None
    }
}

/// How a request got past the shared limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Passed {
    /// Through Redis: report its response with [`Cluster::complete`].
    Shared,
    /// Without Redis (not shared, or the fallback): nothing to report.
    Local,
}

/// Why a request may not go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Held {
    /// It would wait past its deadline; it could go after this long.
    TooLong(Duration),
    /// Redis is unreachable and the policy is to refuse.
    Unavailable,
}

/// The cluster settings of a proxy.
pub(crate) struct Cluster {
    unavailable: Unavailable,
    /// Until when (mono nanoseconds) Redis is not asked after a failure.
    paused_until: AtomicU64,
    reachable: AtomicBool,
}

impl Cluster {
    pub(crate) fn new(unavailable: Unavailable) -> Self {
        Self {
            unavailable,
            paused_until: AtomicU64::new(0),
            reachable: AtomicBool::new(true),
        }
    }

    /// Waits until the bot's shared limits let a request on `route` go, or
    /// refuses when that would be after `deadline`.
    pub(crate) async fn acquire(
        &self,
        bot: &SharedBot,
        route: &Route,
        deadline: Mono,
        clock: &dyn Clock,
        metrics: &Metrics,
    ) -> Result<Passed, Held> {
        loop {
            let now = clock.mono();
            if now.as_nanos() < self.paused_until.load(Ordering::Relaxed) {
                return self.fallback(bot, deadline, clock).await;
            }
            match bot.limits.acquire(route.key(), route.kind()).await {
                Ok(SharedGrant::Go) => {
                    self.reached(metrics);
                    return Ok(Passed::Shared);
                }
                Ok(SharedGrant::Wait(wait)) => {
                    self.reached(metrics);
                    metrics.shared_wait();
                    let now = clock.mono();
                    if now + wait > deadline {
                        return Err(Held::TooLong(wait));
                    }
                    clock.sleep(wait).await;
                }
                Err(error) => {
                    self.failed(&error, clock, metrics);
                    return self.fallback(bot, deadline, clock).await;
                }
                Ok(_) => return Ok(Passed::Shared),
            }
        }
    }

    /// Reports the response of a request that passed through Redis.
    pub(crate) async fn complete(
        &self,
        bot: &SharedBot,
        route: &Route,
        headers: Option<&RateLimitHeaders>,
        too_many: Option<TooMany>,
        clock: &dyn Clock,
        metrics: &Metrics,
    ) {
        let reported = bot
            .limits
            .complete(route.key(), route.kind(), headers, too_many)
            .await;
        if let Err(error) = reported {
            self.failed(&error, clock, metrics);
        }
    }

    /// The fallback while Redis is unreachable.
    async fn fallback(
        &self,
        bot: &SharedBot,
        deadline: Mono,
        clock: &dyn Clock,
    ) -> Result<Passed, Held> {
        let Unavailable::Local { per_second } = self.unavailable else {
            return Err(Held::Unavailable);
        };
        loop {
            let now = clock.mono();
            let wait = bot
                .fallback
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take(now, per_second);
            match wait {
                None => return Ok(Passed::Local),
                Some(wait) if now + wait > deadline => return Err(Held::TooLong(wait)),
                Some(wait) => clock.sleep(wait).await,
            }
        }
    }

    fn reached(&self, metrics: &Metrics) {
        if !self.reachable.swap(true, Ordering::Relaxed) {
            tracing::info!("the shared rate limits in Redis are reachable again");
        }
        metrics.shared_reachable(true);
    }

    fn failed(&self, error: &StoreError, clock: &dyn Clock, metrics: &Metrics) {
        let until = clock.mono() + RETRY_AFTER_FAILURE;
        self.paused_until.store(until.as_nanos(), Ordering::Relaxed);
        metrics.shared_error();
        metrics.shared_reachable(false);
        if self.reachable.swap(false, Ordering::Relaxed) {
            match self.unavailable {
                Unavailable::Local { per_second } => tracing::error!(
                    %error,
                    per_second,
                    "the shared rate limits in Redis are unreachable; going on with this \
                     proxy's share of the global limit until Redis answers again"
                ),
                Unavailable::Refuse => tracing::error!(
                    %error,
                    "the shared rate limits in Redis are unreachable; refusing requests \
                     until Redis answers again"
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(millis: u64) -> Mono {
        Mono::ZERO + Duration::from_millis(millis)
    }

    #[test]
    fn the_fallback_window_allows_its_share_per_second() {
        let mut window = Window::default();
        assert_eq!(window.take(at(0), 2), None);
        assert_eq!(window.take(at(10), 2), None);
        assert_eq!(window.take(at(400), 2), Some(Duration::from_millis(600)));
        assert_eq!(window.take(at(1000), 2), None, "a new window");
    }

    #[test]
    fn bot_names_hide_the_token_and_are_stable() {
        let token = Token::new("bot-token-value.abc").unwrap();
        let name = bot_name(&token);
        assert_eq!(name.len(), 16);
        assert_eq!(name, bot_name(&token));
        assert!(!name.contains("bot-token"));
    }
}
