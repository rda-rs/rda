//! The JSON and binary messages of the voice gateway (version 8).
//!
//! discord: discord-api-docs developers/topics/opcodes-and-status-codes.mdx,
//! "Voice Opcodes"; payload shapes from developers/topics/voice-connections.mdx.

use serde::Deserialize;
use serde_json::{Value, json};

/// The voice gateway version this crate speaks.
// discord: voice-connections.mdx, "Gateway Versions": version 8 is the
// recommended one; it adds buffered resume with `seq_ack`.
pub(crate) const VERSION: u8 = 8;

/// Voice gateway opcodes.
// The MLS opcodes are only used with DAVE.
#[cfg_attr(not(feature = "dave"), allow(dead_code))]
pub(crate) mod op {
    pub(crate) const IDENTIFY: u8 = 0;
    pub(crate) const SELECT_PROTOCOL: u8 = 1;
    pub(crate) const READY: u8 = 2;
    pub(crate) const HEARTBEAT: u8 = 3;
    pub(crate) const SESSION_DESCRIPTION: u8 = 4;
    pub(crate) const SPEAKING: u8 = 5;
    pub(crate) const HEARTBEAT_ACK: u8 = 6;
    pub(crate) const RESUME: u8 = 7;
    pub(crate) const HELLO: u8 = 8;
    pub(crate) const RESUMED: u8 = 9;
    #[cfg(feature = "receive")]
    pub(crate) const MEDIA_SINK_WANTS: u8 = 15;
    pub(crate) const CLIENTS_CONNECT: u8 = 11;
    pub(crate) const CLIENT_DISCONNECT: u8 = 13;
    pub(crate) const DAVE_PREPARE_TRANSITION: u8 = 21;
    pub(crate) const DAVE_EXECUTE_TRANSITION: u8 = 22;
    pub(crate) const DAVE_TRANSITION_READY: u8 = 23;
    pub(crate) const DAVE_PREPARE_EPOCH: u8 = 24;
    pub(crate) const DAVE_MLS_EXTERNAL_SENDER: u8 = 25;
    pub(crate) const DAVE_MLS_KEY_PACKAGE: u8 = 26;
    pub(crate) const DAVE_MLS_PROPOSALS: u8 = 27;
    pub(crate) const DAVE_MLS_COMMIT_WELCOME: u8 = 28;
    pub(crate) const DAVE_MLS_ANNOUNCE_COMMIT_TRANSITION: u8 = 29;
    pub(crate) const DAVE_MLS_WELCOME: u8 = 30;
    pub(crate) const DAVE_MLS_INVALID_COMMIT_WELCOME: u8 = 31;
}

/// The highest DAVE protocol version this build supports: the version
/// the DAVE implementation speaks, or none without the `dave` feature.
// discord: voice-connections.mdx, "Indicating DAVE Protocol Support":
// sending version 0 indicates no DAVE protocol support.
#[cfg(feature = "dave")]
pub(crate) const MAX_DAVE_PROTOCOL_VERSION: u16 = crate::dave::MAX_PROTOCOL_VERSION;
#[cfg(not(feature = "dave"))]
pub(crate) const MAX_DAVE_PROTOCOL_VERSION: u16 = 0;

/// The speaking flag for normal voice audio.
// discord: voice-connections.mdx, "Speaking": Microphone = 1 << 0.
pub(crate) const SPEAKING_MICROPHONE: u8 = 1;
/// The speaking flag that lowers the audio of everyone else.
// discord: voice-connections.mdx, "Speaking": Priority = 1 << 2.
pub(crate) const SPEAKING_PRIORITY: u8 = 1 << 2;

/// A message for the voice gateway, made outside the connection task.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(feature = "dave"), allow(dead_code))]
pub(crate) enum Reply {
    Text(String),
    /// A binary message (opcode and payload).
    Binary(Vec<u8>),
}

/// What the client needs to identify or resume. Its `Debug` leaves the
/// voice token out.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Credentials {
    /// The guild ID (`server_id`).
    pub(crate) server_id: String,
    /// The bot's user ID.
    pub(crate) user_id: String,
    /// The voice session ID, from the bot's `VOICE_STATE_UPDATE`.
    pub(crate) session_id: String,
    /// The voice token, from `VOICE_SERVER_UPDATE`.
    pub(crate) token: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("server_id", &self.server_id)
            .field("user_id", &self.user_id)
            .field("session_id", &self.session_id)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// Opcode 0, Identify.
