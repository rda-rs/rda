//! Circuit breakers: stop sending requests that keep failing on Discord's
//! side, and probe now and then until they work again.
//!
//! When Discord (or the REST proxy) has an outage, every request fails
//! slowly: it waits for a timeout or a `5xx`, and idempotent requests are
//! sent up to three times. Without a breaker a bot keeps all of its work
//! piling up behind those failures. The [`Http`](crate::client::Http)
//! client therefore keeps one breaker per [`CircuitClass`]: five groups of
//! routes, the two API hosts it talks to and Discord's CDN. Each API
//! request passes the breaker of its route group and the breaker of its
//! host; each [download](crate::client::Http::download) passes the CDN's
//! breaker only, so an outage of the CDN never stops API requests and an
//! outage of the API never stops downloads.
//!
//! - **Closed** (normal): requests go out. Each attempt's outcome is counted
//!   over the last 30 seconds. Once at least 20 attempts were counted and at
//!   least half of them failed, the breaker opens.
//! - **Open**: requests fail at once with
//!   [`HttpError::CircuitOpen`](crate::error::HttpError::CircuitOpen) and are
//!   not sent, and failing requests are not retried. After 15 seconds the
//!   breaker turns half-open.
//! - **Half-open**: one request goes out as a probe, the others still fail
//!   at once. If the probe gets an answer that is not a server error, the
//!   breaker closes; if it fails, the breaker opens again for twice as long
//!   as before, at most five minutes.
//!
//! Only failures on Discord's side count: `5xx` responses and requests that
//! could not be exchanged (connection errors, timeouts). Rate limits
//! (`429`) and client errors (`4xx`) are answers from a working API and
//! count as successes, so no amount of them opens a breaker. Interaction
//! callbacks and follow-ups (routes with an interaction token) never pass a
//! breaker: they have a hard deadline, and a response to a user is always
//! worth trying.
//!
//! # Gateway-only mode
//!
//! When the breaker of the host is open, or the breakers of all five route
//! groups are, no bot-token request can go out: the bot is in the
//! *gateway-only* degraded mode
//! ([`Http::rest_unavailable`](crate::client::Http::rest_unavailable)). It
//! still receives events, and the messages it sends in reply to them are
//! worth sending a little late. Requests on these routes, sent with the
//! bot token, therefore wait for the breakers to let them through instead
//! of failing at once:
//!
//! - `POST /channels/{channel_id}/messages` (sending a message),
//! - `PATCH /channels/{channel_id}/messages/{message_id}` (editing one),
//! - `PUT` and `DELETE`
//!   `/channels/{channel_id}/messages/{message_id}/reactions/{emoji_name}/@me`
//!   (adding and removing the bot's own reaction).
//!
//! Such a request waits at most its `max_wait`, and never longer than
//! 30 seconds; at most 1,000 requests of one client wait at a time. It
//! wakes as soon as a breaker closes, and when a breaker's open time is
//! over it may itself go out as the probe (and then returns whatever
//! Discord answered). Past either limit it fails with
//! [`HttpError::CircuitOpen`](crate::error::HttpError::CircuitOpen) like
//! any other refused request. Dropping the request's future stops the wait
//! and frees its place. Every other route keeps failing at once, and a
//! request whose own route group alone is open (the bot is not
//! gateway-only) fails at once too. The waiting requests are reported by
//! the [`REST_GATEWAY_ONLY_QUEUED`](rda_base::metrics::REST_GATEWAY_ONLY_QUEUED)
//! gauge, and those given up by
//! [`REST_GATEWAY_ONLY_DROPPED_TOTAL`](rda_base::metrics::REST_GATEWAY_ONLY_DROPPED_TOTAL).
//!
//! All timing uses the client's [`Clock`](rda_base::time::Clock), so tests
//! drive breakers with a test clock. The state of every breaker is reported
//! by the [`REST_CIRCUIT_STATE`](rda_base::metrics::REST_CIRCUIT_STATE)
//! metric and by [`Http::circuit_state`](crate::client::Http::circuit_state).

use std::fmt;
use std::time::Duration;

use rda_base::time::Mono;

use crate::route::{Route, RouteKind};

