//! The reconnect governor: how long to wait before reconnecting, when to
//! stop resuming and identify instead, and when to pause.
//!
//! Not part of the public API: the other crates of RDA use it, and it may
//! change in any release.
//!
//! Reconnecting spends scarce resources: every new session uses one of the
//! bot's daily session starts, and failing requests count toward Discord's
//! invalid request limit. The governor makes sure no failure loop spends them
//! without bound.
//!
//! # Escalation
//!
//! The same failure three times within ten minutes stops resuming: the
//! next attempts identify. Five times (or three times for a close code RDA
//! does not know) uses the *reconnect budget* up: the shard stays offline
//! for [`BUDGET_EXHAUSTED_BACKOFF`] (30 minutes), then starts over with a
//! new session and a fresh window ([`Plan::budget_exhausted`]). The shard
//! never stops for good because of a repeating failure; only close codes
//! that no retry can fix (an invalid token, disallowed intents, ...) do
//! that. Every IDENTIFY still waits for the identify queue and takes a
//! start from the session start gate (when the shard has one), so not even
//! the 30-minute cycle can spend the daily session starts quickly.
//!
//! A message too large for the WebSocket layer ([`Failure::Oversized`])
//! identifies at once, since a resume would only replay it; the third one
//! within ten minutes uses the budget up.
//!
//! An op 7 (Reconnect) is routine and reconnects at once. Only when Discord
//! sends another one within ten seconds of the reconnect it caused, again
//! and again, does the wait grow: 1 second, doubling up to a minute.

use std::collections::VecDeque;
use std::time::Duration;

use rda_base::time::Mono;

use super::close::{self, CloseAction};

/// The first backoff step; it doubles per consecutive failure.
const BASE_BACKOFF: Duration = Duration::from_secs(1);
/// The longest ordinary backoff.
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// How long a connection must stay up for the failure count to reset.
const STABLE_AFTER: Duration = Duration::from_secs(60);
/// The window in which repeats of one failure are counted.
const REPEAT_WINDOW: Duration = Duration::from_secs(10 * 60);
/// The least wait after a TLS failure or a Cloudflare ban.
const LONG_BACKOFF: Duration = Duration::from_secs(5 * 60);
/// An op 7 (Reconnect) this soon after the reconnect that followed the
/// previous one counts as a repeat and is backed off.
const RECONNECT_REPEAT_WINDOW: Duration = Duration::from_secs(10);
/// How long a shard stays offline once the same failure used its reconnect
/// budget up, before it starts over with a new session.
pub const BUDGET_EXHAUSTED_BACKOFF: Duration = Duration::from_secs(30 * 60);

