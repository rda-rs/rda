//! Why a bot stopped.

use rda_gateway::shard::close::FatalReason;

/// The error of [`Client::run`] after a shard stopped for good: its
/// [`Culprit`](crate::error::Culprit) is the configuration, except for a
/// used-up session start limit, which may be retried after its reset, and
/// for a shard count Discord chooses anew at the next start.
#[derive(Debug)]
pub(crate) struct ShardStopped {
    pub(crate) reason: FatalReason,
    /// Starting the client again, with the same configuration, is enough.
    pub(crate) restart_helps: bool,
}

#[cfg(test)]
impl ShardStopped {
    /// A shard stopped by the configuration, for tests.
    pub(crate) fn new(reason: FatalReason) -> Self {
        Self {
            reason,
            restart_helps: false,
        }
    }
}

impl std::fmt::Display for ShardStopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "a shard stopped for good: {} (see {})",
            if self.restart_helps {
                "the bot is in too many guilds for its shard count; start it again, and it uses the \
                 count Discord recommends now"
                    .to_owned()
            } else {
                self.reason.to_string()
            },
            self.reason.docs_url()
        )
    }
}

impl std::error::Error for ShardStopped {}

/// The error of [`Client::run`] when the application does not have a
/// privileged intent the bot requests, found before any shard connects
/// (the gateway would close with 4014). Its
/// [`Culprit`](crate::error::Culprit) is the configuration, like that
/// close code's.
///
/// Holds each intent with who asked for it
/// ([`IntentSources::describe`](intent_sources::IntentSources::describe)).
#[derive(Debug)]
pub(crate) struct MissingIntents(pub(crate) Vec<String>);

impl std::fmt::Display for MissingIntents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the privileged intent(s) {} are not enabled for this bot; enable them in the \
             Developer Portal under Bot > Privileged Gateway Intents, or remove what asks for \
             them, named in parentheses (see {})",
            self.0.join(", "),
            FatalReason::DisallowedIntents.docs_url()
        )
    }
}

impl std::error::Error for MissingIntents {}
