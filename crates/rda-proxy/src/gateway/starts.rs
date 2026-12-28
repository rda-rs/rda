//! The daily session start limit of the proxy's shards: one count for
//! every shard of the range, refreshed from `GET /gateway/bot`, and the
//! start-up check that refuses to start a range whose identifies would use
//! the reserve.

use std::sync::Arc;

use rda_base::metrics::MetricsSink;
use rda_base::rt::BoxFuture;
use rda_base::time::Clock;
use rda_gateway::rest::{GatewayRest, RestError, RestErrorKind};
use rda_gateway::shard::close::FatalReason;
use rda_gateway::shard::identify::SessionStartGate;
use rda_gateway::shard::task::ShardExit;
use rda_http::client::Http;
use rda_http::error::HttpError;
use rda_model::application::PrivateApplication;
use rda_model::gateway::{GatewayBot, GatewayBotSessionStartLimit};
use rda_model::user::UserPii;

use super::Stopped;
use super::config::GatewayConfig;

/// The session start count of a proxy running shards of `shard_total`,
/// seeded from `limit` and refreshed through `http`, with the operator's
/// settings from `config`.
pub(super) fn gate(
    limit: &GatewayBotSessionStartLimit,
    http: Http,
    clock: Arc<dyn Clock>,
    shard_total: u32,
    config: &GatewayConfig,
    metrics: Arc<dyn MetricsSink>,
) -> SessionStartGate {
    let mut gate = SessionStartGate::new(limit, clock, shard_total)
        .rest(rest(http))
        .metrics(metrics)
        .allow_mass_identify_if(config.allow_mass_identify);
    if let Some(reserve) = config.session_start_reserve {
        gate = gate.fixed_reserve(reserve);
    }
    gate
}

/// The calls the gateway makes on its own, over `http`.
pub(super) fn rest(http: Http) -> Arc<dyn GatewayRest> {
    Arc::new(ProxyRest(http))
}

/// Checks before any shard connects that `identifying` shards (those
/// without a session to resume) may identify now without using the
/// reserve.
///
/// # Errors
///
/// [`Stopped::RetryLater`] naming when the limit resets, so no shard of
/// the range spends a start before the proxy gives up.
pub(super) fn check_startup(gate: &SessionStartGate, identifying: u32) -> Result<(), Stopped> {
    gate.check_mass(identifying).map_err(|reason| {
        Stopped::RetryLater(format!(
            "cannot start {identifying} shards: {reason}; `--allow-mass-identify on` allows it"
        ))
    })
}

/// Why the proxy stops after a shard ended with `exit`: a used-up session
/// start limit is worth retrying after its reset, any other fatal close
/// is a setting that will not fix itself, and a shard that ended without
/// a fatal close is a failure, which names the task that crashed if one did.
pub(super) fn stopped_by(exit: Option<ShardExit>) -> Stopped {
    match exit {
        Some(ShardExit::Fatal(reason @ FatalReason::SessionStartsExhausted { .. })) => {
            Stopped::RetryLater(format!(
                "a shard stopped for good: {reason} (see {})",
                reason.docs_url()
            ))
        }
        Some(ShardExit::Fatal(reason)) => Stopped::Config(format!(
            "a shard stopped for good: {reason} (see {})",
            reason.docs_url()
        )),
        Some(exit @ (ShardExit::Panicked | ShardExit::EventsClosed)) => {
            let crashed = match exit {
                ShardExit::Panicked => "the task of its connection",
                _ => "the task that publishes its events",
            };
            Stopped::Failed(format!(
                "a shard ended unexpectedly: {crashed} crashed (the log has the panic)"
            ))
        }
        _ => Stopped::Failed("a shard stopped unexpectedly".to_owned()),
    }
}

/// [`GatewayRest`] over the proxy's REST client: the shards refresh the
/// session start limit through it.
#[derive(Clone, Debug)]
struct ProxyRest(Http);