/// How far back attempts are counted.
const WINDOW: Duration = Duration::from_secs(30);
/// The window is counted in this many slots, each `WINDOW / SLOTS` long.
const SLOTS: usize = 6;
/// The fewest attempts in the window that can open a breaker.
const MIN_ATTEMPTS: u32 = 20;
/// How long a breaker stays open the first time.
const FIRST_OPEN: Duration = Duration::from_secs(15);
/// The longest a breaker stays open.
const MAX_OPEN: Duration = Duration::from_secs(5 * 60);
/// What requests refused while a probe is in flight are told to wait.
const PROBE_WAIT: Duration = Duration::from_secs(1);

/// A group of requests guarded by one circuit breaker: a group of routes,
/// or the host the requests go to.
///
/// Every request that passes the breakers belongs to one route group and
/// one host. The groups follow what usually fails together when part of
/// Discord's API has an outage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum CircuitClass {
    /// Messages in channels and threads: sending, editing, deleting,
    /// reactions, pins, polls.
    Messages,
    /// A guild's members and bans.
    Members,
    /// The rest of a guild's administration: roles, channels, emojis,
    /// settings, audit log, scheduled events.
    GuildAdmin,
    /// Webhooks, with the bot token or the webhook's own token.
    Webhooks,
    /// Every other route: users, applications and commands, channels
    /// outside a guild, and so on.
    Other,
    /// Discord's API host, for requests sent directly to Discord.
    DiscordHost,
    /// The REST proxy, for requests the client sends through one.
    ProxyHost,
    /// Discord's CDN (`cdn.discordapp.com` and the media proxy
    /// `media.discordapp.net`), for
    /// [`Http::download`](crate::client::Http::download). API requests
    /// never pass it, and downloads pass no other breaker.
    CdnHost,
}

impl CircuitClass {
    /// Every class, route groups first.
    pub const ALL: &'static [Self] = &[
        Self::Messages,
        Self::Members,
        Self::GuildAdmin,
        Self::Webhooks,
        Self::Other,
        Self::DiscordHost,
        Self::ProxyHost,
        Self::CdnHost,
    ];

    /// The five route groups, without the hosts.
    pub const ROUTES: &'static [Self] = &[
        Self::Messages,
        Self::Members,
        Self::GuildAdmin,
        Self::Webhooks,
        Self::Other,
    ];

    /// The route group of `route`; `None` for interaction-token routes,
    /// which no breaker guards.
    ///
    /// ```
    /// use rda_http::circuit::CircuitClass;
    /// use rda_http::route::{Major, Method, Route, RouteKind};
    ///
    /// let route = Route::new(
    ///     Method::Post,
    ///     "/channels/{channel_id}/messages",
    ///     Major::Channel(1),
    ///     RouteKind::Standard,
    ///     "/channels/1/messages".to_owned(),
    /// );
    /// assert_eq!(CircuitClass::of(&route), Some(CircuitClass::Messages));
    /// ```
    pub fn of(route: &Route) -> Option<Self> {
        if route.kind() == RouteKind::Interaction {
            return None;
        }
        let template = route.template();
        let has = |segment: &str| template.split('/').any(|part| part == segment);
        Some(if template.starts_with("/webhooks/") {
            Self::Webhooks
        } else if has("messages") {
            Self::Messages
        } else if template.starts_with("/guilds/") && (has("members") || has("bans")) {
            Self::Members
        } else if template.starts_with("/guilds/") || template == "/guilds" {
            Self::GuildAdmin
        } else {
            Self::Other
        })
    }

    /// The class's name, the value of the `class` label of the
    /// [`REST_CIRCUIT_STATE`](rda_base::metrics::REST_CIRCUIT_STATE) metric:
    /// `messages`, `members`, `guild-admin`, `webhooks`, `other`,
    /// `discord.com`, `proxy` or `cdn`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Messages => "messages",
            Self::Members => "members",
            Self::GuildAdmin => "guild-admin",
            Self::Webhooks => "webhooks",
            Self::Other => "other",
            Self::DiscordHost => "discord.com",
            Self::ProxyHost => "proxy",
            Self::CdnHost => "cdn",
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Messages => 0,
            Self::Members => 1,
            Self::GuildAdmin => 2,
            Self::Webhooks => 3,
            Self::Other => 4,
            Self::DiscordHost => 5,
            Self::ProxyHost => 6,
            Self::CdnHost => 7,
        }
    }
}

impl fmt::Display for CircuitClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The state of one circuit breaker; see the [module docs](self).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CircuitState {
    /// Requests go out normally.
    Closed,
    /// One probe request may go out; the others fail at once.
    HalfOpen,
    /// Requests fail at once without being sent.
    Open,
}

