//! The wire format of an [`EventEnvelope`], with an optional MAC.
//!
//! An encoded envelope is a compact binary record: a version byte, flags,
//! the fixed-size fields (big-endian), the strings with length prefixes,
//! the frame, and, when signed, a key ID and a MAC. The frame is carried as
//! is, so the consumer parses exactly what the shard received.
//!
//! # Authentication
//!
//! Anyone who can write to the broker could otherwise inject events (an
//! interaction from the bot's owner, for example). With [`EnvelopeKeys`],
//! the publisher signs every envelope with HMAC-SHA256 (truncated to 128
//! bits) under its current key, and the consumer drops any envelope
//! without a valid MAC. Several keys can be accepted at once to rotate
//! them: add the new key to the consumers first, then sign with it.

use std::fmt;

use bytes::Bytes;
use rda_base::time::Wall;

use super::EventEnvelope;

/// The version byte of the current format.
const VERSION: u8 = 1;
/// The envelope has a trace context.
const FLAG_TRACE: u8 = 1;
/// The record ends with a key ID and a MAC.
pub(super) const FLAG_MAC: u8 = 2;
/// The MAC's length: HMAC-SHA256 truncated to 128 bits.
const MAC_BYTES: usize = 16;
/// The shortest secret [`EnvelopeKeys`] accepts.
pub const MIN_SECRET_BYTES: usize = 32;

/// The keys envelopes are signed and checked with: the key new envelopes
/// are signed with, and the older keys still accepted.
#[derive(Clone)]
pub struct EnvelopeKeys {
    /// The signing key first, then the keys only accepted.
    keys: Vec<(u32, Box<[u8]>)>,
}

impl EnvelopeKeys {
    /// Keys that sign with `secret` under key ID `id` (and accept it).
    ///
    /// Give every publisher and consumer the same keys; the ID tells a
    /// consumer which key signed an envelope, so keep it when rotating and
    /// pick a new ID for a new secret.
    ///
    /// # Errors
    ///
    /// [`KeyError`] when `secret` is shorter than [`MIN_SECRET_BYTES`]
    /// (use random bytes, for example `openssl rand -base64 48`).
    pub fn new(id: u32, secret: impl AsRef<[u8]>) -> Result<Self, KeyError> {
        Ok(Self {
            keys: vec![(id, checked(secret.as_ref())?)],
        })
    }

    /// Also accepts envelopes signed with `secret` under `id`, without
    /// signing with it: an older key during a rotation, or a newer one
    /// before the publishers switch to it. A second key with the same ID
    /// replaces the first one accepted.
    ///
    /// # Errors
    ///
    /// [`KeyError`] when `secret` is too short.
    pub fn accept(mut self, id: u32, secret: impl AsRef<[u8]>) -> Result<Self, KeyError> {
        let secret = checked(secret.as_ref())?;
        if let Some(slot) = self.keys.iter_mut().skip(1).find(|(key, _)| *key == id) {
            slot.1 = secret;
        } else if self.keys[0].0 != id {
            self.keys.push((id, secret));
        }
        Ok(self)
    }

    /// The ID of the key new envelopes are signed with.
    pub fn signing_id(&self) -> u32 {
        self.keys[0].0
    }

    fn get(&self, id: u32) -> Option<&[u8]> {
        self.keys
            .iter()
            .find(|(key, _)| *key == id)
            .map(|(_, secret)| &**secret)
    }
}

impl fmt::Debug for EnvelopeKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ids: Vec<u32> = self.keys.iter().map(|(id, _)| *id).collect();
        f.debug_struct("EnvelopeKeys")
            .field("ids", &ids)
            .finish_non_exhaustive()
    }
}

fn checked(secret: &[u8]) -> Result<Box<[u8]>, KeyError> {
    if secret.len() < MIN_SECRET_BYTES {
        return Err(KeyError(secret.len()));
    }
    Ok(secret.into())
}