/// Why a connection ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Failure {
    /// Discord closed the connection with this code, or it dropped without a
    /// close frame (`None`).
    Closed(Option<u16>),
    /// Discord sent INVALID_SESSION (opcode 9); `resumable` is its `d`.
    #[non_exhaustive]
    InvalidSession {
        /// Whether the session can be resumed.
        resumable: bool,
    },
    /// Discord asked to reconnect (opcode 7).
    Reconnect,
    /// The connection could not be established (DNS, TCP, a non-101 upgrade
    /// response).
    Connect,
    /// The connection stood and the shard identified, but Discord did not
    /// send READY in time. Unlike [`Connect`](Self::Connect), each of these
    /// may have used a session start, so they count towards the pause that
    /// keeps an outage from spending the day's session starts.
    Unready,
    /// The TLS handshake failed: possibly an intercepting proxy or a wrong
    /// system clock. Never downgraded, retried only slowly (every five
    /// minutes); like [`Connect`](Self::Connect) it spends no session start,
    /// so it neither costs the session nor pauses the shard.
    Tls,
    /// Cloudflare refused the connection (a ban).
    CloudflareBan,
    /// No frame arrived for a heartbeat interval, or a write timed out.
    Zombie,
    /// The compressed stream was corrupt, or a control payload was invalid.
    Decompress,
    /// The event consumer fell behind; the connection is replaced with a
    /// resume so Discord replays the missed events.
    Backpressure,
    /// The machine was suspended (the wall clock jumped forward by ten
    /// seconds or more, or a heartbeat was late by a whole interval): the
    /// connection is probably dead without having
    /// noticed, so it is replaced with a resume at once instead of waiting
    /// for a missed heartbeat.
    ClockJumped,
    /// The bot asked for the reconnect through a
    /// [`ShardHandle`](super::control::ShardHandle); `resume` says whether
    /// the session was kept (closed with 4000) or ended (closed with 1000).
    #[non_exhaustive]
    Requested {
        /// Whether to resume the session.
        resume: bool,
    },
    /// A message was larger than the WebSocket layer accepts (see
    /// [`ShardOptions::max_message`](super::task::ShardOptions::max_message)),
    /// so the connection had to end without reading it. Its sequence number
    /// is unknown, and a resume would make Discord replay the same message:
    /// the shard starts a new session instead.
    Oversized,
    /// The code that serves the connection panicked: a bug in RDA, or in
    /// the bot's own code that runs there (a
    /// [`FrameTap`](super::task::FrameTap), a
    /// [`FrameFilter`](super::overlap::FrameFilter) or a metrics sink). The
    /// session is resumed on a new connection, and Discord sends the event
    /// that was being handed on again; when that event panics a second time,
    /// it is left out. A shard that goes on panicking starts a new session
    /// and in the end pauses.
    Panicked,
}

impl Failure {
    /// The failure to act on when the connection ended with this one before
    /// the shard sent IDENTIFY or RESUME. In an outage a load balancer often
    /// still accepts the socket and drops it before HELLO; that spends as
    /// little as a connection that never stood, so it counts as
    /// [`Connect`](Self::Connect). Close codes that end the session or stop
    /// the shard, and codes nobody knows, keep their meaning.
    pub(crate) fn before_identify(self) -> Self {
        match self {
            Self::Closed(code) if close::action_for(code, true) != Some(CloseAction::Resume) => {
                self
            }
            Self::Closed(_) | Self::Unready | Self::Zombie | Self::Decompress => Self::Connect,
            _ => self,
        }
    }
}

/// What to do next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Plan {
    /// Resume, identify, or stop.
    pub action: CloseAction,
    /// How long to wait before reconnecting.
    pub delay: Duration,
    /// Whether this failure used the reconnect budget up: the same failure
    /// kept repeating. The action is then
    /// [`Identify`](CloseAction::Identify), the delay
    /// [`BUDGET_EXHAUSTED_BACKOFF`], and the governor has forgotten the
    /// failures, so the attempts after the wait escalate from the start.
    /// The shard task raises an alert (an error log, the
    /// `rda_gateway_reconnect_budget_exhausted_total` metric and a
    /// [`ShardEvent::ReconnectBudgetExhausted`](super::task::ShardEvent::ReconnectBudgetExhausted)).
    pub budget_exhausted: bool,
}

impl Plan {
    const fn new(action: CloseAction, delay: Duration) -> Self {
        Self {
            action,
            delay,
            budget_exhausted: false,
        }
    }
}

/// The reconnect governor of one shard.
#[derive(Clone, Debug, Default)]
pub struct Governor {
    /// Consecutive failures since the last stable connection.
    consecutive: u32,
    /// When the current connection became READY or RESUMED.
    up_since: Option<Mono>,
    /// Recent failures, for counting repeats.
    recent: VecDeque<(Failure, Mono)>,
    /// When the shard reconnects (or reconnected) after the last op 7.
    reconnect_at: Option<Mono>,
    /// Op 7s in a row that each came soon after the previous reconnect.
    reconnect_repeats: u32,
}

impl Governor {
    /// A governor with no history.
    pub fn new() -> Self {
        Self::default()
    }

    /// Records that the connection reached READY or RESUMED at `now`.
    pub fn on_up(&mut self, now: Mono) {
        self.up_since = Some(now);
    }

