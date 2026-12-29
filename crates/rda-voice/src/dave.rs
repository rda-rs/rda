//! DAVE: Discord's end-to-end encryption of voice frames.
//!
//! [`Dave`] is the DAVE state of one voice session. The voice gateway
//! task feeds it the DAVE opcodes (21–31) and the client list (11, 13);
//! it answers with the messages to send back ([`Reply`]) and encrypts
//! outgoing Opus frames once the MLS group has given it a key. The MLS
//! group and the frame cryptor come from `davey`, which stays private to
//! this module.
//!
//! The protocol version the frames are sent with changes only when a
//! transition is executed: an upgrade keeps sending plain frames until
//! then, a downgrade keeps encrypting until then.
//!
//! discord: discord-api-docs developers/topics/voice-connections.mdx,
//! "End-to-End Encryption (DAVE Protocol)": protocol transitions,
//! downgrade, upgrade (Prepare Epoch with `epoch = 1`), external sender,
//! key packages, welcome, invalid group recovery, proposals and commits,
//! and "Audio Frame E2EE".

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU16;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use davey::errors::GetPairwiseFingerprintError;
use davey::{Codec, DaveSession, MediaType, ProposalsOperationType};

use crate::error::VerificationError;
pub(crate) use crate::gateway::payload::Reply;
use crate::gateway::payload::{self, op};
use crate::metrics::Metrics;

/// The highest DAVE protocol version this crate speaks.
pub(crate) const MAX_PROTOCOL_VERSION: u16 = davey::DAVE_PROTOCOL_VERSION;

/// What to send for an Opus frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Frame {
    /// The frame as it is: the call does not use end-to-end encryption.
    Plain,
    /// The encrypted frame written to the output buffer.
    Encrypted,
    /// Nothing: the call is end-to-end encrypted but there is no key yet
    /// (or encryption failed). Sending the frame unencrypted would leak it.
    Drop,
}

/// What to do with a received frame.
#[cfg(feature = "receive")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Received {
    /// Use the frame as it is: the call is not end-to-end encrypted, or
    /// the frame is silence.
    Plain,
    /// The decrypted frame was written to the output buffer.
    Decrypted,
    /// Skip the frame: it cannot be decrypted (no key yet, an epoch
    /// change, a downgrade in progress).
    Drop,
    /// Skip the frame, and the session should be recovered with
    /// [`Dave::recover`]: decryption keeps failing outside any
    /// transition.
    Recover,
}

/// For how many seconds after a call became end-to-end encrypted plain frames
/// are still taken, as in discord.js and libdave.
const UPGRADE_GRACE_SECS: u32 = 10;

/// Consecutive failed decryptions outside a transition after which the
/// session is assumed broken and recovered.
// From discord.js (packages/voice DAVESession.ts,
// DEFAULT_DECRYPTION_FAILURE_TOLERANCE); Discord documents no number.
#[cfg(feature = "receive")]
const DECRYPTION_FAILURE_TOLERANCE: u32 = 36;

/// The verification code of a pair of key fingerprints: 45 digits.
///
/// This runs scrypt (N = 2^14, r = 8, about 16 MiB of memory and tens of
/// milliseconds of CPU), so it belongs on a blocking thread.
// dave: davey 0.3 `DaveSession::get_verification_code`, which is
// `generateDisplayableCode(getPairwiseFingerprint(0, userId), 45, 5)` of
// the DAVE whitepaper, "Verification Fingerprint" and "Displayable
// Codes"; split here so the session lock is not held while hashing.
pub(crate) fn verification_code(fingerprints: [Vec<u8>; 2]) -> Result<String, VerificationError> {
    let pairwise = davey::pairwise_fingerprints_internal(fingerprints)
        .map_err(|error| VerificationError::Failed(error.to_string()))?;
    davey::generate_displayable_code(&pairwise, 45, 5)
        .map_err(|error| VerificationError::Failed(error.to_string()))
}

/// The DAVE state of a voice session.
pub(crate) struct Dave {
    user_id: u64,
    channel_id: u64,
    /// The protocol version the MLS group is set up for.
    protocol_version: u16,
    /// Whether frames go out in the DAVE format: the last executed
    /// transition (or the session's start) has a version above 0.
    encrypting: bool,
    session: Option<DaveSession>,
    /// The external sender package (opcode 25), kept for new sessions.
    external_sender: Option<Vec<u8>>,
    /// Prepared transitions not executed yet: ID to protocol version.
    pending: HashMap<u16, u16>,
    /// The other users connected to the channel.
    clients: HashSet<u64>,
    /// Where transitions and failures are counted.
    metrics: Arc<Metrics>,
    /// The last transition executed, which a recovery declares invalid.
    #[cfg(feature = "receive")]
    last_transition: Option<u16>,
    /// Consecutive frames that could not be decrypted.
    #[cfg(feature = "receive")]
    failures: u32,
    /// A recovery is under way: failures do not count until the bot is in
    /// a group again.
    #[cfg(feature = "receive")]
    recovering: bool,
}

