//! What holds a request back: circuit breakers, sublimits and the brake.

use std::future::poll_fn;
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;

use rda_base::time::{Clock, Mono};

use super::{Auth, Guard, Inner, Priority};
use crate::circuit::{
    Admit, CircuitClass, CircuitState, GATEWAY_ONLY_MAX_WAIT, GATEWAY_ONLY_QUEUE,
    waits_in_gateway_only,
};
use crate::error::HttpError;
use crate::ratelimit::{BrakeLevel, RateLimitStats, SublimitKey};
use crate::route::{Major, Route, RouteKind};
use crate::sync::oneshot;

impl Inner {
    /// Waits until the sublimit remembered for `key` resets, if one is,
    /// without sending anything.
    ///
    /// # Errors
    ///
    /// [`HttpError::RateLimited`] when the sublimit resets later than
    /// `max_wait` from now: the request is refused at once instead of being
    /// sent into another 429.
    pub(super) async fn wait_sublimit(
        &self,
        route: &Route,
        key: &SublimitKey,
        max_wait: Duration,
        stats: &mut RateLimitStats,
    ) -> Result<(), HttpError> {
        let started = self.clock.mono();
        loop {
            let now = self.clock.mono();
            let Some(remaining) = self.lock().sublimits.remaining(key, now) else {
                return Ok(());
            };
            // Earlier waits of this call count toward `max_wait`, so a
            // sublimit that keeps moving cannot hold the request longer.
            let waited = now.saturating_duration_since(started);
            if waited.saturating_add(remaining) > max_wait {
                return Err(HttpError::__rate_limited(route.to_string(), remaining));
            }
            tracing::debug!(?remaining, "waiting for a sublimit to reset");
            self.clock.sleep(remaining).await;
            stats.waited = stats.waited.saturating_add(remaining);
        }
    }

    /// Counts a 403 toward the per-guild 403 breaker.
    pub(super) fn record_forbidden(&self, route: &Route) {
        let Some(guild) = forbidden_guild(route) else {
            return;
        };
        let now = self.clock.mono();
        let paused = self
            .lock()
            .forbidden
            .as_mut()
            .is_some_and(|forbidden| forbidden.record(guild.get(), now));
        if paused {
            tracing::warn!(
                guild = guild.get(),
                "a guild answered 403 Forbidden ten times within a minute; requests to it \
                 (except interaction responses) are paused for five minutes. Check the bot's \
                 permissions there"
            );
        }
    }

    /// The breakers `route` passes: its route group's and its host's;
    /// none for interaction-token routes.
    pub(super) fn breakers_of(&self, route: &Route) -> Option<[CircuitClass; 2]> {
        let class = CircuitClass::of(route)?;
        let host = if self.proxied(route) {
            CircuitClass::ProxyHost
        } else {
            CircuitClass::DiscordHost
        };
        Some([host, class])
    }

