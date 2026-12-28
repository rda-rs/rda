//! What to do when the gateway connection closes: resume, identify again, or
//! stop for good.

use std::fmt;

/// How to continue after a connection closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CloseAction {
    /// Reconnect and resume the session (no events are lost).
    Resume,
    /// Reconnect and start a new session (IDENTIFY); events in between are
    /// lost.
    Identify,
    /// Stop: retrying cannot succeed without a change by the bot's owner.
    Fatal(FatalReason),
}

rda_base::__error_codes! {
    /// Why a shard stopped for good.
    ///
    /// Only problems a retry cannot fix stop a shard. A failure that merely
    /// keeps repeating (the network, Discord, a close code RDA does not know)
    /// makes the shard pause for half an hour instead; see
    /// [`Plan::budget_exhausted`](super::governor::Plan::budget_exhausted).
    ///
    /// Every reason has a stable [code](Self::code) and a page that says
    /// what to do about it ([`docs_url`](Self::docs_url)); the shard's log
    /// line carries both.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    #[non_exhaustive]
    pub enum FatalReason {
        /// 4004: the bot token is invalid (reset or revoked).
        TokenInvalid => "token-invalid",
        /// 4010: the shard ID or count sent in IDENTIFY is invalid.
        InvalidShard => "invalid-shard",
        /// 4011: the bot is in too many guilds for its shard count.
        ShardingRequired => "sharding-required",
        /// 4012: the gateway rejected the API version.
        InvalidApiVersion => "invalid-api-version",
        /// 4013: the intents are not valid bits.
        InvalidIntents => "invalid-intents",
        /// 4014: a privileged intent is not enabled for the application.
        DisallowedIntents => "disallowed-intents",
        /// Only the reserve of the daily session start limit is left, and a
        /// multi-shard identify would use it; the limit resets in `reset_after`.
        #[non_exhaustive]
        SessionStartsExhausted {
            /// Time until the limit resets.
            reset_after: std::time::Duration,
        } => "session-starts-exhausted",
        /// READY was larger than the gateway message limit, so it was
        /// dropped. Identifying again would get the same READY and use up
        /// session starts, so the shard stops instead.
        ReadyTooLarge => "ready-too-large",
    }
}

impl FatalReason {
    /// [`SessionStartsExhausted`](Self::SessionStartsExhausted), until the
    /// limit resets in `reset_after`.
    pub const fn session_starts_exhausted(reset_after: std::time::Duration) -> Self {
        Self::SessionStartsExhausted { reset_after }
    }

    /// What the bot's owner has to do, as a sentence for logs and errors.
    pub const fn advice(self) -> &'static str {
        match self {
            Self::TokenInvalid => {
                "the bot token is invalid; copy the current token from the Developer Portal (Bot page)"
            }
            Self::InvalidShard => {
                "the shard ID or shard count is invalid; check the shard configuration"
            }
            Self::ShardingRequired => {
                "the bot is in too many guilds for one shard; increase the shard count (use the count recommended by GET /gateway/bot)"
            }
            Self::InvalidApiVersion => "the gateway API version is not supported; update RDA",
            Self::InvalidIntents => "the intents value is invalid; check the configured intents",
            Self::DisallowedIntents => {
                "a privileged intent is not enabled; enable it in the Developer Portal under Bot > Privileged Gateway Intents, or stop requesting it"
            }
            Self::ReadyTooLarge => {
                "READY is larger than the gateway message limit; raise `ShardOptions::max_message` (the limit counts decompressed bytes)"
            }
            Self::SessionStartsExhausted { .. } => {
                "the daily session start limit is down to its reserve, and identifying several shards now could use it up (running out makes Discord end every session and reset the bot token); wait until it resets, or allow a mass identify explicitly"
            }
        }
    }
}

/// The [advice](FatalReason::advice); for
/// [`SessionStartsExhausted`](FatalReason::SessionStartsExhausted) also when
/// the limit resets.
impl fmt::Display for FatalReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.advice())?;
        if let Self::SessionStartsExhausted { reset_after } = self {
            write!(
                f,
                " (it resets in {})",
                super::identify::describe_wait(*reset_after)
            )?;
        }
        Ok(())
    }
}