impl std::fmt::Debug for Dave {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dave")
            .field("protocol_version", &self.protocol_version)
            .field("encrypting", &self.encrypting)
            .field("can_encrypt", &self.can_encrypt())
            .finish_non_exhaustive()
    }
}

impl Dave {
    /// The DAVE state of the bot `user_id` in the voice channel
    /// `channel_id` (the MLS group ID), before Session Description.
    pub(crate) fn new(user_id: u64, channel_id: u64, metrics: Arc<Metrics>) -> Self {
        Self {
            user_id,
            channel_id,
            protocol_version: 0,
            encrypting: false,
            session: None,
            external_sender: None,
            pending: HashMap::new(),
            clients: HashSet::new(),
            metrics,
            #[cfg(feature = "receive")]
            last_transition: None,
            #[cfg(feature = "receive")]
            failures: 0,
            #[cfg(feature = "receive")]
            recovering: false,
        }
    }

    /// Starts with the protocol version Session Description chose.
    pub(crate) fn start(&mut self, protocol_version: u16, replies: &mut Vec<Reply>) {
        self.protocol_version = protocol_version;
        self.encrypting = protocol_version > 0;
        self.reinit(replies);
    }

    /// Whether frames go out end-to-end encrypted.
    #[cfg(test)]
    pub(crate) fn is_encrypting(&self) -> bool {
        self.encrypting
    }

    /// Whether there is a key to encrypt frames with.
    pub(crate) fn can_encrypt(&self) -> bool {
        self.session.as_ref().is_some_and(DaveSession::can_encrypt)
    }

    /// Whether audio can be sent: the call is not end-to-end encrypted, or
    /// the key is there.
    pub(crate) fn ready_to_send(&self) -> bool {
        !self.encrypting || self.can_encrypt()
    }

    /// The voice privacy code of the MLS group, while frames are end-to-end
    /// encrypted.
    // dave: davey 0.3 `DaveSession::voice_privacy_code`, the displayable
    // code of the epoch authenticator (DAVE whitepaper, "Displayable
    // Codes"); renewed with every executed transition, empty at version 0.
    pub(crate) fn privacy_code(&self) -> Option<String> {
        if !self.encrypting {
            return None;
        }
        self.session
            .as_ref()?
            .voice_privacy_code()
            .map(str::to_owned)
    }

    /// The key fingerprints of the bot and `user_id` (format version 0),
    /// from which [`verification_code`] derives the code.
    pub(crate) fn fingerprints(&self, user_id: u64) -> Result<[Vec<u8>; 2], VerificationError> {
        let session = self
            .session
            .as_ref()
            .filter(|_| self.encrypting)
            .ok_or(VerificationError::NotEncrypted)?;
        session
            .get_key_fingerprint_pair(0, user_id)
            .map_err(|error| match error {
                GetPairwiseFingerprintError::NoEstablishedGroup => VerificationError::NotEncrypted,
                GetPairwiseFingerprintError::UserNotInGroup => VerificationError::NotInGroup,
                other => VerificationError::Failed(other.to_string()),
            })
    }

    /// Opcode 11: these users connected.
    pub(crate) fn clients_connected(&mut self, user_ids: &[u64]) {
        self.clients.extend(user_ids);
    }

    /// Opcode 13: this user disconnected.
    pub(crate) fn client_disconnected(&mut self, user_id: u64) {
        self.clients.remove(&user_id);
    }

    /// Opcode 21: a transition (a downgrade to version 0 when
    /// `protocol_version` is 0) is announced.
    pub(crate) fn prepare_transition(
        &mut self,
        transition_id: u16,
        protocol_version: u16,
        replies: &mut Vec<Reply>,
    ) {
        if let Some(session) = &mut self.session
            && let Err(error) = session.prepare_transition(transition_id, protocol_version)
        {
            tracing::warn!(%error, transition_id, "could not prepare a DAVE transition");
            self.failed("transition");
            return;
        }
        // Others may send plain frames before this side sees the execution.
        if protocol_version == 0
            && let Some(session) = &mut self.session
        {
            session.set_passthrough_mode(true, None);
        }
        self.pending.insert(transition_id, protocol_version);
        // Transition ID 0 is a (re)initialization that takes effect at
        // once (as in libdave); any other waits for opcode 22.
        if transition_id == 0 {
            self.execute_transition(0);
        } else {
            replies.push(Reply::Text(payload::dave_transition_ready(transition_id)));
        }
    }

