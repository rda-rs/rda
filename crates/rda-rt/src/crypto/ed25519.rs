//! Ed25519 verification of signed Discord HTTP requests.

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use rda_base::time::{Clock, Wall};

use super::{backend, hex};

/// The request header that carries the Ed25519 signature, as lowercase hex.
///
/// HTTP header names are case-insensitive; Discord documents it as
/// `X-Signature-Ed25519`.
// discord: developers/interactions/overview.mdx, "Validating Security Request
// Headers"; developers/events/webhook-events.mdx, "Validating Security
// Request Headers".
pub const SIGNATURE_HEADER: &str = "x-signature-ed25519";

/// The request header that carries the signing time, in Unix seconds.
///
/// Discord documents it as `X-Signature-Timestamp`. The signature covers the
/// header's exact text followed by the raw body.
// discord: developers/interactions/overview.mdx, "Validating Security Request
// Headers"; developers/activities/development-guides/multiplayer-experience.mdx
// ("X-Signature-Timestamp as a Unix timestamp").
pub const TIMESTAMP_HEADER: &str = "x-signature-timestamp";

/// How far the signed timestamp may be from the local wall clock by default:
/// 15 seconds either way.
///
/// The window limits how long a captured request can be replayed. It must
/// also absorb network delay and the local clock's offset from Discord's, so
/// keep NTP running on the host.
pub const DEFAULT_TIMESTAMP_WINDOW: Duration = Duration::from_secs(15);

/// An application's Ed25519 public key, used to check that a request really
/// comes from Discord.
///
/// The Developer Portal shows it as 64 hex digits on the application's
/// *General Information* page; the same value is `verify_key` on the
/// application object. It is public: it can only check signatures, not make
/// them.
///
/// # Examples
///
/// ```
/// use rda_rt::crypto::PublicKey;
///
/// let key: PublicKey = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
///     .parse()?;
/// assert_eq!(key.as_bytes()[0], 0xd7);
/// # Ok::<(), rda_rt::crypto::PublicKeyError>(())
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct PublicKey {
    bytes: [u8; 32],
}

impl PublicKey {
    /// Parses the key from the 64 hex digits the Developer Portal shows.
    ///
    /// Upper- and lowercase digits are accepted; nothing else, not even
    /// surrounding whitespace, so trim values read from files yourself.
    ///
    /// # Errors
    ///
    /// [`PublicKeyError::Malformed`] when `hex` is not exactly 64 hex digits.
    pub fn from_hex(hex: &str) -> Result<Self, PublicKeyError> {
        hex::decode::<32>(hex)
            .map(Self::from_bytes)
            .ok_or(PublicKeyError::Malformed)
    }

    /// Builds the key from its 32 raw bytes.
    ///
    /// The bytes are not checked here. If they do not encode a valid,
    /// canonically encoded Ed25519 point, every [`verify`](Self::verify)
    /// fails, so a wrong key can never accept a request.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self { bytes }
    }

    /// The 32 raw key bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.bytes
    }

    /// Whether `signature` is a valid Ed25519 signature of `message`.
    ///
    /// Signatures whose scalar is not reduced (RFC 8032, section 5.1.7) are
    /// rejected, so a valid signature cannot be altered into a second one.
    #[must_use]
    pub fn verify(&self, message: &[u8], signature: &[u8; 64]) -> bool {
        backend::verify_ed25519(&self.bytes, message, signature)
    }
}

impl FromStr for PublicKey {
    type Err = PublicKeyError;

    /// Same as [`PublicKey::from_hex`].
    fn from_str(hex: &str) -> Result<Self, Self::Err> {
        Self::from_hex(hex)
    }
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PublicKey(")?;
        for byte in self.bytes {
            write!(f, "{byte:02x}")?;
        }
        f.write_str(")")
    }
}

/// Why a [`PublicKey`] could not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PublicKeyError {
    /// The text is not exactly 64 hex digits.
    Malformed,
}

impl fmt::Display for PublicKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed => f.write_str(
                "the application public key must be exactly 64 hex digits; copy it from the \
                 Developer Portal (General Information, Public Key)",
            ),
        }
    }
}