/// A MAC secret that is too short for [`EnvelopeKeys`]: it needs at least
/// [`MIN_SECRET_BYTES`] bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyError(usize);

impl KeyError {
    /// The length of the secret that was given, in bytes.
    pub fn secret_len(&self) -> usize {
        self.0
    }
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the envelope MAC secret has {} bytes; use at least {MIN_SECRET_BYTES} random bytes",
            self.0
        )
    }
}

impl std::error::Error for KeyError {}

/// Why bytes are not a usable envelope.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecodeError {
    /// The bytes end before the envelope does, or have extra bytes after it.
    Malformed,
    /// The envelope was written in a format version this build cannot read
    /// (a newer publisher); upgrade the consumers first.
    Version(u8),
    /// Keys are configured and the envelope has no MAC, a MAC under an
    /// unknown key ID, or a wrong one. It was not written by a publisher
    /// with the keys; drop it.
    Unauthenticated,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed => {
                f.write_str("the event envelope or gateway command is cut off or malformed")
            }
            Self::Version(version) => write!(
                f,
                "the event envelope or gateway command has format version {version}, which this \
                 build cannot read; upgrade the workers and gateway processes to one release"
            ),
            Self::Unauthenticated => f.write_str(
                "the MAC of the event envelope or gateway command is missing or wrong; it was not \
                 published with this process's keys",
            ),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Writes `envelope`, signed with the signing key of `keys` when given.
/// [`EventEnvelope::attempt`] is not written.
///
/// # Panics
///
/// Panics when the session ID, event name or trace context is longer than
/// 65,535 bytes or the frame longer than 4 GiB; Discord's are far shorter.
pub fn encode(envelope: &EventEnvelope, keys: Option<&EnvelopeKeys>) -> Vec<u8> {
    let trace = envelope.traceparent.as_deref();
    let mut out = Vec::with_capacity(64 + envelope.raw.len());
    out.push(VERSION);
    let flags =
        if trace.is_some() { FLAG_TRACE } else { 0 } | if keys.is_some() { FLAG_MAC } else { 0 };
    out.push(flags);
    out.extend_from_slice(&envelope.shard.to_be_bytes());
    out.extend_from_slice(&envelope.session_epoch.to_be_bytes());
    out.extend_from_slice(&envelope.seq.to_be_bytes());
    out.extend_from_slice(&envelope.partition.to_be_bytes());
    out.extend_from_slice(&envelope.received_at.as_unix_millis().to_be_bytes());
    for text in [Some(&*envelope.session_id), Some(&*envelope.t), trace]
        .into_iter()
        .flatten()
    {
        let len = u16::try_from(text.len()).expect("an envelope string is at most 65,535 bytes");
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(text.as_bytes());
    }
    let len = u32::try_from(envelope.raw.len()).expect("a gateway frame is at most 4 GiB");
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&envelope.raw);
    if let Some(keys) = keys {
        sign(&mut out, keys);
    }
    out
}

/// Appends the signing key's ID and the MAC of everything before it.
pub(super) fn sign(out: &mut Vec<u8>, keys: &EnvelopeKeys) {
    let (id, secret) = (&keys.keys[0].0, &keys.keys[0].1);
    out.extend_from_slice(&id.to_be_bytes());
    let mac = rda_rt::crypto::hmac_sha256(secret, out);
    out.extend_from_slice(&mac[..MAC_BYTES]);
}

/// Reads the key ID and MAC at `reader`'s position when `signed`, checks
/// them against `keys`, and checks that nothing follows.
pub(super) fn verify(
    reader: &mut Reader<'_>,
    signed: bool,
    keys: Option<&EnvelopeKeys>,
) -> Result<(), DecodeError> {
    if signed {
        let id = u32::from_be_bytes(reader.array()?);
        let covered = reader.at;
        let mac = reader.take(MAC_BYTES)?;
        if let Some(keys) = keys {
            let secret = keys.get(id).ok_or(DecodeError::Unauthenticated)?;
            let expected = rda_rt::crypto::hmac_sha256(secret, &reader.bytes[..covered]);
            if !rda_rt::crypto::constant_time_eq(&expected[..MAC_BYTES], mac) {
                return Err(DecodeError::Unauthenticated);
            }
        }
    } else if keys.is_some() {
        return Err(DecodeError::Unauthenticated);
    }
    if reader.at != reader.bytes.len() {
        return Err(DecodeError::Malformed);
    }
    Ok(())
}