    /// Opcode 22: executes a prepared transition.
    pub(crate) fn execute_transition(&mut self, transition_id: u16) {
        let Some(protocol_version) = self.pending.remove(&transition_id) else {
            tracing::debug!(transition_id, "no prepared DAVE transition to execute");
            return;
        };
        // Transition 0 was applied when it was prepared.
        if transition_id != 0
            && let Some(session) = &mut self.session
        {
            match session.execute_transition(transition_id) {
                Ok(true) => {}
                Ok(false) => {
                    tracing::debug!(transition_id, "the DAVE session had no such transition");
                    return;
                }
                Err(error) => {
                    tracing::warn!(%error, transition_id, "could not execute a DAVE transition");
                    self.failed("transition");
                    return;
                }
            }
        }
        self.protocol_version = protocol_version;
        self.set_encrypting(protocol_version > 0);
        self.transitioned();
        #[cfg(feature = "receive")]
        {
            self.last_transition = Some(transition_id);
        }
        tracing::debug!(
            transition_id,
            protocol_version,
            "executed a DAVE transition"
        );
    }

    /// Opcode 24: a protocol version change; `epoch` 1 means a new MLS
    /// group is created (an upgrade, or a restart of the group).
    pub(crate) fn prepare_epoch(
        &mut self,
        protocol_version: u16,
        epoch: u64,
        replies: &mut Vec<Reply>,
    ) {
        if epoch == 1 {
            self.protocol_version = protocol_version;
            self.reinit(replies);
        }
    }

    /// A binary DAVE message (opcodes 25, 27, 29, 30) with its payload.
    pub(crate) fn on_binary(&mut self, opcode: u8, data: &[u8], replies: &mut Vec<Reply>) {
        match opcode {
            op::DAVE_MLS_EXTERNAL_SENDER => {
                self.external_sender = Some(data.to_vec());
                if let Some(session) = &mut self.session
                    && let Err(error) = guarded(|| session.set_external_sender(data))
                {
                    tracing::warn!(%error, "could not use the DAVE external sender");
                }
            }
            op::DAVE_MLS_PROPOSALS => self.proposals(data, replies),
            op::DAVE_MLS_ANNOUNCE_COMMIT_TRANSITION | op::DAVE_MLS_WELCOME => {
                let [high, low, message @ ..] = data else {
                    tracing::warn!(opcode, "a DAVE message was too short");
                    return;
                };
                let transition_id = u16::from_be_bytes([*high, *low]);
                self.commit_or_welcome(opcode, transition_id, message, replies);
            }
            _ => tracing::debug!(opcode, "ignored a binary voice gateway message"),
        }
    }

    /// Encrypts `opus` into `out` when the call is end-to-end encrypted.
    pub(crate) fn encrypt(&mut self, opus: &[u8], out: &mut Vec<u8>) -> Frame {
        if !self.encrypting {
            return Frame::Plain;
        }
        let Some(session) = self
            .session
            .as_mut()
            .filter(|session| session.can_encrypt())
        else {
            return Frame::Drop;
        };
        match session.encrypt_into(MediaType::AUDIO, Codec::OPUS, opus, out) {
            Ok(()) => Frame::Encrypted,
            Err(error) => {
                tracing::debug!(%error, "could not encrypt a voice frame");
                self.failed("encrypt");
                Frame::Drop
            }
        }
    }