pub(crate) fn identify(credentials: &Credentials) -> String {
    json!({"op": op::IDENTIFY, "d": {
        "server_id": credentials.server_id,
        "user_id": credentials.user_id,
        "session_id": credentials.session_id,
        "token": credentials.token,
        "max_dave_protocol_version": MAX_DAVE_PROTOCOL_VERSION,
    }})
    .to_string()
}

/// Opcode 7, Resume. `seq_ack` is the last sequence number received, or
/// -1 when none was.
pub(crate) fn resume(credentials: &Credentials, seq_ack: i64) -> String {
    json!({"op": op::RESUME, "d": {
        "server_id": credentials.server_id,
        "session_id": credentials.session_id,
        "token": credentials.token,
        "seq_ack": seq_ack,
    }})
    .to_string()
}

/// Opcode 3, Heartbeat (version 8 form): a nonce and the last sequence
/// number received.
pub(crate) fn heartbeat(nonce: u64, seq_ack: i64) -> String {
    json!({"op": op::HEARTBEAT, "d": {"t": nonce, "seq_ack": seq_ack}}).to_string()
}

/// Opcode 1, Select Protocol: the external UDP address and the encryption
/// mode.
pub(crate) fn select_protocol(address: &str, port: u16, mode: &str) -> String {
    json!({"op": op::SELECT_PROTOCOL, "d": {
        "protocol": "udp",
        "data": {"address": address, "port": port, "mode": mode},
    }})
    .to_string()
}

/// Opcode 5, Speaking. `delay` is always 0 for bots.
// discord: voice-connections.mdx, "Speaking": "The `delay` property
// should be set to `0` for bots".
pub(crate) fn speaking(flags: u8, ssrc: u32) -> String {
    json!({"op": op::SPEAKING, "d": {"speaking": flags, "delay": 0, "ssrc": ssrc}}).to_string()
}

/// Opcode 15, Media Sink Wants: the voice server sends the audio of the
/// SSRCs in `wanted` and, when `everyone` is set, of every other SSRC too;
/// otherwise of no other.
// discord: voice-connections.mdx, "Media Sink Wants": SSRC keys (as
// strings) map to 0 (not sent) to 100 (sent), `any` is the value for
// unlisted SSRCs, and each payload replaces the previous one.
#[cfg(feature = "receive")]
pub(crate) fn media_sink_wants(everyone: bool, wanted: &[u32]) -> String {
    let mut wants = serde_json::Map::with_capacity(wanted.len() + 1);
    wants.insert("any".to_owned(), json!(if everyone { 100 } else { 0 }));
    for ssrc in wanted {
        wants.insert(ssrc.to_string(), json!(100));
    }
    json!({"op": op::MEDIA_SINK_WANTS, "d": wants}).to_string()
}

/// Opcode 23, DAVE Transition Ready.
pub(crate) fn dave_transition_ready(transition_id: u16) -> String {
    json!({"op": op::DAVE_TRANSITION_READY, "d": {"transition_id": transition_id}}).to_string()
}

/// Opcode 31, DAVE MLS Invalid Commit Welcome: the commit or welcome of
/// `transition_id` could not be processed.
#[cfg(feature = "dave")]
pub(crate) fn dave_invalid_commit_welcome(transition_id: u16) -> String {
    json!({"op": op::DAVE_MLS_INVALID_COMMIT_WELCOME, "d": {"transition_id": transition_id}})
        .to_string()
}

/// A binary client message: the opcode, then the payload (client
/// messages carry no sequence number).
// discord: voice-connections.mdx, "Binary Websocket Messages".
#[cfg(feature = "dave")]
pub(crate) fn binary(op: u8, payload: &[&[u8]]) -> Vec<u8> {
    let len = payload.iter().map(|part| part.len()).sum::<usize>();
    let mut message = Vec::with_capacity(1 + len);
    message.push(op);
    for part in payload {
        message.extend_from_slice(part);
    }
    message
}