impl std::error::Error for PublicKeyError {}

/// Why a request failed [`RequestVerifier::verify`].
///
/// Answer every variant with `401 Unauthorized` and do not parse the body.
/// Discord deliberately sends requests with invalid signatures to check
/// this, and removes the endpoint URL if one is accepted.
// discord: developers/events/webhook-events.mdx, "Validating Security
// Request Headers" (routine checks with invalid signatures).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum VerifyError {
    /// The signature header is not 128 hex digits.
    MalformedSignature,
    /// The signature does not match the timestamp and body under the public
    /// key: the request was forged or altered, or the key belongs to another
    /// application.
    BadSignature,
    /// The signature is valid but the timestamp header is not a whole number
    /// of Unix seconds.
    MalformedTimestamp,
    /// The signature is valid but the request was signed too long ago or too
    /// far in the future: a replay, or a local clock that is off.
    #[non_exhaustive]
    OutsideWindow {
        /// The signing time the request claims.
        signed_at: Wall,
        /// The local wall-clock time it was checked at.
        now: Wall,
    },
}

impl VerifyError {
    /// [`OutsideWindow`](Self::OutsideWindow): the request says it was signed
    /// at `signed_at` and was checked at `now`.
    pub const fn outside_window(signed_at: Wall, now: Wall) -> Self {
        Self::OutsideWindow { signed_at, now }
    }
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedSignature => {
                f.write_str("the request signature header is not 128 hex digits")
            }
            Self::BadSignature => f.write_str(
                "the request signature is invalid: the request is not from Discord, or the \
                 configured public key belongs to another application",
            ),
            Self::MalformedTimestamp => {
                f.write_str("the request timestamp header is not Unix seconds")
            }
            Self::OutsideWindow { signed_at, now } => write!(
                f,
                "the request was signed {} ms away from the local clock, outside the allowed \
                 window: a replayed request, or the system clock is off (enable NTP)",
                i128::from(now.as_unix_millis()) - i128::from(signed_at.as_unix_millis())
            ),
        }
    }
}

impl std::error::Error for VerifyError {}

/// Checks the signature and the freshness of requests Discord sends to an
/// HTTP endpoint: interactions and webhook events.
///
/// Discord signs `X-Signature-Timestamp ‖ raw body` with the application's
/// Ed25519 key and sends the signature in `X-Signature-Ed25519`. The verifier
/// checks that signature, then that the timestamp lies within the window
/// (default [`DEFAULT_TIMESTAMP_WINDOW`]) around the clock's wall time.
///
/// Call it with the body exactly as received, before parsing; a body that was
/// parsed and serialized again does not verify. A verifier is cheap to clone
/// and can be shared between tasks.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
/// use rda_rt::crypto::{RequestVerifier, VerifyError};
/// use rda_rt::tokio::RealClock;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let key = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a".parse()?;
/// # let rt = tokio::runtime::Builder::new_current_thread().enable_time().build()?;
/// # let _guard = rt.enter();
/// let verifier = RequestVerifier::new(key, Arc::new(RealClock::new()));
///
/// // In the request handler, with the two header values and the raw body:
/// # let (signature, timestamp, body) = ("00", "0", b"{}");
/// match verifier.verify(signature, timestamp, body) {
///     Ok(()) => { /* parse and handle the body */ }
///     Err(_) => { /* answer 401 Unauthorized */ }
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct RequestVerifier {
    key: PublicKey,
    clock: Arc<dyn Clock>,
    window: Duration,
}

impl RequestVerifier {
    /// A verifier for requests signed with `key`, judging freshness by
    /// `clock`'s wall time with the default window.
    #[must_use]
    pub fn new(key: PublicKey, clock: Arc<dyn Clock>) -> Self {
        Self {
            key,
            clock,
            window: DEFAULT_TIMESTAMP_WINDOW,
        }
    }

    /// Sets how far the signed timestamp may be from the local wall clock,
    /// in either direction (whole milliseconds count).
    ///
    /// A wider window tolerates a badly synchronised clock but lets captured
    /// requests be replayed for longer.
    #[must_use]
    pub fn timestamp_window(mut self, window: Duration) -> Self {
        self.window = window;
        self
    }

