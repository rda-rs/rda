//! HMAC-signed custom IDs with an optional expiry.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use rda_base::time::{Clock, Wall};

use super::{backend, constant_time_eq};

/// The longest custom ID Discord accepts on a component, in characters.
// discord: developers/components/reference.mdx, "custom_id" ("a string of 1
// to 100 characters").
pub const MAX_CUSTOM_ID_LEN: usize = 100;

/// Characters a signature adds to the body: the `~` separator, one key ID
/// character and an 11-character tag.
pub const SIGNATURE_LEN: usize = 13;

/// Characters an expiry adds on top of [`SIGNATURE_LEN`].
pub const EXPIRY_LEN: usize = 5;

/// The longest body that can be signed without an expiry: 100 − 13 = 87.
pub const MAX_BODY_LEN: usize = MAX_CUSTOM_ID_LEN - SIGNATURE_LEN;

/// The longest body that can be signed with an expiry: 100 − 13 − 5 = 82.
pub const MAX_BODY_LEN_WITH_EXPIRY: usize = MAX_BODY_LEN - EXPIRY_LEN;

/// The shortest secret [`SigningKey::new`] accepts, in bytes (the size of an
/// HMAC-SHA256 output).
pub const MIN_SECRET_LEN: usize = 32;

/// 2015-01-01T00:00:00Z, the Discord epoch, in Unix milliseconds.
// discord: developers/reference.mdx, "Snowflakes" (DISCORD_EPOCH).
const DISCORD_EPOCH_MILLIS: i64 = 1_420_070_400_000;
const MINUTE_MILLIS: i64 = 60_000;
/// Expiry minutes are 30 bits: five base64url characters.
const MAX_EXPIRY_MINUTES: i64 = (1 << 30) - 1;
const TAG_LEN: usize = 11;
/// Separates the purpose of this MAC from any other use of the same key.
const DOMAIN: &[u8] = b"rda signed custom id v1\0";
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// One HMAC-SHA256 key for [`CustomIdSigner`], with the one-character ID that
/// names it inside signed IDs.
///
/// The ID lets a signer pick the right key after a rotation: give each new
/// key a different ID from the one it replaces. IDs are base64url
/// characters: `A`–`Z`, `a`–`z`, `0`–`9`, `-` and `_`.
///
/// The secret is copied into the crypto library and never shown by `Debug`.
#[derive(Clone)]
pub struct SigningKey {
    id: u8,
    key: backend::HmacKey,
}

impl SigningKey {
    /// A key named `id` with the given secret.
    ///
    /// Use at least [`MIN_SECRET_LEN`] bytes from a secure random source,
    /// kept out of the source code (an environment variable or a secret
    /// store). Every process of the bot must use the same keys.
    ///
    /// # Errors
    ///
    /// [`SigningKeyError::InvalidId`] when `id` is not a base64url character,
    /// [`SigningKeyError::SecretTooShort`] when `secret` is shorter than
    /// [`MIN_SECRET_LEN`].
    pub fn new(id: char, secret: &[u8]) -> Result<Self, SigningKeyError> {
        if !id.is_ascii() || !ALPHABET.contains(&(id as u8)) {
            return Err(SigningKeyError::InvalidId(id));
        }
        if secret.len() < MIN_SECRET_LEN {
            return Err(SigningKeyError::SecretTooShort { len: secret.len() });
        }
        Ok(Self {
            id: id as u8,
            key: backend::HmacKey::new(secret),
        })
    }

    /// The key's ID character.
    #[must_use]
    pub fn id(&self) -> char {
        char::from(self.id)
    }
}

impl fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SigningKey")
            .field("id", &self.id())
            .finish_non_exhaustive()
    }
}

/// Why a [`SigningKey`] or key set could not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SigningKeyError {
    /// The key ID is not a base64url character.
    InvalidId(char),
    /// The secret has fewer than [`MIN_SECRET_LEN`] bytes.
    #[non_exhaustive]
    SecretTooShort {
        /// The secret's length in bytes.
        len: usize,
    },
    /// The previous key has the same ID as the current one, so signed IDs
    /// could not tell them apart.
    DuplicateId(char),
}