/// The action for a close frame Discord sent with `code` (`None` when the
/// connection dropped without a close frame). `has_session` says whether a
/// session to resume exists.
///
/// Returns `None` for a code this version of RDA does not know: the
/// reconnect governor then decides, trying a resume first and an identify
/// next, then pausing for half an hour; never retrying in a tight loop.
// discord: discord-api-docs developers/topics/opcodes-and-status-codes.mdx,
// "Gateway Close Event Codes" (4000-4005, 4007-4014 and which allow
// reconnecting).
pub const fn action_for(code: Option<u16>, has_session: bool) -> Option<CloseAction> {
    let resume_or_identify = if has_session {
        CloseAction::Resume
    } else {
        CloseAction::Identify
    };
    Some(match code {
        // A dropped connection or a normal close from Discord's side keeps
        // the session.
        None | Some(1000 | 1001 | 1006) => resume_or_identify,
        Some(4000 | 4001 | 4002 | 4003 | 4005 | 4008) => resume_or_identify,
        Some(4007 | 4009) => CloseAction::Identify,
        Some(4004) => CloseAction::Fatal(FatalReason::TokenInvalid),
        Some(4010) => CloseAction::Fatal(FatalReason::InvalidShard),
        Some(4011) => CloseAction::Fatal(FatalReason::ShardingRequired),
        Some(4012) => CloseAction::Fatal(FatalReason::InvalidApiVersion),
        Some(4013) => CloseAction::Fatal(FatalReason::InvalidIntents),
        Some(4014) => CloseAction::Fatal(FatalReason::DisallowedIntents),
        Some(_) => return None,
    })
}

/// Whether Discord closed with a code that means RDA sent something wrong
/// (unknown opcode, undecodable payload, too many commands): worth an error
/// log, since it points at a bug rather than a network problem.
pub const fn is_our_bug(code: u16) -> bool {
    matches!(code, 4001 | 4002 | 4008)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_reason_has_its_released_code() {
        let reasons = [
            FatalReason::TokenInvalid,
            FatalReason::InvalidShard,
            FatalReason::ShardingRequired,
            FatalReason::InvalidApiVersion,
            FatalReason::InvalidIntents,
            FatalReason::DisallowedIntents,
            FatalReason::SessionStartsExhausted {
                reset_after: std::time::Duration::ZERO,
            },
            FatalReason::ReadyTooLarge,
        ];
        let codes: Vec<_> = reasons.iter().map(FatalReason::code).collect();
        assert_eq!(codes, FatalReason::ERROR_CODES);
        assert!(
            FatalReason::TokenInvalid
                .docs_url()
                .ends_with("/e/token-invalid")
        );
    }

    #[test]
    fn every_documented_code_has_an_action() {
        for code in [
            4000, 4001, 4002, 4003, 4004, 4005, 4007, 4008, 4009, 4010, 4011, 4012, 4013, 4014,
        ] {
            assert!(action_for(Some(code), true).is_some(), "{code}");
        }
        assert_eq!(
            action_for(Some(4006), true),
            None,
            "4006 is not used in v10"
        );
        assert_eq!(action_for(Some(4999), true), None);
    }

    #[test]
    fn resumable_codes_fall_back_to_identify_without_a_session() {
        assert_eq!(action_for(Some(4000), true), Some(CloseAction::Resume));
        assert_eq!(action_for(Some(4003), false), Some(CloseAction::Identify));
        assert_eq!(action_for(None, true), Some(CloseAction::Resume));
        assert_eq!(action_for(Some(1001), true), Some(CloseAction::Resume));
    }

    #[test]
    fn session_ending_and_fatal_codes() {
        assert_eq!(action_for(Some(4007), true), Some(CloseAction::Identify));
        assert_eq!(action_for(Some(4009), true), Some(CloseAction::Identify));
        assert_eq!(
            action_for(Some(4014), true),
            Some(CloseAction::Fatal(FatalReason::DisallowedIntents))
        );
        assert!(
            FatalReason::DisallowedIntents
                .advice()
                .contains("Privileged Gateway Intents")
        );
        assert!(is_our_bug(4002) && !is_our_bug(4000));
    }

    #[test]
    fn the_session_start_message_says_when_the_limit_resets() {
        let reason = FatalReason::SessionStartsExhausted {
            reset_after: std::time::Duration::from_secs(3 * 3600 + 11 * 60 + 30),
        };
        let message = reason.to_string();
        assert!(message.contains("down to its reserve"), "{message}");
        assert!(message.ends_with("(it resets in 3 h 12 min)"), "{message}");
    }
}