    /// Decrypts the frame `frame` of `user_id` into `out` when the call is
    /// end-to-end encrypted, and counts failures.
    // discord: voice-connections.mdx, "Audio Frame E2EE": a protocol frame
    // ends with the magic marker 0xFAFA; Opus silence frames are sent
    // unencrypted. The failure handling follows discord.js
    // (DAVESession.decrypt).
    #[cfg(feature = "receive")]
    pub(crate) fn decrypt(&mut self, user_id: u64, frame: &[u8], out: &mut Vec<u8>) -> Received {
        if frame == crate::rtp::SILENCE_FRAME {
            return Received::Plain;
        }
        let protocol_frame = frame.ends_with(&[0xFA, 0xFA]);
        let Some(session) = &mut self.session else {
            return if self.encrypting || protocol_frame {
                Received::Drop
            } else {
                Received::Plain
            };
        };
        let can_decrypt =
            session.is_ready() && (self.encrypting || session.can_passthrough(user_id));
        if !can_decrypt {
            return if self.encrypting || protocol_frame {
                Received::Drop
            } else {
                Received::Plain
            };
        }
        out.clear();
        out.resize(frame.len(), 0);
        match session.decrypt_into(user_id, MediaType::AUDIO, frame, out) {
            Ok(len) => {
                out.truncate(len);
                self.failures = 0;
                Received::Decrypted
            }
            Err(error) => {
                if !self.encrypting || self.recovering || !self.pending.is_empty() {
                    return Received::Drop;
                }
                self.failures += 1;
                self.failed("decrypt");
                tracing::debug!(%error, failures = self.failures, "could not decrypt a voice frame");
                if self.failures > DECRYPTION_FAILURE_TOLERANCE {
                    Received::Recover
                } else {
                    Received::Drop
                }
            }
        }
    }

    /// Recovers from a group that cannot decrypt: declares the last
    /// transition invalid (opcode 31) and rejoins with a new key package.
    // discord: voice-connections.mdx, "Invalid Commit Welcome" recovery.
    #[cfg(feature = "receive")]
    pub(crate) fn recover(&mut self, replies: &mut Vec<Reply>) {
        if self.recovering {
            return;
        }
        tracing::warn!(
            transition_id = self.last_transition,
            "voice frames keep failing to decrypt; rejoining the DAVE group"
        );
        self.recovering = true;
        self.failures = 0;
        self.failed("recovery");
        if let Some(transition_id) = self.last_transition {
            replies.push(Reply::Text(payload::dave_invalid_commit_welcome(
                transition_id,
            )));
        }
        self.reinit(replies);
    }

    /// Counts an executed transition.
    fn transitioned(&self) {
        self.metrics
            .increment(rda_base::metrics::VOICE_DAVE_TRANSITIONS_TOTAL, &[]);
    }

    /// Counts a failure of `kind` (see `VOICE_DAVE_FAILURES_TOTAL`).
    fn failed(&self, kind: &str) {
        self.metrics
            .increment(rda_base::metrics::VOICE_DAVE_FAILURES_TOTAL, &[kind]);
    }

    /// Whether frames go out encrypted from now on. When they did not until
    /// now, those of others that were on their way are still taken for a
    /// moment.
    fn set_encrypting(&mut self, encrypting: bool) {
        let upgraded = encrypting && !self.encrypting;
        self.encrypting = encrypting;
        if upgraded && let Some(session) = &mut self.session {
            session.set_passthrough_mode(false, Some(UPGRADE_GRACE_SECS));
        }
    }

    /// Creates or resets the MLS session for the current protocol version
    /// and sends a new key package. Version 0 drops the group.
    fn reinit(&mut self, replies: &mut Vec<Reply>) {
        self.pending.clear();
        let Some(version) = NonZeroU16::new(self.protocol_version) else {
            if let Some(session) = &mut self.session
                && let Err(error) = session.reset()
            {
                tracing::warn!(%error, "could not reset the DAVE session");
            }
            return;
        };
        let session = match self.session.take() {
            Some(mut session) => session
                .reinit(version, self.user_id, self.channel_id, None)
                .map(|()| session)
                .map_err(|error| error.to_string()),
            None => DaveSession::new(version, self.user_id, self.channel_id, None)
                .map_err(|error| error.to_string())
                .and_then(|mut session| {
                    // A new session does not know the external sender yet.
                    match &self.external_sender {
                        Some(sender) => session
                            .set_external_sender(sender)
                            .map(|()| session)
                            .map_err(|error| error.to_string()),
                        None => Ok(session),
                    }
                }),
        };
        let mut session = match session {
            Ok(session) => session,
            Err(error) => {
                tracing::warn!(%error, version, "could not start a DAVE session");
                return;
            }
        };
        match session.create_key_package() {
            Ok(package) => replies.push(Reply::Binary(payload::binary(
                op::DAVE_MLS_KEY_PACKAGE,
                &[&package],
            ))),
            Err(error) => tracing::warn!(%error, "could not create a DAVE key package"),
        }
        // Plain frames only as long as the call is not encrypted, also when a
        // downgrade was announced and never came.
        session.set_passthrough_mode(!self.encrypting, Some(0));
        self.session = Some(session);
    }