/// Opcode 2, Ready.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct Ready {
    pub(crate) ssrc: u32,
    pub(crate) ip: String,
    pub(crate) port: u16,
    pub(crate) modes: Vec<String>,
}

/// Opcode 4, Session Description.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct SessionDescription {
    pub(crate) mode: String,
    pub(crate) secret_key: Vec<u8>,
    #[serde(default)]
    pub(crate) dave_protocol_version: u16,
}

#[derive(Deserialize)]
struct Hello {
    heartbeat_interval: f64,
}

#[derive(Deserialize)]
struct Transition {
    transition_id: u16,
    #[serde(default)]
    protocol_version: u16,
}

#[derive(Deserialize)]
struct Epoch {
    #[serde(default)]
    transition_id: u16,
    protocol_version: u16,
    epoch: u64,
}

#[derive(Deserialize)]
struct ClientsConnect {
    user_ids: Vec<String>,
}

#[derive(Deserialize)]
struct ClientDisconnect {
    user_id: String,
}

#[derive(Deserialize)]
struct Speaking {
    user_id: String,
    ssrc: u32,
}

/// A message from the voice gateway.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Incoming {
    /// Opcode 8: heartbeat every this many milliseconds.
    Hello {
        heartbeat_interval: f64,
    },
    Ready(Ready),
    SessionDescription(SessionDescription),
    HeartbeatAck,
    Resumed,
    /// Opcode 21: a transition to `protocol_version` is announced.
    DavePrepareTransition {
        transition_id: u16,
        protocol_version: u16,
    },
    /// Opcode 22.
    DaveExecuteTransition {
        transition_id: u16,
    },
    /// Opcode 24: a DAVE protocol version change (an upgrade to E2EE when
    /// `epoch` is 1) is announced.
    DavePrepareEpoch {
        transition_id: u16,
        protocol_version: u16,
        epoch: u64,
    },
    /// Opcode 11: these users connected to the channel.
    ClientsConnect {
        user_ids: Vec<u64>,
    },
    /// Opcode 13: this user disconnected from the channel.
    ClientDisconnect {
        user_id: u64,
    },
    /// Opcode 5 from the server: the audio of `user_id` comes with
    /// `ssrc`.
    Speaking {
        user_id: u64,
        ssrc: u32,
    },
    /// Any other opcode (media sink wants, for example): not needed.
    Other {
        op: u8,
    },
}

/// A parsed message with its sequence number, if it carried one.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Message {
    pub(crate) seq: Option<i64>,
    pub(crate) incoming: Incoming,
}

#[derive(Deserialize)]
struct Envelope {
    op: u8,
    #[serde(default)]
    d: Value,
    #[serde(default)]
    seq: Option<i64>,
}