impl GatewayRest for ProxyRest {
    fn gateway_bot(&self) -> BoxFuture<'_, Result<GatewayBot, RestError>> {
        Box::pin(async move { self.0.api().get_bot_gateway().await.map_err(classify) })
    }

    fn current_user(&self) -> BoxFuture<'_, Result<UserPii, RestError>> {
        Box::pin(async move { self.0.api().get_my_user().await.map_err(classify) })
    }

    fn current_application(&self) -> BoxFuture<'_, Result<PrivateApplication, RestError>> {
        Box::pin(async move { self.0.api().get_my_application().await.map_err(classify) })
    }
}

/// Whether the gateway may retry the call that failed with `error`, and
/// when.
fn classify(error: HttpError) -> RestError {
    let kind = match &error {
        HttpError::Unauthorized { .. } => RestErrorKind::Unauthorized,
        HttpError::RateLimited { retry_after, .. }
        | HttpError::CircuitOpen { retry_after, .. }
        | HttpError::CloudflareBan { retry_after, .. } => {
            RestErrorKind::retryable(Some(*retry_after))
        }
        HttpError::Transport { .. }
        | HttpError::RateLimiterUnavailable { .. }
        | HttpError::InvalidRequestBrake { .. } => RestErrorKind::retryable(None),
        HttpError::Status { status, .. } if *status >= 500 => RestErrorKind::retryable(None),
        _ => RestErrorKind::Other,
    };
    RestError::new(kind, Some(Box::new(error)))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use rda_base::time::Wall;
    use rda_rt::test::TestClock;

    use super::*;

    fn limit(remaining: i64) -> GatewayBotSessionStartLimit {
        let json = format!(
            r#"{{"total":1000,"remaining":{remaining},"reset_after":3600000,"max_concurrency":1}}"#
        );
        serde_json::from_str(&json).unwrap()
    }

    fn gate_for(remaining: i64, shards: u32) -> SessionStartGate {
        let clock: Arc<dyn Clock> = Arc::new(TestClock::new(Wall::from_unix_millis(0)));
        SessionStartGate::new(&limit(remaining), clock, shards)
    }

    #[test]
    fn startup_is_refused_when_it_would_use_the_reserve() {
        // 16 shards need 16 starts plus the reserve of 5.
        check_startup(&gate_for(21, 16), 16).unwrap();
        let refused = check_startup(&gate_for(20, 16), 16).unwrap_err();
        let Stopped::RetryLater(message) = refused else {
            panic!("expected a retry later, got {refused:?}");
        };
        assert!(message.contains("cannot start 16 shards"), "{message}");
        assert!(message.contains("resets in 1 h"), "{message}");
        assert!(message.contains("--allow-mass-identify"), "{message}");
        // Resumed shards take no start: four identifying fit.
        check_startup(&gate_for(9, 16), 4).unwrap();
        check_startup(&gate_for(20, 16).allow_mass_identify(), 16).unwrap();
        check_startup(&gate_for(20, 16).fixed_reserve(4), 16).unwrap();
        assert!(check_startup(&gate_for(21, 16).fixed_reserve(6), 16).is_err());
    }

    #[test]
    fn a_used_up_limit_is_retried_later_and_other_fatal_closes_are_settings() {
        let starts = ShardExit::Fatal(FatalReason::session_starts_exhausted(Duration::from_secs(
            60,
        )));
        assert!(matches!(stopped_by(Some(starts)), Stopped::RetryLater(_)));
        let intents = ShardExit::Fatal(FatalReason::DisallowedIntents);
        assert!(matches!(stopped_by(Some(intents)), Stopped::Config(_)));
        assert!(matches!(stopped_by(None), Stopped::Failed(_)));
    }

    #[test]
    fn a_crash_is_named() {
        for (exit, crashed) in [
            (ShardExit::Panicked, "the task of its connection crashed"),
            (
                ShardExit::EventsClosed,
                "the task that publishes its events crashed",
            ),
        ] {
            let Stopped::Failed(message) = stopped_by(Some(exit)) else {
                panic!("a crash is a failure");
            };
            assert!(message.contains(crashed), "{message}");
            assert!(message.contains("the log has the panic"), "{message}");
        }
    }
}