impl fmt::Display for SigningKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidId(id) => write!(
                f,
                "signing key ID {id:?} is not allowed; use one of A-Z, a-z, 0-9, '-' or '_'"
            ),
            Self::SecretTooShort { len } => write!(
                f,
                "signing key secret has {len} bytes; use at least {MIN_SECRET_LEN} random bytes"
            ),
            Self::DuplicateId(id) => write!(
                f,
                "the previous signing key reuses ID {id:?}; give the new key a different ID"
            ),
        }
    }
}

impl std::error::Error for SigningKeyError {}

/// Why [`CustomIdSigner::sign`] refused a body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SignError {
    /// The signed ID would be longer than [`MAX_CUSTOM_ID_LEN`]. `len` and
    /// `max` count the body only.
    #[non_exhaustive]
    TooLong {
        /// The body's length.
        len: usize,
        /// The longest body that fits ([`MAX_BODY_LEN`] or
        /// [`MAX_BODY_LEN_WITH_EXPIRY`]).
        max: usize,
    },
    /// The expiry is before 2015 or after the year 4056, which the
    /// 30-bit minute counter cannot hold.
    ExpiryOutOfRange,
}

impl fmt::Display for SignError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLong { len, max } => write!(
                f,
                "the custom ID body has {len} characters but at most {max} fit next to the \
                 signature; shorten it or keep the state elsewhere"
            ),
            Self::ExpiryOutOfRange => {
                f.write_str("the custom ID expiry must be between 2015 and the year 4056")
            }
        }
    }
}

impl std::error::Error for SignError {}

/// Why a custom ID failed [`CustomIdSigner::verify`].
///
/// None of these may run the component's handler; show the user that the
/// component is no longer valid instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SignedIdError {
    /// The ID does not have the shape of a signed ID.
    Malformed,
    /// The ID names a key this signer does not have, or a previous key past
    /// its retirement time.
    UnknownKey,
    /// The tag does not match: the ID was altered or made up, or signed for
    /// another context.
    BadSignature,
    /// The tag is valid but the ID expired at `at`.
    #[non_exhaustive]
    Expired {
        /// When the ID stopped being valid.
        at: Wall,
    },
}

impl fmt::Display for SignedIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Malformed => "the custom ID is not a signed ID",
            Self::UnknownKey => "the custom ID was signed with an unknown or retired key",
            Self::BadSignature => "the custom ID signature is invalid",
            Self::Expired { .. } => "the custom ID has expired",
        })
    }
}

impl std::error::Error for SignedIdError {}

/// A custom ID that passed [`CustomIdSigner::verify`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct VerifiedId<'a> {
    /// The body that was signed, as given to [`CustomIdSigner::sign`].
    pub body: &'a str,
    /// When the ID expires, if it was signed with an expiry.
    pub expires_at: Option<Wall>,
    /// The ID of the key that signed it.
    pub key_id: char,
}