    /// The users the group may contain: the bot and the connected clients.
    fn recognized(&self) -> Vec<u64> {
        self.clients.iter().copied().chain([self.user_id]).collect()
    }

    /// Opcode 27: appends or revokes proposals, and commits to them.
    fn proposals(&mut self, data: &[u8], replies: &mut Vec<Reply>) {
        let recognized = self.recognized();
        let Some(session) = &mut self.session else {
            return;
        };
        let [operation, proposals @ ..] = data else {
            tracing::warn!("a DAVE proposals message was empty");
            return;
        };
        let operation = match operation {
            0 => ProposalsOperationType::APPEND,
            1 => ProposalsOperationType::REVOKE,
            other => {
                tracing::warn!(operation = other, "unknown DAVE proposals operation");
                return;
            }
        };
        match guarded(|| session.process_proposals(operation, proposals, Some(&recognized))) {
            Ok(Some(commit)) => {
                let welcome = commit.welcome.as_deref().unwrap_or_default();
                replies.push(Reply::Binary(payload::binary(
                    op::DAVE_MLS_COMMIT_WELCOME,
                    &[&commit.commit, welcome],
                )));
            }
            Ok(None) => {}
            Err(error) => tracing::warn!(%error, "could not process DAVE proposals"),
        }
    }

    /// Opcodes 29 and 30: joins the next epoch, then prepares its
    /// transition. A message that cannot be processed asks to be re-added.
    fn commit_or_welcome(
        &mut self,
        opcode: u8,
        transition_id: u16,
        message: &[u8],
        replies: &mut Vec<Reply>,
    ) {
        let recognized = self.recognized();
        let Some(session) = &mut self.session else {
            return;
        };
        let processed = if opcode == op::DAVE_MLS_WELCOME {
            guarded(|| session.process_welcome(message, Some(&recognized))).map(|()| true)
        } else {
            guarded(|| session.process_commit(message))
        };
        let version = session.protocol_version().get();
        let prepared = match processed {
            Ok(false) => return,
            Ok(true) => session
                .prepare_transition(transition_id, version)
                .map_err(|error| error.to_string()),
            Err(error) => Err(error),
        };
        if let Err(error) = prepared {
            tracing::warn!(%error, opcode, transition_id, "invalid DAVE commit or welcome, asking to be re-added");
            self.failed("commit");
            replies.push(Reply::Text(payload::dave_invalid_commit_welcome(
                transition_id,
            )));
            self.reinit(replies);
            return;
        }
        #[cfg(feature = "receive")]
        {
            self.recovering = false;
        }
        if transition_id == 0 {
            // Applied at once.
            self.protocol_version = version;
            self.set_encrypting(true);
            self.transitioned();
            #[cfg(feature = "receive")]
            {
                self.last_transition = Some(0);
            }
        } else {
            self.pending.insert(transition_id, version);
            replies.push(Reply::Text(payload::dave_transition_ready(transition_id)));
        }
    }
}

/// Runs `read`, which parses a message of the MLS group. In debug builds the
/// parser asserts that messages are complete, so one that is cut off would
/// end the call; it is an error like in release builds.
fn guarded<T, E: std::fmt::Display>(read: impl FnOnce() -> Result<T, E>) -> Result<T, String> {
    // The assertions come before the message changes the session.
    match catch_unwind(AssertUnwindSafe(read)) {
        Ok(result) => result.map_err(|error| error.to_string()),
        Err(_) => Err("the message is damaged".to_owned()),
    }
}