impl CircuitState {
    /// The value of the
    /// [`REST_CIRCUIT_STATE`](rda_base::metrics::REST_CIRCUIT_STATE) gauge:
    /// `0` closed, `1` half-open, `2` open.
    pub const fn gauge(self) -> f64 {
        match self {
            Self::Closed => 0.0,
            Self::HalfOpen => 1.0,
            Self::Open => 2.0,
        }
    }
}

/// The longest a request waits for the breakers in gateway-only mode.
pub(crate) const GATEWAY_ONLY_MAX_WAIT: Duration = Duration::from_secs(30);
/// How many requests of one client may wait in gateway-only mode at once.
pub(crate) const GATEWAY_ONLY_QUEUE: usize = 1000;

/// Whether a request on `route` waits for the breakers in gateway-only
/// mode instead of failing at once: the bot's own message sends, edits and
/// reactions; see the [module docs](self#gateway-only-mode).
pub(crate) fn waits_in_gateway_only(route: &Route) -> bool {
    use crate::route::Method;
    const MESSAGES: &str = "/channels/{channel_id}/messages";
    const MESSAGE: &str = "/channels/{channel_id}/messages/{message_id}";
    const OWN_REACTION: &str =
        "/channels/{channel_id}/messages/{message_id}/reactions/{emoji_name}/@me";
    if route.kind() != RouteKind::Standard {
        return false;
    }
    matches!(
        (route.method(), route.template()),
        (Method::Post, MESSAGES)
            | (Method::Patch, MESSAGE)
            | (Method::Put | Method::Delete, OWN_REACTION)
    )
}

/// What a breaker says about a request that wants to go out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Admit {
    /// Send it.
    Pass,
    /// Send it as the half-open probe; its outcome decides the state.
    Probe,
    /// Do not send it; the breaker may let requests through after this.
    Refuse(Duration),
}

/// Attempts and failures in one slot of the window.
#[derive(Clone, Copy, Debug, Default)]
struct Slot {
    /// Which slot of time (`now / slot length`) the counts belong to.
    epoch: u64,
    attempts: u32,
    failures: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Closed,
    Open {
        until: Mono,
    },
    /// `probing`: whether the probe is in flight.
    HalfOpen {
        probing: bool,
    },
}

/// One circuit breaker, without I/O: the caller passes the time.
#[derive(Clone, Debug)]
pub(crate) struct Breaker {
    phase: Phase,
    slots: [Slot; SLOTS],
    /// How long the breaker stays open the next time it opens from a
    /// failed probe.
    next_open: Duration,
}

impl Default for Breaker {
    fn default() -> Self {
        Self {
            phase: Phase::Closed,
            slots: [Slot::default(); SLOTS],
            next_open: FIRST_OPEN,
        }
    }
}

impl Breaker {
    /// The state at `now`. An open breaker whose time is up reads as
    /// half-open, though it turns half-open only with the next request.
    pub(crate) fn state(&self, now: Mono) -> CircuitState {
        match self.phase {
            Phase::Closed => CircuitState::Closed,
            Phase::Open { until } if now < until => CircuitState::Open,
            Phase::Open { .. } | Phase::HalfOpen { .. } => CircuitState::HalfOpen,
        }
    }

    /// Whether a request may go out at `now`.
    pub(crate) fn admit(&mut self, now: Mono) -> Admit {
        match self.phase {
            Phase::Closed => Admit::Pass,
            Phase::Open { until } if now < until => {
                Admit::Refuse(until.saturating_duration_since(now))
            }
            Phase::Open { .. } | Phase::HalfOpen { probing: false } => {
                self.phase = Phase::HalfOpen { probing: true };
                Admit::Probe
            }
            Phase::HalfOpen { probing: true } => Admit::Refuse(PROBE_WAIT),
        }
    }

    /// A probe admitted by [`admit`](Self::admit) was never sent, or its
    /// outcome is unknown: the next request becomes the probe instead.
    pub(crate) fn cancel_probe(&mut self) {
        if self.phase == (Phase::HalfOpen { probing: true }) {
            self.phase = Phase::HalfOpen { probing: false };
        }
    }