    /// Lets an attempt on `route` through the circuit breakers, or fails it
    /// with [`HttpError::CircuitOpen`] without sending it.
    pub(super) fn pass_breakers(&self, route: &Route) -> Result<Ticket<'_>, HttpError> {
        match self.breakers_of(route) {
            Some([host, class]) => self.pass(&[host, class], || route.to_string()),
            None => self.pass(&[], || route.to_string()),
        }
    }

    /// Like [`pass_breakers`](Self::pass_breakers), but a message send,
    /// edit or reaction refused while the bot is gateway-only waits for the
    /// breakers to let it through, up to `min(max_wait, 30 s)`, in a queue
    /// of at most [`GATEWAY_ONLY_QUEUE`] requests per client.
    ///
    /// The wait sleeps on the clock until the refusing breaker's
    /// `retry_after` (the end of its open time, or of the probe in flight)
    /// or the deadline, and wakes early when any breaker closes; each
    /// wake-up tries the breakers again, so the request may become the
    /// half-open probe itself. Dropping the future leaves the queue.
    ///
    /// # Errors
    ///
    /// [`HttpError::CircuitOpen`] at once for every other route, for a
    /// zero `max_wait`, when the bot is not gateway-only (only the route's
    /// own group is open) or when the queue is full; after the wait when
    /// the breakers still refuse at the deadline.
    pub(super) async fn pass_breakers_waiting(
        &self,
        route: &Route,
        max_wait: Duration,
    ) -> Result<Ticket<'_>, HttpError> {
        let mut error = match self.pass_breakers(route) {
            Ok(ticket) => return Ok(ticket),
            Err(error) => error,
        };
        let budget = max_wait.min(GATEWAY_ONLY_MAX_WAIT);
        if budget.is_zero() || !waits_in_gateway_only(route) || !self.gateway_only(route) {
            return Err(error);
        }
        let Some(_place) = Waiting::enter(self) else {
            tracing::debug!(
                route = route.template(),
                "gateway-only: the queue of waiting messages is full; the request fails at once"
            );
            self.metrics.gateway_only_dropped("queue_full");
            return Err(error);
        };
        tracing::debug!(
            route = route.template(),
            ?budget,
            "gateway-only: the request waits for the REST circuit breakers to close"
        );
        let deadline = self.clock.mono().saturating_add(budget);
        loop {
            let HttpError::CircuitOpen { retry_after, .. } = &error else {
                return Err(error);
            };
            let now = self.clock.mono();
            if now >= deadline {
                tracing::debug!(
                    route = route.template(),
                    "gateway-only: the breakers stayed open past the request's wait; it fails"
                );
                self.metrics.gateway_only_dropped("expired");
                return Err(error);
            }
            self.wait_for_close(now.saturating_add(*retry_after).min(deadline))
                .await;
            match self.pass_breakers(route) {
                Ok(ticket) => return Ok(ticket),
                Err(refused) => error = refused,
            }
        }
    }

    /// Whether the bot is gateway-only for `route`: the breaker of the host
    /// it goes to, or the breakers of all five route groups, are not
    /// closed (open, or half-open with the next request or a probe in
    /// flight).
    fn gateway_only(&self, route: &Route) -> bool {
        let Some([host, _]) = self.breakers_of(route) else {
            return false;
        };
        let now = self.clock.mono();
        let guard = self.lock();
        let Some(breakers) = guard.breakers.as_ref() else {
            return false;
        };
        let open = |class| breakers.get(class).state(now) != CircuitState::Closed;
        open(host) || CircuitClass::ROUTES.iter().copied().all(open)
    }

    /// Sleeps until `until` or until a breaker closes, whichever is first.
    async fn wait_for_close(&self, until: Mono) {
        let (sender, mut closed) = oneshot();
        {
            let mut guard = self.lock();
            // Waiters that went away (or woke by their timer) leave a
            // sender behind; drop those so the list stays bounded.
            guard.close_waiters.retain(|waiter| !waiter.is_closed());
            guard.close_waiters.push(sender);
        }
        let mut sleep = self.clock.sleep_until(until);
        poll_fn(|cx| {
            if Pin::new(&mut closed).poll(cx).is_ready() {
                return Poll::Ready(());
            }
            Pin::new(&mut sleep).poll(cx)
        })
        .await;
    }

    /// Lets an attempt through the breakers of `classes` (at most two), or
    /// fails it with [`HttpError::CircuitOpen`] naming `route()` without
    /// sending it.
    pub(super) fn pass(
        &self,
        classes: &[CircuitClass],
        route: impl Fn() -> String,
    ) -> Result<Ticket<'_>, HttpError> {
        let mut ticket = Ticket {
            inner: self,
            probes: Vec::new(),
            passed: None,
        };
        let classes: Passed = [classes.first().copied(), classes.get(1).copied()];
        if classes[0].is_none() {
            return Ok(ticket);
        }
        let now = self.clock.mono();
        let mut guard = self.lock();
        let Some(breakers) = guard.breakers.as_mut() else {
            return Ok(ticket);
        };
        for class in classes.into_iter().flatten() {
            match breakers.get_mut(class).admit(now) {
                Admit::Pass => {}
                Admit::Probe => {
                    self.metrics.circuit(class, CircuitState::HalfOpen);
                    ticket.probes.push(class);
                }
                Admit::Refuse(retry_after) => {
                    // A probe taken on the other breaker was never sent.
                    for probe in ticket.probes.drain(..) {
                        breakers.get_mut(probe).cancel_probe();
                    }
                    return Err(HttpError::CircuitOpen {
                        route: route(),
                        class,
                        retry_after,
                    });
                }
            }
        }
        drop(guard);
        ticket.passed = Some(classes);
        Ok(ticket)
    }

    /// Records an attempt's outcome on the breakers it passed.
    fn record_breakers(&self, classes: Passed, probes: &[CircuitClass], failed: bool) {
        let now = self.clock.mono();
        let mut guard = self.lock();
        let Guard {
            breakers,
            close_waiters,
            ..
        } = &mut *guard;
        let Some(breakers) = breakers.as_mut() else {
            return;
        };
        for class in classes.into_iter().flatten() {
            let breaker = breakers.get_mut(class);
            let before = breaker.state(now);
            breaker.record(now, failed, probes.contains(&class));
            let after = breaker.state(now);
            if after != before {
                match after {
                    CircuitState::Open if class == CircuitClass::CdnHost => tracing::warn!(
                        class = class.as_str(),
                        "CDN circuit breaker opened: downloads from Discord's CDN are failing; \
                         they fail fast until a probe succeeds (API requests are not affected)"
                    ),
                    CircuitState::Open => tracing::warn!(
                        class = class.as_str(),
                        "REST circuit breaker opened: requests are failing on Discord's side; \
                         they fail fast until a probe succeeds"
                    ),
                    CircuitState::Closed => tracing::info!(
                        class = class.as_str(),
                        "REST circuit breaker closed: requests work again"
                    ),
                    _ => {}
                }
                self.metrics.circuit(class, after);
                if after == CircuitState::Closed {
                    // Requests waiting in gateway-only mode try again.
                    for waiter in close_waiters.drain(..) {
                        let _ = waiter.send(());
                    }
                }
            }
        }
    }

    /// Near the invalid request limit, holds a `Background` request until
    /// its turn, so background work goes at half the global limit's rate.
    ///
    /// Only at [`BrakeLevel::Warning`] and only for `Background` requests
    /// counted against the global limit: every other priority and level
    /// passes at once, so replies to users are never held here. Each
    /// request reserves the next free turn, one
    /// [`background_spacing`](Inner::background_spacing) after the previous
    /// one, and sleeps on the clock until then; a request dropped while it
    /// waits leaves its turn unused. [`admit`](Self::admit) runs after the
    /// wait, so a brake reached meanwhile still stops the request.
    ///
    /// # Errors
    ///
    /// [`HttpError::RateLimited`] when the turn comes later than `max_wait`
    /// from now; no turn is reserved then.
    pub(super) async fn pace_background(
        &self,
        route: &Route,
        priority: Priority,
        max_wait: Duration,
        stats: &mut RateLimitStats,
    ) -> Result<(), HttpError> {
        if priority != Priority::Background || route.kind() != RouteKind::Standard {
            return Ok(());
        }
        let now = self.clock.mono();
        let turn = {
            let mut guard = self.lock();
            if guard.invalid.level(now) != BrakeLevel::Warning {
                return Ok(());
            }
            let turn = guard.background_next.max(now);
            let wait = turn.saturating_duration_since(now);
            if wait > max_wait {
                return Err(HttpError::__rate_limited(route.to_string(), wait));
            }
            guard.background_next = turn + self.background_spacing;
            turn
        };
        if turn > now {
            tracing::debug!(
                wait = ?turn.saturating_duration_since(now),
                "pacing a background request near the invalid request limit"
            );
            self.clock.sleep_until(turn).await;
            stats.waited = stats
                .waited
                .saturating_add(turn.saturating_duration_since(now));
        }
        Ok(())
    }

    /// Why a request must not be sent now, if there is a reason (see
    /// [`admit`](Self::admit)).
    pub(super) fn refusal(&self, route: &Route, priority: Priority) -> Option<HttpError> {
        let now = self.clock.mono();
        let mut guard = self.lock();
        // Near the limit, bulk work stops first; at the brake, everything
        // but interaction responses stops.
        let refused = match guard.invalid.level(now) {
            BrakeLevel::Brake => route.kind() != RouteKind::Interaction,
            BrakeLevel::Warning => priority == Priority::Bulk,
            _ => false,
        };
        if refused {
            return Some(HttpError::InvalidRequestBrake {
                route: route.to_string(),
                count: guard.invalid.count(now),
            });
        }
        if route.kind() != RouteKind::Interaction && now < guard.banned_until {
            return Some(HttpError::CloudflareBan {
                route: route.to_string(),
                retry_after: guard.banned_until - now,
            });
        }
        if let Some(guild) = forbidden_guild(route)
            && let Some(retry_after) = guard
                .forbidden
                .as_mut()
                .and_then(|forbidden| forbidden.paused(guild.get(), now))
        {
            return Some(HttpError::GuildForbidden {
                route: route.to_string(),
                guild_id: guild,
                retry_after,
            });
        }
        (matches!(guard.auth, Auth::Invalid) && route.kind() == RouteKind::Standard).then(|| {
            HttpError::Unauthorized {
                route: route.to_string(),
            }
        })
    }
}