/// Parses a text message.
///
/// # Errors
///
/// When the text is not a voice gateway message, or a payload the
/// connection needs is malformed.
pub(crate) fn parse_text(text: &str) -> Result<Message, serde_json::Error> {
    let envelope: Envelope = serde_json::from_str(text)?;
    let incoming = match envelope.op {
        op::HELLO => {
            let hello: Hello = serde_json::from_value(envelope.d)?;
            Incoming::Hello {
                heartbeat_interval: hello.heartbeat_interval,
            }
        }
        op::READY => Incoming::Ready(serde_json::from_value(envelope.d)?),
        op::SESSION_DESCRIPTION => {
            Incoming::SessionDescription(serde_json::from_value(envelope.d)?)
        }
        op::HEARTBEAT_ACK => Incoming::HeartbeatAck,
        op::RESUMED => Incoming::Resumed,
        op::DAVE_PREPARE_TRANSITION => {
            let transition: Transition = serde_json::from_value(envelope.d)?;
            Incoming::DavePrepareTransition {
                transition_id: transition.transition_id,
                protocol_version: transition.protocol_version,
            }
        }
        op::DAVE_EXECUTE_TRANSITION => {
            let transition: Transition = serde_json::from_value(envelope.d)?;
            Incoming::DaveExecuteTransition {
                transition_id: transition.transition_id,
            }
        }
        op::DAVE_PREPARE_EPOCH => {
            let epoch: Epoch = serde_json::from_value(envelope.d)?;
            Incoming::DavePrepareEpoch {
                transition_id: epoch.transition_id,
                protocol_version: epoch.protocol_version,
                epoch: epoch.epoch,
            }
        }
        op::CLIENTS_CONNECT => {
            let clients: ClientsConnect = serde_json::from_value(envelope.d)?;
            Incoming::ClientsConnect {
                // Snowflakes as strings; one that is not a number cannot
                // be a member of the call and is left out.
                user_ids: clients
                    .user_ids
                    .iter()
                    .filter_map(|id| id.parse().ok())
                    .collect(),
            }
        }
        op::CLIENT_DISCONNECT => {
            let client: ClientDisconnect = serde_json::from_value(envelope.d)?;
            match client.user_id.parse() {
                Ok(user_id) => Incoming::ClientDisconnect { user_id },
                Err(_) => Incoming::Other { op: envelope.op },
            }
        }
        // discord: voice-connections.mdx, "Speaking": the server sends
        // the speaking payloads of other users with their `user_id` and
        // `ssrc`.
        op::SPEAKING => match serde_json::from_value::<Speaking>(envelope.d) {
            Ok(speaking) => match speaking.user_id.parse() {
                Ok(user_id) => Incoming::Speaking {
                    user_id,
                    ssrc: speaking.ssrc,
                },
                Err(_) => Incoming::Other { op: envelope.op },
            },
            // Not needed to send audio: a malformed one is skipped.
            Err(_) => Incoming::Other { op: envelope.op },
        },
        op => Incoming::Other { op },
    };
    Ok(Message {
        seq: envelope.seq,
        incoming,
    })
}