    /// Decides what follows `failure` at `now`. `has_session` says whether
    /// a session to resume exists; `jitter` in `[0, 1)` randomizes the wait
    /// (pass a random value).
    ///
    /// The action is [`Fatal`](CloseAction::Fatal) only for a close code no
    /// retry can fix (see [`close::action_for`]). A failure that keeps
    /// repeating ends in a long pause instead (see
    /// [`Plan::budget_exhausted`]).
    pub fn on_failure(
        &mut self,
        failure: Failure,
        has_session: bool,
        now: Mono,
        jitter: f64,
    ) -> Plan {
        if let Some(up) = self.up_since.take()
            && now.saturating_duration_since(up) >= STABLE_AFTER
        {
            self.consecutive = 0;
            self.recent.clear();
        }
        let jitter = if jitter.is_finite() {
            jitter.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let resume_or_identify = if has_session {
            CloseAction::Resume
        } else {
            CloseAction::Identify
        };

        // Discord asking to reconnect is routine: no backoff, no escalation,
        // unless it keeps asking right after each reconnect; a short backoff
        // then keeps the shard out of a tight reconnect loop.
        if failure == Failure::Reconnect {
            let repeat = self
                .reconnect_at
                .is_some_and(|at| now.saturating_duration_since(at) < RECONNECT_REPEAT_WINDOW);
            self.reconnect_repeats = if repeat {
                self.reconnect_repeats.saturating_add(1)
            } else {
                0
            };
            let delay = match self.reconnect_repeats {
                0 => Duration::ZERO,
                n => BASE_BACKOFF
                    .saturating_mul(1 << (n - 1).min(16))
                    .min(MAX_BACKOFF),
            };
            self.reconnect_at = Some(now + delay);
            return Plan::new(resume_or_identify, delay);
        }
        // Backpressure waits for the budget to drain instead (the shard task
        // does that), and is never escalated: a slow consumer is not a
        // reason to stop the shard.
        // A clock jump is not the connection's fault either.
        if matches!(failure, Failure::Backpressure | Failure::ClockJumped) {
            return Plan::new(resume_or_identify, Duration::ZERO);
        }
        // A reconnect the bot asked for is not a failure either.
        if let Failure::Requested { resume } = failure {
            let action = if resume {
                resume_or_identify
            } else {
                CloseAction::Identify
            };
            return Plan::new(action, Duration::ZERO);
        }

        // A resume would replay the message that was too large, so this
        // identifies at once. A new session sends the guilds again, and the
        // same message may well come back (a guild too large for the
        // limit): the third time within the window uses the budget up, so
        // at most two session starts go to it per pause.
        if failure == Failure::Oversized {
            self.recent
                .retain(|(_, at)| now.saturating_duration_since(*at) < REPEAT_WINDOW);
            self.recent.push_back((failure, now));
            let repeats = self.recent.iter().filter(|(f, _)| *f == failure).count();
            self.consecutive = self.consecutive.saturating_add(1);
            return match repeats {
                1 | 2 => Plan::new(CloseAction::Identify, self.backoff(jitter)),
                _ => self.exhausted(),
            };
        }

        // A connection that could not be established spends nothing scarce:
        // it never got to an IDENTIFY, which uses a session start.
        // Escalating would throw a session away (losing its events and
        // making every shard identify at once when Discord is back) and,
        // after a few attempts, pause the shard: a bot started while the
        // network is down would stay offline for half an hour after it is
        // back. Keep backing off instead.
        if failure == Failure::Connect {
            self.consecutive = self.consecutive.saturating_add(1);
            return Plan::new(resume_or_identify, self.backoff(jitter));
        }
        // The same for a failed TLS handshake, only slower: a captive portal
        // or a wrong system clock does not go away in seconds.
        if failure == Failure::Tls {
            self.consecutive = self.consecutive.saturating_add(1);
            let delay = self.backoff(jitter).max(LONG_BACKOFF);
            return Plan::new(resume_or_identify, delay);
        }

        self.recent
            .retain(|(_, at)| now.saturating_duration_since(*at) < REPEAT_WINDOW);
        self.recent.push_back((failure, now));
        let repeats = self.recent.iter().filter(|(f, _)| *f == failure).count();
        self.consecutive = self.consecutive.saturating_add(1);

        let base = match failure {
            Failure::Closed(code) => match close::action_for(code, has_session) {
                Some(action) => action,
                // An unknown code: resume once, identify once, then pause.
                None => {
                    let delay = self.backoff(jitter);
                    return match repeats {
                        1 => Plan::new(resume_or_identify, delay),
                        2 => Plan::new(CloseAction::Identify, delay),
                        _ => self.exhausted(),
                    };
                }
            },
            Failure::InvalidSession { resumable: true } => resume_or_identify,
            Failure::InvalidSession { resumable: false } => {
                // discord: discord-api-docs developers/events/gateway.mdx,
                // "Resuming": on Invalid Session with `d: false`, disconnect
                // and identify on a new connection. The docs name no wait
                // (older versions asked for a random 1-5 seconds); the
                // random 1-5 seconds stay, so shards whose sessions ended
                // together do not identify at the same moment.
                let delay = Duration::from_secs(1) + Duration::from_secs(4).mul_f64(jitter);
                return self.escalated(CloseAction::Identify, repeats, delay);
            }
            Failure::CloudflareBan => {
                let delay = self.backoff(jitter).max(LONG_BACKOFF);
                return self.escalated(resume_or_identify, repeats, delay);
            }
            Failure::Connect
            | Failure::Tls
            | Failure::Unready
            | Failure::Zombie
            | Failure::Decompress
            | Failure::Backpressure
            | Failure::ClockJumped
            | Failure::Reconnect
            | Failure::Requested { .. }
            | Failure::Oversized
            | Failure::Panicked => resume_or_identify,
        };
        if let CloseAction::Fatal(_) = base {
            return Plan::new(base, Duration::ZERO);
        }
        let delay = self.backoff(jitter);
        self.escalated(base, repeats, delay)
    }

    /// Applies escalation for the `repeats`-th occurrence of one failure in
    /// the window: twice as given, then identify, then pause.
    fn escalated(&mut self, base: CloseAction, repeats: usize, delay: Duration) -> Plan {
        match repeats {
            0..=2 => Plan::new(base, delay),
            3 | 4 => Plan::new(CloseAction::Identify, delay),
            _ => self.exhausted(),
        }
    }

    /// The reconnect budget ran out: forget the failures, so the attempts
    /// after the pause escalate from the start, and identify after
    /// [`BUDGET_EXHAUSTED_BACKOFF`] (whatever session there was is not
    /// worth keeping after half an hour of failures).
    fn exhausted(&mut self) -> Plan {
        self.consecutive = 0;
        self.recent.clear();
        Plan {
            action: CloseAction::Identify,
            delay: BUDGET_EXHAUSTED_BACKOFF,
            budget_exhausted: true,
        }
    }

    /// Full-jitter exponential backoff for the current failure streak.
    fn backoff(&self, jitter: f64) -> Duration {
        let exponent = self.consecutive.saturating_sub(1).min(16);
        let cap = BASE_BACKOFF.saturating_mul(1 << exponent).min(MAX_BACKOFF);
        cap.mul_f64(jitter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shard::close::FatalReason;

    fn at(secs: u64) -> Mono {
        Mono::from_nanos(secs * 1_000_000_000)
    }

    #[test]
    fn backoff_doubles_up_to_a_minute_and_resets_after_a_stable_connection() {
        let mut governor = Governor::new();
        let delays: Vec<_> = (0..8)
            .map(|i| {
                governor
                    .on_failure(Failure::Connect, true, at(i * 1000), 1.0)
                    .delay
            })
            .collect();
        let secs: Vec<u64> = delays.iter().map(Duration::as_secs).collect();
        assert_eq!(secs, [1, 2, 4, 8, 16, 32, 60, 60]);
        governor.on_up(at(10_000));
        let plan = governor.on_failure(Failure::Connect, true, at(10_060), 1.0);
        assert_eq!(plan.delay, Duration::from_secs(1));
    }

    /// The action of each plan, and whether it used the budget up.
    fn outcome(plan: Plan) -> (CloseAction, bool) {
        (plan.action, plan.budget_exhausted)
    }

    #[test]
    fn repeated_failures_escalate_from_resume_to_identify_to_a_long_pause() {
        let mut governor = Governor::new();
        let plans: Vec<_> = (0..5)
            .map(|i| governor.on_failure(Failure::Zombie, true, at(i * 10), 0.0))
            .collect();
        assert_eq!(
            plans.iter().copied().map(outcome).collect::<Vec<_>>(),
            [
                (CloseAction::Resume, false),
                (CloseAction::Resume, false),
                (CloseAction::Identify, false),
                (CloseAction::Identify, false),
                (CloseAction::Identify, true),
            ]
        );
        assert_eq!(plans[4].delay, BUDGET_EXHAUSTED_BACKOFF);
        assert_eq!(BUDGET_EXHAUSTED_BACKOFF, Duration::from_secs(30 * 60));
    }

    #[test]
    fn after_the_pause_escalation_starts_over() {
        let mut governor = Governor::new();
        let mut now = 0;
        for _ in 0..4 {
            governor.on_failure(Failure::Zombie, true, at(now), 0.0);
            now += 10;
        }
        let pause = governor.on_failure(Failure::Zombie, true, at(now), 0.0);
        assert!(pause.budget_exhausted);
        // The shard waited and identified; the new session fails again.
        // The window is fresh: the next attempts resume first, and the
        // budget runs out only after five more failures, never in a tight
        // loop.
        now += pause.delay.as_secs();
        let plans: Vec<_> = (0..5)
            .map(|i| governor.on_failure(Failure::Zombie, true, at(now + i * 10), 0.0))
            .collect();
        assert_eq!(
            plans.iter().copied().map(outcome).collect::<Vec<_>>(),
            [
                (CloseAction::Resume, false),
                (CloseAction::Resume, false),
                (CloseAction::Identify, false),
                (CloseAction::Identify, false),
                (CloseAction::Identify, true),
            ]
        );
        // A first failure after the pause backs off from the first step.
        let mut fresh = Governor::new();
        for i in 0..5 {
            fresh.on_failure(Failure::Decompress, false, at(i), 1.0);
        }
        let first = fresh.on_failure(Failure::Decompress, false, at(1900), 1.0);
        assert_eq!(first.delay, BASE_BACKOFF);
        assert!(!first.budget_exhausted);
    }

    #[test]
    fn an_oversized_message_identifies_twice_then_uses_the_budget_up() {
        let mut governor = Governor::new();
        let plans: Vec<_> = (0..3)
            .map(|i| governor.on_failure(Failure::Oversized, true, at(i * 60), 0.0))
            .collect();
        assert_eq!(
            plans
                .iter()
                .map(|plan| (plan.action, plan.budget_exhausted))
                .collect::<Vec<_>>(),
            [
                (CloseAction::Identify, false),
                (CloseAction::Identify, false),
                (CloseAction::Identify, true),
            ],
            "never a resume, and at most two new sessions before the pause"
        );
        assert_eq!(plans[2].delay, BUDGET_EXHAUSTED_BACKOFF);
        // Far apart, each one is a first occurrence again.
        let later = governor.on_failure(Failure::Oversized, true, at(5000), 0.0);
        assert_eq!(later.action, CloseAction::Identify);
        assert!(!later.budget_exhausted);
    }

    #[test]
    fn an_outage_keeps_the_session_and_never_stops_the_shard() {
        let mut governor = Governor::new();
        // The connection drops, then Discord stays unreachable for 30
        // minutes; the shard retries at the capped backoff all along.
        let drop = governor.on_failure(Failure::Closed(None), true, at(0), 1.0);
        assert_eq!(drop.action, CloseAction::Resume);
        let mut now = drop.delay.as_secs();
        while now < 30 * 60 {
            let plan = governor.on_failure(Failure::Connect, true, at(now), 1.0);
            assert_eq!(plan.action, CloseAction::Resume, "at {now} s");
            assert!(plan.delay <= MAX_BACKOFF);
            now += plan.delay.as_secs().max(1);
        }
        // A captive portal: retried slowly, without costing anything.
        for i in 0..20 {
            let plan = governor.on_failure(Failure::Tls, true, at(now + i * 300), 1.0);
            assert_eq!(plan.action, CloseAction::Resume);
            assert!(!plan.budget_exhausted);
            assert_eq!(plan.delay, LONG_BACKOFF);
        }
        // The same for a bot that starts while the network is down: no
        // session start is spent before a connection stands.
        let mut fresh = Governor::new();
        for i in 0..20 {
            let plan = fresh.on_failure(Failure::Connect, false, at(i), 1.0);
            assert_eq!(plan.action, CloseAction::Identify);
            assert!(!plan.budget_exhausted && plan.delay <= MAX_BACKOFF);
        }
    }

    #[test]
    fn identifying_without_a_ready_pauses_instead_of_spending_the_session_starts() {
        let mut governor = Governor::new();
        // Discord accepts every IDENTIFY and never answers, for a day.
        let (mut now, mut identified) = (0, 0);
        while now < 24 * 60 * 60 {
            let plan = governor.on_failure(Failure::Unready, false, at(now), 1.0);
            assert_eq!(plan.action, CloseAction::Identify);
            identified += 1;
            now += 15 + plan.delay.as_secs();
        }
        // discord: developers/events/gateway.mdx, "Session Start Limit": a
        // bot has 1000 a day at first.
        assert!(identified < 400, "{identified} session starts in a day");
    }

    #[test]
    fn op_7_right_after_each_reconnect_is_backed_off() {
        let mut governor = Governor::new();
        let ms = |millis: u64| Mono::from_nanos(millis * 1_000_000);
        // A single op 7, and another long after it, go at once.
        assert_eq!(
            governor.on_failure(Failure::Reconnect, true, ms(0), 0.5),
            Plan::new(CloseAction::Resume, Duration::ZERO)
        );
        let mut now = 60_000;
        assert_eq!(
            governor
                .on_failure(Failure::Reconnect, true, ms(now), 0.5)
                .delay,
            Duration::ZERO
        );
        // Discord keeps sending op 7 half a second after each reconnect.
        let mut delays = Vec::new();
        for _ in 0..8 {
            now += 500;
            let plan = governor.on_failure(Failure::Reconnect, true, ms(now), 0.5);
            assert_eq!(plan.action, CloseAction::Resume);
            assert!(!plan.budget_exhausted);
            delays.push(plan.delay.as_secs());
            now += u64::try_from(plan.delay.as_millis()).unwrap();
        }
        assert_eq!(delays, [1, 2, 4, 8, 16, 32, 60, 60]);
        // Once the connection holds for a while, op 7 is routine again.
        now += 30_000;
        assert_eq!(
            governor
                .on_failure(Failure::Reconnect, true, ms(now), 0.5)
                .delay,
            Duration::ZERO
        );
    }

    #[test]
    fn repeats_outside_ten_minutes_do_not_count() {
        let mut governor = Governor::new();
        for i in 0..6 {
            let plan = governor.on_failure(Failure::Zombie, true, at(i * 601), 0.0);
            assert_eq!(plan.action, CloseAction::Resume);
        }
    }

    #[test]
    fn unknown_codes_are_retried_twice_before_the_long_pause() {
        let mut governor = Governor::new();
        let plans: Vec<_> = (0..3)
            .map(|i| governor.on_failure(Failure::Closed(Some(4999)), true, at(i), 0.0))
            .collect();
        assert_eq!(
            plans.iter().copied().map(outcome).collect::<Vec<_>>(),
            [
                (CloseAction::Resume, false),
                (CloseAction::Identify, false),
                (CloseAction::Identify, true)
            ]
        );
        assert_eq!(plans[2].delay, BUDGET_EXHAUSTED_BACKOFF);
    }

    #[test]
    fn codes_no_retry_can_fix_still_stop_the_shard() {
        for (code, reason) in [
            (4004, FatalReason::TokenInvalid),
            (4010, FatalReason::InvalidShard),
            (4011, FatalReason::ShardingRequired),
            (4012, FatalReason::InvalidApiVersion),
            (4013, FatalReason::InvalidIntents),
            (4014, FatalReason::DisallowedIntents),
        ] {
            let mut governor = Governor::new();
            let plan = governor.on_failure(Failure::Closed(Some(code)), true, at(0), 0.5);
            assert_eq!(
                (plan.action, plan.delay, plan.budget_exhausted),
                (CloseAction::Fatal(reason), Duration::ZERO, false),
                "{code}"
            );
        }
    }

    #[test]
    fn an_end_before_identify_counts_as_a_failed_connection() {
        for failure in [
            Failure::Closed(None),
            Failure::Closed(Some(1001)),
            Failure::Unready,
            Failure::Zombie,
            Failure::Decompress,
        ] {
            assert_eq!(failure.before_identify(), Failure::Connect, "{failure:?}");
        }
        for failure in [
            Failure::Closed(Some(4004)),
            Failure::Closed(Some(4009)),
            Failure::Closed(Some(4999)),
            Failure::Tls,
            Failure::CloudflareBan,
            Failure::Requested { resume: true },
        ] {
            assert_eq!(failure.before_identify(), failure);
        }
    }

    #[test]
    fn a_connection_that_keeps_panicking_gets_a_new_session_then_a_pause() {
        let mut governor = Governor::new();
        let plans: Vec<_> = (0..5)
            .map(|i| governor.on_failure(Failure::Panicked, true, at(i), 0.5))
            .collect();
        let actions: Vec<_> = plans.iter().map(|plan| plan.action).collect();
        assert_eq!(
            actions,
            [
                CloseAction::Resume,
                CloseAction::Resume,
                CloseAction::Identify,
                CloseAction::Identify,
                CloseAction::Identify,
            ]
        );
        assert!(plans[0].delay > Duration::ZERO);
        assert!(plans[4].budget_exhausted);
        // Also before IDENTIFY: it is no network problem that will pass.
        assert_eq!(Failure::Panicked.before_identify(), Failure::Panicked);
    }

    #[test]
    fn special_waits() {
        let mut governor = Governor::new();
        let invalid = governor.on_failure(
            Failure::InvalidSession { resumable: false },
            true,
            at(0),
            0.5,
        );
        assert_eq!(invalid.action, CloseAction::Identify);
        assert_eq!(invalid.delay, Duration::from_secs(3));
        let tls = governor.on_failure(Failure::Tls, true, at(1), 0.0);
        assert_eq!(tls.delay, LONG_BACKOFF);
        let jumped = governor.on_failure(Failure::ClockJumped, true, at(1), 0.9);
        assert_eq!(
            (jumped.action, jumped.delay),
            (CloseAction::Resume, Duration::ZERO)
        );
        let reconnect = governor.on_failure(Failure::Reconnect, true, at(2), 0.9);
        assert_eq!(reconnect, Plan::new(CloseAction::Resume, Duration::ZERO));
        for _ in 0..6 {
            let requested =
                governor.on_failure(Failure::Requested { resume: true }, true, at(3), 0.9);
            assert_eq!(
                (requested.action, requested.delay),
                (CloseAction::Resume, Duration::ZERO),
                "requests never escalate"
            );
        }
        let fresh = governor.on_failure(Failure::Requested { resume: false }, true, at(3), 0.9);
        assert_eq!(fresh.action, CloseAction::Identify);
        let fatal = governor.on_failure(Failure::Closed(Some(4004)), true, at(3), 0.9);
        assert_eq!(fatal.action, CloseAction::Fatal(FatalReason::TokenInvalid));
    }
}