/// Signs custom IDs so that a component interaction can prove the ID came
/// from this bot, optionally only until an expiry.
///
/// A signed ID is the body followed by `~`, the key ID, an 11-character tag
/// and, with an expiry, 5 more characters:
///
/// ```text
/// ban:80351110224678912~Ab3dE-fGh_iJ      no expiry: body + 13
/// ban:80351110224678912~Ab3dE-fGh_iJAaZ09 expiry:    body + 18
/// ```
///
/// The tag is HMAC-SHA256 truncated to 64 bits, over the key ID, the expiry,
/// the body and a caller-chosen `context`. The context is not stored in the
/// ID: pass the same bytes to [`verify`](Self::verify), for example the
/// application ID, guild ID or the ID of the user allowed to click, and an ID
/// copied to another guild or user fails. The body can hold any text,
/// including `~`. Expiries have one-minute resolution, rounded up.
///
/// **Budget.** Discord allows [`MAX_CUSTOM_ID_LEN`] (100) characters, so the
/// body may have up to [`MAX_BODY_LEN`] (87) characters, or
/// [`MAX_BODY_LEN_WITH_EXPIRY`] (82) with an expiry. Lengths are counted in
/// UTF-16 units, which is never less than the number of characters.
///
/// **Rotation.** The current key signs. A previous key, set with
/// [`with_previous`](Self::with_previous), only verifies, until its optional
/// retirement time. Roll out a new current key with the old one as previous,
/// and drop the previous key once the IDs it signed are gone (after the
/// longest expiry in use).
///
/// Signing does not hide the body; never put secrets in a custom ID.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
/// use rda_base::time::mins;
/// use rda_rt::crypto::{CustomIdSigner, SigningKey};
/// use rda_rt::tokio::RealClock;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// # let rt = tokio::runtime::Builder::new_current_thread().enable_time().build()?;
/// # let _guard = rt.enter();
/// let key = SigningKey::new('A', b"0123456789abcdef0123456789abcdef")?;
/// let signer = CustomIdSigner::new(key, Arc::new(RealClock::new()));
///
/// let guild = 81384788765712384_u64.to_be_bytes();
/// let id = signer.sign("ban:80351110224678912", &guild, Some(mins(15)))?;
/// assert!(id.len() <= 100);
///
/// let verified = signer.verify(&id, &guild)?;
/// assert_eq!(verified.body, "ban:80351110224678912");
/// assert!(signer.verify(&id, b"another guild").is_err());
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct CustomIdSigner {
    current: SigningKey,
    previous: Option<(SigningKey, Option<Wall>)>,
    clock: Arc<dyn Clock>,
}

impl CustomIdSigner {
    /// A signer that signs and verifies with `current`, reading the time for
    /// expiries from `clock`.
    #[must_use]
    pub fn new(current: SigningKey, clock: Arc<dyn Clock>) -> Self {
        Self {
            current,
            previous: None,
            clock,
        }
    }

    /// Also accepts IDs signed with `previous`, until `retire_at` if given.
    ///
    /// # Errors
    ///
    /// [`SigningKeyError::DuplicateId`] when `previous` has the current key's
    /// ID.
    pub fn with_previous(
        mut self,
        previous: SigningKey,
        retire_at: Option<Wall>,
    ) -> Result<Self, SigningKeyError> {
        if previous.id == self.current.id {
            return Err(SigningKeyError::DuplicateId(previous.id()));
        }
        self.previous = Some((previous, retire_at));
        Ok(self)
    }

    /// Signs `body` for `context`, valid for `ttl` from now, or without
    /// expiry for `None`.
    ///
    /// # Errors
    ///
    /// [`SignError::TooLong`] when the body does not fit the budget,
    /// [`SignError::ExpiryOutOfRange`] when the expiry cannot be encoded.
    pub fn sign(
        &self,
        body: &str,
        context: &[u8],
        ttl: Option<Duration>,
    ) -> Result<String, SignError> {
        let expires_at = ttl.map(|ttl| self.clock.wall().saturating_add(ttl));
        self.sign_until(body, context, expires_at)
    }

    /// Signs `body` for `context`, valid until `expires_at` (rounded up to the
    /// next whole minute), or without expiry for `None`.
    ///
    /// # Errors
    ///
    /// [`SignError::TooLong`] when the body does not fit the budget,
    /// [`SignError::ExpiryOutOfRange`] when the expiry cannot be encoded.
    pub fn sign_until(
        &self,
        body: &str,
        context: &[u8],
        expires_at: Option<Wall>,
    ) -> Result<String, SignError> {
        let max = if expires_at.is_some() {
            MAX_BODY_LEN_WITH_EXPIRY
        } else {
            MAX_BODY_LEN
        };
        let len = body.encode_utf16().count();
        if len > max {
            return Err(SignError::TooLong { len, max });
        }
        let minutes = expires_at.map(expiry_minutes).transpose()?;
        let mut id = String::with_capacity(body.len() + SIGNATURE_LEN + EXPIRY_LEN);
        id.push_str(body);
        id.push('~');
        id.push(self.current.id());
        push_tag(&mut id, &self.current, context, minutes, body);
        if let Some(minutes) = minutes {
            push_sextets(&mut id, u128::from(minutes), EXPIRY_LEN);
        }
        Ok(id)
    }