    /// Records the outcome of an attempt sent at `now`; `probe` when it was
    /// admitted as the probe.
    pub(crate) fn record(&mut self, now: Mono, failed: bool, probe: bool) {
        match self.phase {
            Phase::HalfOpen { .. } if probe => {
                if failed {
                    self.phase = Phase::Open {
                        until: now.saturating_add(self.next_open),
                    };
                    self.next_open = self.next_open.saturating_mul(2).min(MAX_OPEN);
                } else {
                    *self = Self::default();
                }
            }
            Phase::Closed => {
                let slot = self.slot(now);
                slot.attempts += 1;
                slot.failures += u32::from(failed);
                let (attempts, failures) = self.counts(now);
                if failed && attempts >= MIN_ATTEMPTS && failures * 2 >= attempts {
                    self.phase = Phase::Open {
                        until: now.saturating_add(FIRST_OPEN),
                    };
                    // A failed first probe doubles the first wait.
                    self.next_open = FIRST_OPEN.saturating_mul(2);
                }
            }
            // Outcomes of requests sent before the breaker opened say
            // nothing about whether it may close.
            Phase::Open { .. } | Phase::HalfOpen { .. } => {}
        }
    }

    /// The slot for `now`, emptied first if it holds an older epoch.
    fn slot(&mut self, now: Mono) -> &mut Slot {
        let epoch = epoch(now);
        let slot = &mut self.slots[slot_index(epoch)];
        if slot.epoch != epoch {
            *slot = Slot {
                epoch,
                ..Slot::default()
            };
        }
        slot
    }

    /// Attempts and failures in the window ending at `now`.
    fn counts(&self, now: Mono) -> (u32, u32) {
        let current = epoch(now);
        self.slots
            .iter()
            .filter(|slot| current.saturating_sub(slot.epoch) < SLOTS as u64)
            .fold((0, 0), |(attempts, failures), slot| {
                (attempts + slot.attempts, failures + slot.failures)
            })
    }
}

fn slot_length() -> u64 {
    // 5 s in nanoseconds; never zero.
    (WINDOW.as_nanos() / SLOTS as u128) as u64
}

fn epoch(now: Mono) -> u64 {
    now.as_nanos() / slot_length()
}

fn slot_index(epoch: u64) -> usize {
    (epoch % SLOTS as u64) as usize
}

/// The breakers of one client, one per [`CircuitClass`].
#[derive(Debug, Default)]
pub(crate) struct Breakers([Breaker; CircuitClass::ALL.len()]);

impl Breakers {
    pub(crate) fn get(&self, class: CircuitClass) -> &Breaker {
        &self.0[class.index()]
    }

    pub(crate) fn get_mut(&mut self, class: CircuitClass) -> &mut Breaker {
        &mut self.0[class.index()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::route::{Major, Method};

    fn at(seconds: u64) -> Mono {
        Mono::from_nanos(seconds * 1_000_000_000)
    }

    fn route(template: &'static str, kind: RouteKind) -> Route {
        Route::new(
            Method::Get,
            template,
            Major::None,
            kind,
            template.to_owned(),
        )
    }

    #[test]
    fn routes_fall_into_their_groups() {
        let class = |template, kind| CircuitClass::of(&route(template, kind));
        let standard = RouteKind::Standard;
        assert_eq!(
            class("/channels/{channel_id}/messages/{message_id}", standard),
            Some(CircuitClass::Messages)
        );
        assert_eq!(
            class("/guilds/{guild_id}/members/{user_id}", standard),
            Some(CircuitClass::Members)
        );
        assert_eq!(
            class("/guilds/{guild_id}/bans/{user_id}", standard),
            Some(CircuitClass::Members)
        );
        assert_eq!(
            class("/guilds/{guild_id}/roles", standard),
            Some(CircuitClass::GuildAdmin)
        );
        assert_eq!(
            class("/webhooks/{webhook_id}/{webhook_token}", RouteKind::Webhook),
            Some(CircuitClass::Webhooks)
        );
        assert_eq!(
            class(
                "/webhooks/{webhook_id}/{webhook_token}/messages/{message_id}",
                standard
            ),
            Some(CircuitClass::Webhooks),
            "a webhook's messages are webhook traffic"
        );
        assert_eq!(class("/users/@me", standard), Some(CircuitClass::Other));
        assert_eq!(
            class(
                "/interactions/{interaction_id}/{interaction_token}/callback",
                RouteKind::Interaction
            ),
            None
        );
        let names: Vec<_> = CircuitClass::ALL
            .iter()
            .map(|class| class.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "messages",
                "members",
                "guild-admin",
                "webhooks",
                "other",
                "discord.com",
                "proxy",
                "cdn"
            ]
        );
    }

    #[test]
    fn only_the_bots_message_sends_wait_in_gateway_only_mode() {
        let waits = |method, template: &'static str, kind| {
            waits_in_gateway_only(&Route::new(
                method,
                template,
                Major::None,
                kind,
                template.to_owned(),
            ))
        };
        let standard = RouteKind::Standard;
        let messages = "/channels/{channel_id}/messages";
        let message = "/channels/{channel_id}/messages/{message_id}";
        let reaction = "/channels/{channel_id}/messages/{message_id}/reactions/{emoji_name}/@me";
        assert!(waits(Method::Post, messages, standard));
        assert!(waits(Method::Patch, message, standard));
        assert!(waits(Method::Put, reaction, standard));
        assert!(waits(Method::Delete, reaction, standard));
        assert!(!waits(Method::Get, messages, standard));
        assert!(!waits(Method::Delete, message, standard));
        assert!(!waits(Method::Get, "/users/@me", standard));
        assert!(!waits(Method::Post, messages, RouteKind::OAuth));
        assert!(!waits(
            Method::Post,
            "/webhooks/{webhook_id}/{webhook_token}",
            RouteKind::Webhook
        ));
    }