/// Reads a binary server message: a big-endian `u16` sequence number, the
/// opcode byte, then the payload. `None` when it is too short.
// discord: voice-connections.mdx, "Binary Websocket Messages": server
// binary messages always carry the sequence number.
pub(crate) fn parse_binary(data: &[u8]) -> Option<(i64, u8, &[u8])> {
    match data {
        [high, low, op, payload @ ..] => {
            Some((i64::from(u16::from_be_bytes([*high, *low])), *op, payload))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credentials() -> Credentials {
        Credentials {
            server_id: "41771983423143937".into(),
            user_id: "104694319306248192".into(),
            session_id: "my_session_id".into(),
            token: "my_token".into(),
        }
    }

    fn value(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn identify_announces_the_supported_dave_version() {
        let expected = if cfg!(feature = "dave") { 1 } else { 0 };
        assert_eq!(
            value(&identify(&credentials())),
            json!({"op": 0, "d": {"server_id": "41771983423143937",
                "user_id": "104694319306248192", "session_id": "my_session_id",
                "token": "my_token", "max_dave_protocol_version": expected}})
        );
    }

    #[test]
    fn resume_and_heartbeat_carry_seq_ack() {
        assert_eq!(
            value(&resume(&credentials(), 10)),
            json!({"op": 7, "d": {"server_id": "41771983423143937",
                "session_id": "my_session_id", "token": "my_token", "seq_ack": 10}})
        );
        assert_eq!(
            value(&heartbeat(1_501_184_119_561, -1)),
            json!({"op": 3, "d": {"t": 1_501_184_119_561_u64, "seq_ack": -1}})
        );
    }

    #[test]
    fn client_payloads_match_the_documented_shapes() {
        assert_eq!(
            value(&select_protocol(
                "127.0.0.1",
                1337,
                "aead_aes256_gcm_rtpsize"
            )),
            json!({"op": 1, "d": {"protocol": "udp", "data": {"address": "127.0.0.1",
                "port": 1337, "mode": "aead_aes256_gcm_rtpsize"}}})
        );
        assert_eq!(
            value(&speaking(5, 1)),
            json!({"op": 5, "d": {"speaking": 5, "delay": 0, "ssrc": 1}})
        );
        assert_eq!(
            value(&dave_transition_ready(3)),
            json!({"op": 23, "d": {"transition_id": 3}})
        );
    }

    #[test]
    fn parses_the_handshake_messages() {
        let hello = parse_text(r#"{"op": 8, "d": {"heartbeat_interval": 41250, "v": 8}}"#);
        assert_eq!(
            hello.unwrap().incoming,
            Incoming::Hello {
                heartbeat_interval: 41250.0
            }
        );
        let ready = parse_text(
            r#"{"op": 2, "d": {"ssrc": 1, "ip": "127.0.0.1", "port": 1234,
            "modes": ["aead_aes256_gcm_rtpsize", "aead_xchacha20_poly1305_rtpsize"],
            "experiments": []}}"#,
        )
        .unwrap();
        let Incoming::Ready(ready) = ready.incoming else {
            panic!("not ready");
        };
        assert_eq!((ready.ssrc, ready.port, ready.modes.len()), (1, 1234, 2));
        let description = parse_text(
            r#"{"op": 4, "d": {"mode": "aead_aes256_gcm_rtpsize",
            "secret_key": [251, 100, 11], "dave_protocol_version": 0}}"#,
        )
        .unwrap();
        assert!(matches!(
            description.incoming,
            Incoming::SessionDescription(SessionDescription { ref secret_key, .. })
                if secret_key == &[251, 100, 11]
        ));
        assert_eq!(
            parse_text(r#"{"op": 9, "d": null}"#).unwrap().incoming,
            Incoming::Resumed
        );
    }

    #[test]
    fn keeps_sequence_numbers_and_tolerates_unknown_opcodes() {
        let speaking =
            parse_text(r#"{"op": 5, "d": {"speaking": 0, "delay": 0, "ssrc": 110}, "seq": 10}"#)
                .unwrap();
        assert_eq!(speaking.seq, Some(10));
        assert_eq!(speaking.incoming, Incoming::Other { op: 5 });
        assert_eq!(
            parse_text(r#"{"op": 99}"#).unwrap().incoming,
            Incoming::Other { op: 99 }
        );
        assert_eq!(
            parse_text(r#"{"op": 21, "d": {"transition_id": 4, "protocol_version": 0}}"#)
                .unwrap()
                .incoming,
            Incoming::DavePrepareTransition {
                transition_id: 4,
                protocol_version: 0
            }
        );
        assert!(parse_text(r#"{"op": 2, "d": {"ssrc": 1}}"#).is_err());
        assert!(parse_text("not json").is_err());
    }

    #[test]
    fn binary_messages_start_with_sequence_and_opcode() {
        assert_eq!(
            parse_binary(&[0x01, 0x02, 25, 0xaa]),
            Some((258, 25, &[0xaa][..]))
        );
        assert_eq!(parse_binary(&[0x01, 0x02, 25]), Some((258, 25, &[][..])));
        assert_eq!(parse_binary(&[0x01, 0x02]), None);
    }

    #[test]
    fn parses_clients_and_dave_epochs() {
        assert_eq!(
            parse_text(r#"{"op": 11, "d": {"user_ids": ["1", "22", "x"]}, "seq": 3}"#)
                .unwrap()
                .incoming,
            Incoming::ClientsConnect {
                user_ids: vec![1, 22]
            }
        );
        assert_eq!(
            parse_text(r#"{"op": 13, "d": {"user_id": "22"}}"#)
                .unwrap()
                .incoming,
            Incoming::ClientDisconnect { user_id: 22 }
        );
        assert_eq!(
            parse_text(r#"{"op": 5, "d": {"user_id": "22", "ssrc": 9, "speaking": 1}}"#)
                .unwrap()
                .incoming,
            Incoming::Speaking {
                user_id: 22,
                ssrc: 9
            }
        );
        assert_eq!(
            parse_text(r#"{"op": 5, "d": {"speaking": 1}}"#)
                .unwrap()
                .incoming,
            Incoming::Other { op: 5 }
        );
        assert_eq!(
            parse_text(r#"{"op": 24, "d": {"protocol_version": 1, "epoch": 1}}"#)
                .unwrap()
                .incoming,
            Incoming::DavePrepareEpoch {
                transition_id: 0,
                protocol_version: 1,
                epoch: 1
            }
        );
    }

    #[cfg(feature = "dave")]
    #[test]
    fn dave_client_messages() {
        assert_eq!(
            value(&dave_invalid_commit_welcome(7)),
            json!({"op": 31, "d": {"transition_id": 7}})
        );
        assert_eq!(binary(26, &[&[1, 2], &[3]]), vec![26, 1, 2, 3]);
    }
}