/// Feeds `data` to a member of a call for the fuzz targets: messages, each
/// after its opcode and a byte with its length, and frames of another member.
#[cfg(any(test, fuzzing))]
pub(crate) fn exhaust(mut data: &[u8]) {
    let mut dave = Dave::new(1, 2, Arc::default());
    let mut replies = Vec::new();
    dave.start(1, &mut replies);
    dave.clients_connected(&[3]);
    while let [opcode, length, rest @ ..] = data {
        let (message, rest) = rest.split_at(rest.len().min(usize::from(*length)));
        data = rest;
        dave.on_binary(*opcode, message, &mut replies);
        #[cfg(feature = "receive")]
        let _ = dave.decrypt(3, message, &mut Vec::new());
        let _ = dave.encrypt(message, &mut Vec::new());
        replies.clear();
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::fake::dave::{GatewaySender, split_commit_welcome};

    const BOT: u64 = 42;
    const PEER: u64 = 77;
    const CHANNEL: u64 = 1234;
    const VERSION: NonZeroU16 = NonZeroU16::MIN;
    const OPUS: &[u8] = b"an opus frame of some length";

    fn text(reply: &Reply) -> Value {
        match reply {
            Reply::Text(text) => serde_json::from_str(text).unwrap(),
            Reply::Binary(_) => panic!("expected a text reply, got {reply:?}"),
        }
    }

    /// The key package in `reply` (opcode 26).
    fn key_package(reply: &Reply) -> Vec<u8> {
        match reply {
            Reply::Binary(data) if data[0] == op::DAVE_MLS_KEY_PACKAGE => data[1..].to_vec(),
            _ => panic!("expected a key package, got {reply:?}"),
        }
    }

    fn with_transition(transition_id: u16, message: &[u8]) -> Vec<u8> {
        let mut data = transition_id.to_be_bytes().to_vec();
        data.extend_from_slice(message);
        data
    }

    /// A peer that created the group of `gateway` with the bot in it, and
    /// the welcome for the bot.
    fn peer_welcoming(gateway: &GatewaySender, bot_key_package: &[u8]) -> (DaveSession, Vec<u8>) {
        let mut peer = DaveSession::new(VERSION, PEER, CHANNEL, None).unwrap();
        peer.set_external_sender(&gateway.package()).unwrap();
        let proposals = gateway.propose_add(0, bot_key_package);
        let commit = peer
            .process_proposals(
                ProposalsOperationType::APPEND,
                &proposals[1..],
                Some(&[PEER, BOT]),
            )
            .unwrap()
            .unwrap();
        assert!(peer.process_commit(&commit.commit).unwrap());
        (peer, commit.welcome.unwrap())
    }

    /// A bot that was welcomed into a group with transition 5 executed.
    fn joined(gateway: &GatewaySender) -> (Dave, DaveSession) {
        let mut dave = Dave::new(BOT, CHANNEL, Arc::default());
        let mut replies = Vec::new();
        dave.on_binary(
            op::DAVE_MLS_EXTERNAL_SENDER,
            &gateway.package(),
            &mut replies,
        );
        dave.clients_connected(&[PEER]);
        dave.start(1, &mut replies);
        let (mut peer, welcome) = peer_welcoming(gateway, &key_package(&replies[0]));
        peer.prepare_transition(5, 1).unwrap();
        replies.clear();
        dave.on_binary(
            op::DAVE_MLS_WELCOME,
            &with_transition(5, &welcome),
            &mut replies,
        );
        assert_eq!(
            text(&replies[0]),
            json!({"op": 23, "d": {"transition_id": 5}})
        );
        dave.execute_transition(5);
        assert!(peer.execute_transition(5).unwrap());
        (dave, peer)
    }

    #[test]
    fn joins_by_welcome_and_sends_frames_the_peer_decrypts() {
        let gateway = GatewaySender::new(CHANNEL);
        let mut dave = Dave::new(BOT, CHANNEL, Arc::default());
        let mut replies = Vec::new();
        dave.start(1, &mut replies);
        assert_eq!(replies.len(), 1);
        key_package(&replies[0]);
        // End-to-end encrypted from the start: nothing goes out without a key.
        assert!(!dave.ready_to_send());
        assert_eq!(dave.encrypt(OPUS, &mut Vec::new()), Frame::Drop);

        let (mut dave, mut peer) = joined(&gateway);
        assert!(dave.ready_to_send());
        let mut frame = Vec::new();
        assert_eq!(dave.encrypt(OPUS, &mut frame), Frame::Encrypted);
        // discord: "Audio Frame E2EE", payload format: ciphertext as long
        // as the frame, 8-byte tag, ULEB128 nonce, no unencrypted ranges
        // for Opus, the supplemental size byte and the 0xFAFA marker.
        let supplemental = usize::from(frame[frame.len() - 3]);
        assert_eq!(&frame[frame.len() - 2..], &[0xFA, 0xFA]);
        assert_eq!(frame.len(), OPUS.len() + supplemental);
        assert_eq!(supplemental, 8 + 1 + 1 + 2, "a one-byte nonce, no ranges");
        assert_ne!(&frame[..OPUS.len()], OPUS);
        assert_eq!(peer.decrypt(BOT, MediaType::AUDIO, &frame).unwrap(), OPUS);
        // The nonce counts up from frame to frame.
        let mut second = Vec::new();
        dave.encrypt(OPUS, &mut second);
        assert_ne!(frame, second);
        assert_eq!(peer.decrypt(BOT, MediaType::AUDIO, &second).unwrap(), OPUS);
    }

    #[test]
    fn commits_proposals_and_welcomes_a_peer() {
        let gateway = GatewaySender::new(CHANNEL);
        let mut dave = Dave::new(BOT, CHANNEL, Arc::default());
        let mut replies = Vec::new();
        dave.start(1, &mut replies);
        dave.on_binary(
            op::DAVE_MLS_EXTERNAL_SENDER,
            &gateway.package(),
            &mut replies,
        );
        dave.clients_connected(&[PEER]);
        let mut peer = DaveSession::new(VERSION, PEER, CHANNEL, None).unwrap();
        peer.set_external_sender(&gateway.package()).unwrap();
        let proposals = gateway.propose_add(0, &peer.create_key_package().unwrap());

        replies.clear();
        dave.on_binary(op::DAVE_MLS_PROPOSALS, &proposals, &mut replies);
        let Reply::Binary(data) = &replies[0] else {
            panic!("expected a commit");
        };
        assert_eq!(data[0], op::DAVE_MLS_COMMIT_WELCOME);
        let (commit, welcome) = split_commit_welcome(&data[1..]);
        let (commit, welcome) = (commit.to_vec(), welcome.to_vec());
        assert!(!welcome.is_empty(), "the new member gets a welcome");

        replies.clear();
        dave.on_binary(
            op::DAVE_MLS_ANNOUNCE_COMMIT_TRANSITION,
            &with_transition(7, &commit),
            &mut replies,
        );
        assert_eq!(
            text(&replies[0]),
            json!({"op": 23, "d": {"transition_id": 7}})
        );
        assert!(!dave.ready_to_send(), "the new key waits for the execution");
        dave.execute_transition(7);
        assert!(dave.ready_to_send());

        peer.process_welcome(&welcome, Some(&[PEER, BOT])).unwrap();
        peer.prepare_transition(7, 1).unwrap();
        peer.execute_transition(7).unwrap();
        let mut frame = Vec::new();
        assert_eq!(dave.encrypt(OPUS, &mut frame), Frame::Encrypted);
        assert_eq!(peer.decrypt(BOT, MediaType::AUDIO, &frame).unwrap(), OPUS);
    }

    #[test]
    fn damaged_messages_and_frames_are_refused_in_a_joined_call() {
        let gateway = GatewaySender::new(CHANNEL);
        let (mut dave, mut peer) = joined(&gateway);
        let mut frame = vec![0; 256];
        let length = peer
            .encrypt_into(MediaType::AUDIO, Codec::OPUS, OPUS, &mut frame)
            .map(|()| frame.len())
            .unwrap();
        frame.truncate(length);
        let mut other = Dave::new(99, CHANNEL, Arc::default());
        let mut replies = Vec::new();
        other.on_binary(
            op::DAVE_MLS_EXTERNAL_SENDER,
            &gateway.package(),
            &mut replies,
        );
        other.start(1, &mut replies);
        let proposals = gateway.propose_add(1, &key_package(&replies[0]));
        let mut random = fastrand::Rng::with_seed(19);
        for _ in 0..300 {
            for message in [&frame, &proposals] {
                let mut message = message.clone();
                for _ in 0..random.usize(1..4) {
                    let at = random.usize(..message.len());
                    message[at] = random.u8(..);
                }
                message.truncate(random.usize(message.len() / 2..=message.len()));
                #[cfg(feature = "receive")]
                let _ = dave.decrypt(PEER, &message, &mut Vec::new());
                for opcode in [
                    op::DAVE_MLS_PROPOSALS,
                    op::DAVE_MLS_ANNOUNCE_COMMIT_TRANSITION,
                    op::DAVE_MLS_WELCOME,
                ] {
                    dave.on_binary(opcode, &message, &mut replies);
                }
                replies.clear();
            }
        }
    }

    #[test]
    fn an_invalid_welcome_asks_to_be_added_again() {
        let gateway = GatewaySender::new(CHANNEL);
        let mut dave = Dave::new(BOT, CHANNEL, Arc::default());
        let mut replies = Vec::new();
        dave.start(1, &mut replies);
        dave.on_binary(
            op::DAVE_MLS_EXTERNAL_SENDER,
            &gateway.package(),
            &mut replies,
        );
        let first = key_package(&replies[0]);

        replies.clear();
        dave.on_binary(
            op::DAVE_MLS_WELCOME,
            &with_transition(9, b"garbage"),
            &mut replies,
        );
        assert_eq!(replies.len(), 2);
        assert_eq!(
            text(&replies[0]),
            json!({"op": 31, "d": {"transition_id": 9}})
        );
        assert_ne!(
            key_package(&replies[1]),
            first,
            "key packages are used once"
        );

        // A welcome the bot did not expect (an unknown member) fails too.
        let (_, welcome) = peer_welcoming(&gateway, &key_package(&replies[1]));
        replies.clear();
        dave.on_binary(
            op::DAVE_MLS_WELCOME,
            &with_transition(10, &welcome),
            &mut replies,
        );
        assert_eq!(
            text(&replies[0]),
            json!({"op": 31, "d": {"transition_id": 10}})
        );
        // Too short to carry a transition ID: ignored.
        replies.clear();
        dave.on_binary(op::DAVE_MLS_WELCOME, &[1], &mut replies);
        assert!(replies.is_empty());
    }

    #[test]
    fn upgrades_and_downgrades_on_execution() {
        let gateway = GatewaySender::new(CHANNEL);
        let mut dave = Dave::new(BOT, CHANNEL, Arc::default());
        let mut replies = Vec::new();
        dave.start(0, &mut replies);
        assert!(replies.is_empty(), "no MLS without DAVE");
        assert!(dave.ready_to_send());
        assert_eq!(dave.encrypt(OPUS, &mut Vec::new()), Frame::Plain);

        // An upgrade: a new group (epoch 1); frames stay plain until the
        // transition is executed.
        dave.on_binary(
            op::DAVE_MLS_EXTERNAL_SENDER,
            &gateway.package(),
            &mut replies,
        );
        dave.clients_connected(&[PEER]);
        dave.prepare_epoch(1, 1, &mut replies);
        let (mut peer, welcome) = peer_welcoming(&gateway, &key_package(&replies[0]));
        replies.clear();
        dave.on_binary(
            op::DAVE_MLS_WELCOME,
            &with_transition(3, &welcome),
            &mut replies,
        );
        assert_eq!(dave.encrypt(OPUS, &mut Vec::new()), Frame::Plain);
        dave.execute_transition(3);
        peer.prepare_transition(3, 1).unwrap();
        peer.execute_transition(3).unwrap();
        let mut frame = Vec::new();
        assert_eq!(dave.encrypt(OPUS, &mut frame), Frame::Encrypted);
        assert_eq!(peer.decrypt(BOT, MediaType::AUDIO, &frame).unwrap(), OPUS);
        // A frame the peer sent just before is not lost.
        #[cfg(feature = "receive")]
        {
            let mut out = Vec::new();
            assert_eq!(dave.decrypt(PEER, OPUS, &mut out), Received::Decrypted);
            assert_eq!(out, OPUS);
        }

        // A downgrade: encrypted until executed, plain afterwards.
        replies.clear();
        dave.prepare_transition(4, 0, &mut replies);
        assert_eq!(
            text(&replies[0]),
            json!({"op": 23, "d": {"transition_id": 4}})
        );
        assert_eq!(dave.encrypt(OPUS, &mut frame), Frame::Encrypted);
        dave.execute_transition(4);
        assert!(!dave.is_encrypting());
        assert_eq!(dave.encrypt(OPUS, &mut frame), Frame::Plain);
        // Unknown transitions are ignored.
        dave.execute_transition(99);
        assert_eq!(dave.encrypt(OPUS, &mut frame), Frame::Plain);
    }

    #[test]
    fn a_client_leaving_is_no_longer_recognized() {
        let gateway = GatewaySender::new(CHANNEL);
        let mut dave = Dave::new(BOT, CHANNEL, Arc::default());
        let mut replies = Vec::new();
        dave.on_binary(
            op::DAVE_MLS_EXTERNAL_SENDER,
            &gateway.package(),
            &mut replies,
        );
        dave.clients_connected(&[PEER]);
        dave.client_disconnected(PEER);
        dave.start(1, &mut replies);
        // The welcome lists the peer, which left: rejected.
        let (_, welcome) = peer_welcoming(&gateway, &key_package(&replies[0]));
        replies.clear();
        dave.on_binary(
            op::DAVE_MLS_WELCOME,
            &with_transition(2, &welcome),
            &mut replies,
        );
        assert_eq!(text(&replies[0])["op"], 31);
    }
}
