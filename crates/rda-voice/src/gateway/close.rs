//! What to do when the voice gateway closes the websocket.
//!
//! discord: discord-api-docs developers/topics/opcodes-and-status-codes.mdx,
//! "Voice Close Event Codes". Voice close codes are their own table; they
//! are never mixed up with the main gateway's.

use crate::error::DisconnectReason;

/// The reaction to a close of the voice websocket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CloseAction {
    /// Reconnect and resume the session (1000, 1001, a network error, 4015
    /// "voice server crashed", and codes this crate does not know).
    Resume,
    /// The session is gone (4006 session no longer valid, 4009 session
    /// timeout): start over with fresh credentials from the main gateway.
    NewSession,
    /// 4011 server not found: wait for the next `VOICE_SERVER_UPDATE`.
    WaitForServer,
    /// Do not reconnect this socket (4014, 4022), but the bot may still be
    /// in a channel (it was moved, or the voice server changed): if its
    /// latest voice state has a channel, wait for the new server; otherwise
    /// the call ends with this reason.
    CheckVoiceState(DisconnectReason),
    /// The call ends with this reason; no reconnect.
    End(DisconnectReason),
}

/// The action for close code `code` (`None` when the connection dropped
/// without a close frame).
pub(crate) fn classify(code: Option<u16>) -> CloseAction {
    let Some(code) = code else {
        return CloseAction::Resume;
    };
    match code {
        // "Our bad! Try resuming."
        4015 => CloseAction::Resume,
        4006 | 4009 => CloseAction::NewSession,
        4011 => CloseAction::WaitForServer,
        // "Should not reconnect."
        4014 => CloseAction::CheckVoiceState(DisconnectReason::Kicked),
        4022 => CloseAction::CheckVoiceState(DisconnectReason::CallTerminated),
        4021 => CloseAction::End(DisconnectReason::RateLimited),
        4004 => CloseAction::End(DisconnectReason::AuthenticationFailed),
        4017 => CloseAction::End(DisconnectReason::DaveRequired),
        // Errors in what this crate sent: reconnecting would repeat them.
        4001 | 4002 | 4003 | 4005 | 4012 | 4016 | 4020 => {
            CloseAction::End(DisconnectReason::Protocol { code })
        }
        _ => CloseAction::Resume,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_close_code_table() {
        assert_eq!(classify(None), CloseAction::Resume);
        assert_eq!(classify(Some(1000)), CloseAction::Resume);
        assert_eq!(classify(Some(1001)), CloseAction::Resume);
        assert_eq!(classify(Some(4015)), CloseAction::Resume);
        assert_eq!(classify(Some(4006)), CloseAction::NewSession);
        assert_eq!(classify(Some(4009)), CloseAction::NewSession);
        assert_eq!(classify(Some(4011)), CloseAction::WaitForServer);
        assert_eq!(
            classify(Some(4014)),
            CloseAction::CheckVoiceState(DisconnectReason::Kicked)
        );
        assert_eq!(
            classify(Some(4022)),
            CloseAction::CheckVoiceState(DisconnectReason::CallTerminated)
        );
        assert_eq!(
            classify(Some(4021)),
            CloseAction::End(DisconnectReason::RateLimited)
        );
        assert_eq!(
            classify(Some(4004)),
            CloseAction::End(DisconnectReason::AuthenticationFailed)
        );
        assert_eq!(
            classify(Some(4017)),
            CloseAction::End(DisconnectReason::DaveRequired)
        );
        for code in [4001, 4002, 4003, 4005, 4012, 4016, 4020] {
            assert_eq!(
                classify(Some(code)),
                CloseAction::End(DisconnectReason::Protocol { code })
            );
        }
        assert_eq!(classify(Some(4999)), CloseAction::Resume);
    }
}