/// Reads an envelope written by [`encode`]. With `keys`, the envelope must
/// carry a valid MAC under one of them; without, a MAC is not checked.
///
/// # Errors
///
/// [`DecodeError`] says why the bytes are not a usable envelope.
pub fn decode(bytes: &[u8], keys: Option<&EnvelopeKeys>) -> Result<EventEnvelope, DecodeError> {
    let mut reader = Reader::new(bytes);
    let version = reader.u8()?;
    if version != VERSION {
        return Err(DecodeError::Version(version));
    }
    let flags = reader.u8()?;
    let shard = u32::from_be_bytes(reader.array()?);
    let session_epoch = u64::from_be_bytes(reader.array()?);
    let seq = u64::from_be_bytes(reader.array()?);
    let partition = u32::from_be_bytes(reader.array()?);
    let received_at = Wall::from_unix_millis(i64::from_be_bytes(reader.array()?));
    let session_id = reader.text()?;
    let t = reader.text()?;
    let traceparent = if flags & FLAG_TRACE != 0 {
        Some(reader.text()?)
    } else {
        None
    };
    let len = u32::from_be_bytes(reader.array()?) as usize;
    let raw = Bytes::copy_from_slice(reader.take(len)?);
    verify(&mut reader, flags & FLAG_MAC != 0, keys)?;
    Ok(EventEnvelope {
        shard,
        session_id,
        session_epoch,
        seq,
        partition,
        t,
        raw,
        traceparent,
        received_at,
        attempt: 0,
    })
}