    /// Checks a signed ID for `context` at the clock's current wall time and
    /// returns its body.
    ///
    /// # Errors
    ///
    /// A [`SignedIdError`] saying why the ID must not be trusted.
    pub fn verify<'a>(
        &self,
        custom_id: &'a str,
        context: &[u8],
    ) -> Result<VerifiedId<'a>, SignedIdError> {
        self.verify_at(custom_id, context, self.clock.wall())
    }

    /// [`verify`](Self::verify) at the given wall time instead of the clock's.
    ///
    /// The tag is checked in constant time before the expiry is looked at,
    /// so an altered expiry reports [`SignedIdError::BadSignature`].
    ///
    /// # Errors
    ///
    /// A [`SignedIdError`] saying why the ID must not be trusted.
    pub fn verify_at<'a>(
        &self,
        custom_id: &'a str,
        context: &[u8],
        now: Wall,
    ) -> Result<VerifiedId<'a>, SignedIdError> {
        // The suffix never contains `~`, so the last one ends the body.
        let (body, suffix) = custom_id.rsplit_once('~').ok_or(SignedIdError::Malformed)?;
        let suffix = suffix.as_bytes();
        let minutes = match suffix.len() {
            n if n == 1 + TAG_LEN => None,
            n if n == 1 + TAG_LEN + EXPIRY_LEN => {
                let value = read_sextets(&suffix[1 + TAG_LEN..]).ok_or(SignedIdError::Malformed)?;
                Some(value as u32)
            }
            _ => return Err(SignedIdError::Malformed),
        };
        let tag = &suffix[1..=TAG_LEN];
        if read_sextets(&suffix[..=TAG_LEN]).is_none() {
            return Err(SignedIdError::Malformed);
        }
        let key = self.key_for(suffix[0], now)?;
        let mut expected = String::with_capacity(TAG_LEN);
        push_tag(&mut expected, key, context, minutes, body);
        // Comparing the encoded text also rejects non-canonical encodings of
        // the last character.
        if !constant_time_eq(expected.as_bytes(), tag) {
            return Err(SignedIdError::BadSignature);
        }
        let expires_at = minutes.map(|minutes| {
            Wall::from_unix_millis(DISCORD_EPOCH_MILLIS + i64::from(minutes) * MINUTE_MILLIS)
        });
        if let Some(at) = expires_at
            && now >= at
        {
            return Err(SignedIdError::Expired { at });
        }
        Ok(VerifiedId {
            body,
            expires_at,
            key_id: char::from(key.id),
        })
    }

    /// The key named `id`, if it may verify at `now`.
    fn key_for(&self, id: u8, now: Wall) -> Result<&SigningKey, SignedIdError> {
        if id == self.current.id {
            return Ok(&self.current);
        }
        match &self.previous {
            Some((key, retire_at)) if key.id == id && retire_at.is_none_or(|at| now < at) => {
                Ok(key)
            }
            _ => Err(SignedIdError::UnknownKey),
        }
    }
}

impl fmt::Debug for CustomIdSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CustomIdSigner")
            .field("current", &self.current)
            .field("previous", &self.previous)
            .finish_non_exhaustive()
    }
}