    /// The public key requests are checked against.
    #[must_use]
    pub fn public_key(&self) -> &PublicKey {
        &self.key
    }

    /// Checks one request at the clock's current wall time.
    ///
    /// `signature` and `timestamp` are the values of the
    /// [`SIGNATURE_HEADER`] and [`TIMESTAMP_HEADER`] headers; pass an empty
    /// string for a missing header. `body` is the raw request body.
    ///
    /// # Errors
    ///
    /// A [`VerifyError`] when the request must be rejected with `401`.
    pub fn verify(&self, signature: &str, timestamp: &str, body: &[u8]) -> Result<(), VerifyError> {
        self.verify_at(signature, timestamp, body, self.clock.wall())
    }

    /// [`verify`](Self::verify) at the given wall time instead of the clock's.
    ///
    /// # Errors
    ///
    /// A [`VerifyError`] when the request must be rejected with `401`.
    pub fn verify_at(
        &self,
        signature: &str,
        timestamp: &str,
        body: &[u8],
        now: Wall,
    ) -> Result<(), VerifyError> {
        let signature = hex::decode::<64>(signature).ok_or(VerifyError::MalformedSignature)?;
        // The signed message is the timestamp header's text followed by the raw
        // body, with no separator. Ed25519 hashes the whole message twice, so it
        // has to be one contiguous buffer.
        // discord: developers/interactions/overview.mdx, "Validating Security
        // Request Headers" (`timestamp + body`).
        let mut message = Vec::with_capacity(timestamp.len() + body.len());
        message.extend_from_slice(timestamp.as_bytes());
        message.extend_from_slice(body);
        if !self.key.verify(&message, &signature) {
            return Err(VerifyError::BadSignature);
        }
        let signed_at = parse_unix_seconds(timestamp).ok_or(VerifyError::MalformedTimestamp)?;
        let distance = (i128::from(now.as_unix_millis()) - i128::from(signed_at.as_unix_millis()))
            .unsigned_abs();
        if distance > self.window.as_millis() {
            return Err(VerifyError::OutsideWindow { signed_at, now });
        }
        Ok(())
    }
}

impl fmt::Debug for RequestVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequestVerifier")
            .field("key", &self.key)
            .field("window", &self.window)
            .finish_non_exhaustive()
    }
}

/// Parses ASCII decimal Unix seconds; no sign, spaces or fractions.
fn parse_unix_seconds(text: &str) -> Option<Wall> {
    // 15 digits of seconds is far beyond any real date and keeps the
    // conversion to milliseconds from overflowing.
    if text.is_empty() || text.len() > 15 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let seconds: i64 = text.parse().ok()?;
    Some(Wall::from_unix_millis(seconds * 1000))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_only_plain_decimal_seconds() {
        assert_eq!(
            parse_unix_seconds("1700000000"),
            Some(Wall::from_unix_millis(1_700_000_000_000))
        );
        assert_eq!(parse_unix_seconds("0"), Some(Wall::UNIX_EPOCH));
        for bad in [
            "",
            "+1700000000",
            "-1",
            " 1",
            "1 ",
            "1.5",
            "1e9",
            "1234567890123456",
        ] {
            assert_eq!(parse_unix_seconds(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn rejects_malformed_keys_and_verifies_nothing_with_invalid_ones() {
        assert_eq!(
            PublicKey::from_hex("abcd").unwrap_err(),
            PublicKeyError::Malformed
        );
        // y = p + 1 is not a canonical point encoding (RFC 8032, section
        // 5.1.3), so no signature verifies under it.
        let mut y_equals_p_plus_one = [0xff; 32];
        y_equals_p_plus_one[0] = 0xee;
        y_equals_p_plus_one[31] = 0x7f;
        let key = PublicKey::from_bytes(y_equals_p_plus_one);
        assert!(!key.verify(b"", &[0; 64]));
        assert!(!key.verify(b"", &[0xff; 64]));
    }
}