    #[test]
    fn half_failing_over_twenty_attempts_opens_the_breaker() {
        let mut breaker = Breaker::default();
        for _ in 0..10 {
            breaker.record(at(1), false, false);
        }
        for _ in 0..9 {
            breaker.record(at(2), true, false);
        }
        assert_eq!(breaker.state(at(2)), CircuitState::Closed, "19 attempts");
        breaker.record(at(3), true, false);
        assert_eq!(breaker.state(at(3)), CircuitState::Open);
        assert_eq!(breaker.admit(at(4)), Admit::Refuse(Duration::from_secs(14)));
    }

    #[test]
    fn successes_and_old_failures_keep_it_closed() {
        let mut breaker = Breaker::default();
        for _ in 0..30 {
            breaker.record(at(1), true, false);
            breaker.record(at(1), false, false);
            breaker.record(at(1), false, false);
        }
        assert_eq!(breaker.state(at(1)), CircuitState::Closed, "a third failed");

        // Failures older than the window are forgotten.
        let mut breaker = Breaker::default();
        for _ in 0..15 {
            breaker.record(at(0), true, false);
        }
        for _ in 0..15 {
            breaker.record(at(40), false, false);
        }
        breaker.record(at(41), true, false);
        assert_eq!(breaker.state(at(41)), CircuitState::Closed);
    }

    #[test]
    fn probes_close_it_or_double_the_wait_up_to_five_minutes() {
        let mut breaker = Breaker::default();
        for _ in 0..20 {
            breaker.record(at(0), true, false);
        }
        assert_eq!(breaker.admit(at(14)), Admit::Refuse(Duration::from_secs(1)));
        assert_eq!(breaker.state(at(15)), CircuitState::HalfOpen);
        assert_eq!(breaker.admit(at(15)), Admit::Probe);
        assert_eq!(
            breaker.admit(at(15)),
            Admit::Refuse(PROBE_WAIT),
            "one probe"
        );
        // A late outcome of a request sent before it opened changes nothing.
        breaker.record(at(15), false, false);
        assert_eq!(breaker.state(at(15)), CircuitState::HalfOpen);

        // Failed probes: 30 s, 60 s, ... at most 5 minutes.
        let mut now = 15;
        for wait in [30, 60, 120, 240, 300, 300] {
            breaker.record(at(now), true, true);
            assert_eq!(
                breaker.admit(at(now)),
                Admit::Refuse(Duration::from_secs(wait))
            );
            now += wait;
            assert_eq!(breaker.admit(at(now)), Admit::Probe);
        }

        // A dropped probe lets the next request probe.
        breaker.cancel_probe();
        assert_eq!(breaker.admit(at(now)), Admit::Probe);
        breaker.record(at(now), false, true);
        assert_eq!(breaker.state(at(now)), CircuitState::Closed);
        assert_eq!(breaker.admit(at(now)), Admit::Pass);

        // Closing forgot the old failures and the doubled wait.
        for _ in 0..20 {
            breaker.record(at(now), true, false);
        }
        assert_eq!(
            breaker.admit(at(now)),
            Admit::Refuse(FIRST_OPEN),
            "back to the first wait"
        );
    }
}