/// Reads the fields of an encoded record in order.
pub(super) struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    pub(super) fn take(&mut self, len: usize) -> Result<&'a [u8], DecodeError> {
        let end = self.at.checked_add(len).ok_or(DecodeError::Malformed)?;
        let out = self.bytes.get(self.at..end).ok_or(DecodeError::Malformed)?;
        self.at = end;
        Ok(out)
    }

    pub(super) fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }

    pub(super) fn array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        self.take(N)?.try_into().map_err(|_| DecodeError::Malformed)
    }

    pub(super) fn text(&mut self) -> Result<Box<str>, DecodeError> {
        let len = u16::from_be_bytes(self.array()?) as usize;
        std::str::from_utf8(self.take(len)?)
            .map(Into::into)
            .map_err(|_| DecodeError::Malformed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope() -> EventEnvelope {
        let mut envelope = EventEnvelope::new(
            3,
            "session-a",
            2,
            41,
            17,
            "MESSAGE_CREATE",
            Bytes::from_static(br#"{"op":0,"s":41,"t":"MESSAGE_CREATE","d":{}}"#),
            Wall::from_unix_millis(1_700_000_000_123),
        );
        envelope.traceparent =
            Some("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01".into());
        envelope
    }

    fn keys(id: u32, fill: u8) -> EnvelopeKeys {
        EnvelopeKeys::new(id, [fill; 32]).unwrap()
    }

    #[test]
    fn envelopes_round_trip_with_and_without_a_mac() {
        let plain = encode(&envelope(), None);
        assert_eq!(decode(&plain, None), Ok(envelope()));
        let mut untraced = envelope();
        untraced.traceparent = None;
        assert_eq!(decode(&encode(&untraced, None), None), Ok(untraced));

        let signed = encode(&envelope(), Some(&keys(1, 7)));
        assert_eq!(decode(&signed, Some(&keys(1, 7))), Ok(envelope()));
        assert_eq!(
            decode(&signed, None),
            Ok(envelope()),
            "no keys: not checked"
        );
    }

    #[test]
    fn a_missing_wrong_or_unknown_mac_is_refused() {
        let signed = encode(&envelope(), Some(&keys(1, 7)));
        assert_eq!(
            decode(&encode(&envelope(), None), Some(&keys(1, 7))),
            Err(DecodeError::Unauthenticated)
        );
        assert_eq!(
            decode(&signed, Some(&keys(1, 8))),
            Err(DecodeError::Unauthenticated)
        );
        assert_eq!(
            decode(&signed, Some(&keys(2, 7))),
            Err(DecodeError::Unauthenticated)
        );
        let mut tampered = signed.clone();
        tampered[10] ^= 1;
        assert_eq!(
            decode(&tampered, Some(&keys(1, 7))),
            Err(DecodeError::Unauthenticated)
        );
        // Rotation: the consumer accepts the old key and the new one.
        let rotating = keys(2, 9).accept(1, [7; 32]).unwrap();
        assert_eq!(decode(&signed, Some(&rotating)), Ok(envelope()));
        assert_eq!(rotating.signing_id(), 2);
    }

    #[test]
    fn broken_bytes_and_other_versions_are_refused() {
        let plain = encode(&envelope(), None);
        for cut in [0, 1, 20, plain.len() - 1] {
            assert_eq!(decode(&plain[..cut], None), Err(DecodeError::Malformed));
        }
        let mut longer = plain.clone();
        longer.push(0);
        assert_eq!(decode(&longer, None), Err(DecodeError::Malformed));
        let mut newer = plain;
        newer[0] = 9;
        assert_eq!(decode(&newer, None), Err(DecodeError::Version(9)));
        assert_eq!(EnvelopeKeys::new(1, [0; 16]).unwrap_err().secret_len(), 16);
        assert_eq!(
            format!("{:?}", keys(5, 7)),
            "EnvelopeKeys { ids: [5], .. }",
            "no secret in the debug output"
        );
    }

    /// What RDA 0.1.1 published for [`envelope`], without keys and signed
    /// with `keys(1, 7)`. A gateway process and its workers are not updated
    /// at the same moment. When the test below fails, the format changed:
    /// give the new one its own version, and go on reading this one.
    const RELEASED: &[u8] = b"\
        \x01\x01\
        \0\0\0\x03\
        \0\0\0\0\0\0\0\x02\
        \0\0\0\0\0\0\0)\
        \0\0\0\x11\
        \0\0\x01\x8b\xcf\xe5h{\
        \0\tsession-a\
        \0\x0eMESSAGE_CREATE\
        \x00700-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01\
        \0\0\0+\
        {\"op\":0,\"s\":41,\"t\":\"MESSAGE_CREATE\",\"d\":{}}";
    const RELEASED_SIGNED: &[u8] = b"\
        \x01\x03\
        \0\0\0\x03\
        \0\0\0\0\0\0\0\x02\
        \0\0\0\0\0\0\0)\
        \0\0\0\x11\
        \0\0\x01\x8b\xcf\xe5h{\
        \0\tsession-a\
        \0\x0eMESSAGE_CREATE\
        \x00700-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01\
        \0\0\0+\
        {\"op\":0,\"s\":41,\"t\":\"MESSAGE_CREATE\",\"d\":{}}\
        \0\0\0\x01\
        \x984q\x87\x15\xf8t\xae\xdd\xbe!\x1e\xb8\xec\x8e\xae";

    #[test]
    fn envelopes_of_the_released_version_are_read_and_written() {
        let keys = keys(1, 7);
        assert_eq!(decode(RELEASED, None), Ok(envelope()));
        assert_eq!(decode(RELEASED_SIGNED, Some(&keys)), Ok(envelope()));
        // Workers of that version read what is written today.
        assert_eq!(encode(&envelope(), None), RELEASED);
        assert_eq!(encode(&envelope(), Some(&keys)), RELEASED_SIGNED);
    }
}