/// The guild the per-guild 403 breaker counts `route` toward: routes whose
/// major parameter is a guild, except interaction responses.
fn forbidden_guild(route: &Route) -> Option<rda_model::id::GuildId> {
    match route.major() {
        Major::Guild(id) if route.kind() != RouteKind::Interaction => {
            rda_model::id::GuildId::new(id)
        }
        _ => None,
    }
}

/// The breakers one attempt passes: one or two.
type Passed = [Option<CircuitClass>; 2];

/// The circuit breakers one attempt passed. Settle it with the attempt's
/// outcome; dropped unsettled (the attempt failed before it was sent, or
/// the caller went away), it gives back any probe it took so that the next
/// request probes instead.
pub(super) struct Ticket<'a> {
    inner: &'a Inner,
    /// The breakers whose half-open probe this attempt is.
    probes: Vec<CircuitClass>,
    /// The breakers passed; `None` when none guard the route, or once
    /// settled.
    passed: Option<Passed>,
}

impl Ticket<'_> {
    /// Records the outcome: `failed` when Discord failed (a `5xx`, or no
    /// response at all).
    pub(super) fn settle(mut self, failed: bool) {
        if let Some(classes) = self.passed.take() {
            self.inner.record_breakers(classes, &self.probes, failed);
        }
        self.probes.clear();
    }
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        if self.probes.is_empty() {
            return;
        }
        let mut guard = self.inner.lock();
        if let Some(breakers) = guard.breakers.as_mut() {
            for class in self.probes.drain(..) {
                breakers.get_mut(class).cancel_probe();
            }
        }
    }
}

/// A request's place in the gateway-only queue; leaving it (also by
/// dropping the request's future) frees the place.
struct Waiting<'a>(&'a Inner);

impl<'a> Waiting<'a> {
    /// Takes a place, or `None` when [`GATEWAY_ONLY_QUEUE`] requests
    /// already wait.
    fn enter(inner: &'a Inner) -> Option<Self> {
        let mut guard = inner.lock();
        if guard.gateway_only_waiting >= GATEWAY_ONLY_QUEUE {
            return None;
        }
        guard.gateway_only_waiting += 1;
        inner
            .metrics
            .gateway_only_queued(guard.gateway_only_waiting);
        Some(Self(inner))
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut guard = self.0.lock();
        guard.gateway_only_waiting = guard.gateway_only_waiting.saturating_sub(1);
        self.0
            .metrics
            .gateway_only_queued(guard.gateway_only_waiting);
    }
}