/// Whole minutes from the Discord epoch to `at`, rounded up.
fn expiry_minutes(at: Wall) -> Result<u32, SignError> {
    let millis = at
        .as_unix_millis()
        .checked_sub(DISCORD_EPOCH_MILLIS)
        .and_then(|millis| u64::try_from(millis).ok())
        .ok_or(SignError::ExpiryOutOfRange)?;
    u32::try_from(millis.div_ceil(MINUTE_MILLIS as u64))
        .ok()
        .filter(|&minutes| i64::from(minutes) <= MAX_EXPIRY_MINUTES)
        .ok_or(SignError::ExpiryOutOfRange)
}

/// Appends the 11-character tag for one ID.
///
/// The MAC input is unambiguous: a domain label, the context with its length,
/// the key ID, an expiry flag with the expiry, then the body to the end.
fn push_tag(out: &mut String, key: &SigningKey, context: &[u8], minutes: Option<u32>, body: &str) {
    let length = (context.len() as u64).to_be_bytes();
    let minutes = minutes.map(u32::to_be_bytes);
    let (flag, expiry): (&[u8], &[u8]) = match &minutes {
        Some(minutes) => (&[1], minutes),
        None => (&[0], &[]),
    };
    let tag = key.key.tag(&[
        DOMAIN,
        &length,
        context,
        &[key.id],
        flag,
        expiry,
        body.as_bytes(),
    ]);
    let mut first = [0; 8];
    first.copy_from_slice(&tag[..8]);
    // 64 bits in 11 characters (66 bits): the last two bits are zero.
    push_sextets(out, u128::from(u64::from_be_bytes(first)) << 2, TAG_LEN);
}

/// Appends the low `count * 6` bits of `value` as base64url, most significant
/// first.
fn push_sextets(out: &mut String, value: u128, count: usize) {
    for i in (0..count).rev() {
        out.push(char::from(ALPHABET[((value >> (6 * i)) & 0x3f) as usize]));
    }
}

/// Reads base64url characters as one big-endian number (at most 21).
fn read_sextets(text: &[u8]) -> Option<u128> {
    text.iter().try_fold(0u128, |value, &byte| {
        let digit = ALPHABET.iter().position(|&c| c == byte)?;
        Some((value << 6) | digit as u128)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_constants_add_up() {
        assert_eq!(MAX_BODY_LEN + SIGNATURE_LEN, MAX_CUSTOM_ID_LEN);
        assert_eq!(
            MAX_BODY_LEN_WITH_EXPIRY + SIGNATURE_LEN + EXPIRY_LEN,
            MAX_CUSTOM_ID_LEN
        );
        // 30 bits of minutes is five characters.
        assert_eq!(MAX_EXPIRY_MINUTES as u128, (1 << (6 * EXPIRY_LEN)) - 1);
    }

    #[test]
    fn sextets_round_trip() {
        let mut text = String::new();
        push_sextets(&mut text, 0x3fff_ffff, EXPIRY_LEN);
        assert_eq!(text, "_____");
        assert_eq!(read_sextets(text.as_bytes()), Some(0x3fff_ffff));
        assert_eq!(read_sextets(b"AAAAB"), Some(1));
        assert_eq!(read_sextets(b"AA=AB"), None);
    }

    #[test]
    fn expiry_minutes_round_up_and_stay_in_range() {
        let at = |millis| Wall::from_unix_millis(DISCORD_EPOCH_MILLIS + millis);
        assert_eq!(expiry_minutes(at(0)), Ok(0));
        assert_eq!(expiry_minutes(at(1)), Ok(1));
        assert_eq!(expiry_minutes(at(MINUTE_MILLIS)), Ok(1));
        assert_eq!(expiry_minutes(at(-1)), Err(SignError::ExpiryOutOfRange));
        let last = MAX_EXPIRY_MINUTES * MINUTE_MILLIS;
        assert_eq!(expiry_minutes(at(last)), Ok(MAX_EXPIRY_MINUTES as u32));
        assert_eq!(
            expiry_minutes(at(last + 1)),
            Err(SignError::ExpiryOutOfRange)
        );
        assert_eq!(
            expiry_minutes(Wall::from_unix_millis(i64::MIN)),
            Err(SignError::ExpiryOutOfRange)
        );
    }
}
