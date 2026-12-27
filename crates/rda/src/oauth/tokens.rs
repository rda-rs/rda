//! User tokens at rest: the [`TokenStore`] trait and its encrypted,
//! store-backed implementation.

use std::fmt;
use std::sync::Arc;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_base::time::Wall;
use rda_http::oauth::{AccessToken, RefreshToken, ScopeSet, TokenGrant};
use rda_model::id::{ApplicationId, UserId};
use rda_model::secret::Secret;
use rda_rt::crypto::{AEAD_KEY_LEN, AeadKey};
use rda_store::{Expect, Kv};

use super::OAuthError;
use super::codec::{Reader, Writer};
use crate::store::Store;

/// The format version of an encrypted token record.
const TOKEN_V1: u8 = 1;

/// Keeps one OAuth2 token per user, with a version for compare-and-set
/// writes.
///
/// [`KvTokenStore`] is the implementation for the bot's [`Store`]; write
/// your own to keep tokens elsewhere, such as in your database next to
/// the user, or behind a key management service. Whatever the backend,
/// keep the tokens encrypted: they act as the user.
///
/// Versions work like [`Kv`] versions: every write returns a new one that
/// is never reused, and a write or delete with [`Expect::Version`]
/// succeeds only if nobody wrote in between. The refresh logic relies on
/// it to never overwrite a newer token with an older one.
pub trait TokenStore: MaybeSend + MaybeSync + 'static {
    /// The stored token of `user`, or `None` when there is none.
    ///
    /// # Errors
    ///
    /// [`OAuthError::Store`] when the backend fails,
    /// [`OAuthError::Decrypt`] when the record cannot be decrypted (another
    /// key, or changed), [`OAuthError::Corrupt`] when it is unreadable.
    fn load(&self, user: UserId) -> BoxFuture<'_, Result<Option<StoredToken>, OAuthError>>;

    /// Stores `token` for `user` if `expect` holds and returns the new
    /// version.
    ///
    /// # Errors
    ///
    /// [`OAuthError::Store`] with a
    /// [conflict](rda_store::StoreErrorKind::Conflict) when `expect` does
    /// not hold (nothing is written), or another error when the backend or
    /// the encryption fails.
    fn save<'a>(
        &'a self,
        user: UserId,
        token: &'a TokenGrant,
        expect: Expect,
    ) -> BoxFuture<'a, Result<u64, OAuthError>>;

    /// Deletes the token of `user` if `expect` holds; returns whether one
    /// was removed.
    ///
    /// # Errors
    ///
    /// [`OAuthError::Store`] with a conflict when `expect` does not hold,
    /// or another error when the backend fails.
    fn delete(&self, user: UserId, expect: Expect) -> BoxFuture<'_, Result<bool, OAuthError>>;
}

/// A token read from a [`TokenStore`], with the version to pass to a
/// conditional write.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct StoredToken {
    /// The token. `Debug` hides its secrets.
    pub token: TokenGrant,
    /// The version of the record, for [`Expect::Version`].
    pub version: u64,
}

impl StoredToken {
    /// A stored `token` at `version`; for [`TokenStore`] implementations.
    pub fn new(token: TokenGrant, version: u64) -> Self {
        Self { token, version }
    }
}

/// The key that encrypts stored user tokens: 256 bits for AES-256-GCM,
/// with a one-byte ID for rotation.
///
/// Make a key once with `openssl rand -base64 32`, keep it with the bot's
/// other secrets, and load it with [`from_env`](Self::from_env). Losing it
/// loses every stored token (users authorize again); leaking it, together
/// with the store's content, leaks them.
///
/// To rotate, give the new key a new [`id`](Self::id), make it the
/// current key and pass the old one to
/// [`KvTokenStore::previous_key`]: old records stay readable and are
/// written under the new key at their next refresh.
///
/// `Debug` shows only the ID.
pub struct TokenKey {
    id: u8,
    key: AeadKey,
}

impl TokenKey {
    /// The key made of 32 secret random bytes, with ID 1.
    pub fn new(bytes: &[u8; AEAD_KEY_LEN]) -> Self {
        Self {
            id: 1,
            key: AeadKey::new(bytes),
        }
    }

    /// The key in base64 `text` (standard or URL-safe alphabet, padding
    /// optional, surrounding whitespace ignored), with ID 1.
    ///
    /// # Errors
    ///
    /// [`TokenKeyError::Invalid`] when `text` is not base64 of exactly 32
    /// bytes. The error never contains the text.
    pub fn from_base64(text: &str) -> Result<Self, TokenKeyError> {
        let text: String = text
            .trim()
            .trim_end_matches('=')
            .chars()
            .map(|c| match c {
                '+' => '-',
                '/' => '_',
                c => c,
            })
            .collect();
        let bytes = Secret::new(crate::base64url::decode(&text).unwrap_or_default());
        let bytes: &[u8; AEAD_KEY_LEN] =
            bytes
                .expose_secret()
                .as_slice()
                .try_into()
                .map_err(|_| TokenKeyError::Invalid {
                    source: "the given text".to_owned(),
                })?;
        Ok(Self::new(bytes))
    }

    /// The key in base64 in the environment variable `variable`, with ID 1
    /// (see [`from_base64`](Self::from_base64)).
    ///
    /// # Errors
    ///
    /// [`TokenKeyError::Missing`] when the variable is unset or empty,
    /// [`TokenKeyError::Invalid`] when it is not base64 of 32 bytes.
    pub fn from_env(variable: &str) -> Result<Self, TokenKeyError> {
        let value = Secret::new(std::env::var(variable).unwrap_or_default());
        if value.expose_secret().trim().is_empty() {
            return Err(TokenKeyError::Missing {
                variable: variable.to_owned(),
            });
        }
        Self::from_base64(value.expose_secret()).map_err(|_| TokenKeyError::Invalid {
            source: variable.to_owned(),
        })
    }

    /// Sets the key's ID, stored with every record it encrypts so the
    /// right key is found after a rotation. 1 by default.
    #[must_use]
    pub fn id(mut self, id: u8) -> Self {
        self.id = id;
        self
    }

    /// The key's ID.
    pub fn key_id(&self) -> u8 {
        self.id
    }
}

impl fmt::Debug for TokenKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenKey")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// Why a [`TokenKey`] could not be loaded.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TokenKeyError {
    /// The environment variable is unset or empty.
    #[non_exhaustive]
    Missing {
        /// The variable.
        variable: String,
    },
    /// The value is not base64 of exactly 32 bytes.
    #[non_exhaustive]
    Invalid {
        /// Where the value came from: the variable, or "the given text".
        source: String,
    },
}

impl fmt::Display for TokenKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing { variable } => write!(
                f,
                "no OAuth2 token key: set {variable} to 32 random bytes in base64, such as the \
                 output of `openssl rand -base64 32`"
            ),
            Self::Invalid { source } => write!(
                f,
                "the OAuth2 token key in {source} is not 32 bytes in base64; make one with \
                 `openssl rand -base64 32`"
            ),
        }
    }
}

impl std::error::Error for TokenKeyError {}

/// A [`TokenStore`] in the bot's [`Store`], with every token encrypted
/// (AES-256-GCM) under a [`TokenKey`].
///
/// Each user's token is one record under
/// `rda:oauth:{application}:token:{user}`. The record is bound to that
/// key: copied to another user's key, it fails to decrypt. It starts with
/// a format version and the key ID, so the format and the key can change
/// without breaking stored records.
///
/// What is stored: the access and refresh tokens, the granted scopes and
/// the expiry. The webhook of a `webhook.incoming` authorization and the
/// guild of a bot authorization are not kept; read them from the
/// [`Grant`](super::Grant).
pub struct KvTokenStore {
    kv: Arc<dyn Kv>,
    application: ApplicationId,
    key: TokenKey,
    previous: Vec<TokenKey>,
}

impl KvTokenStore {
    /// A token store for the application `application` in `store`, that
    /// encrypts with `key`.
    pub fn new(store: &Store, application: ApplicationId, key: TokenKey) -> Self {
        Self {
            kv: Arc::clone(store.kv()),
            application,
            key,
            previous: Vec::new(),
        }
    }

    /// Adds a key that is no longer used for writing but still decrypts
    /// the records written under it, after a rotation.
    ///
    /// Give each key an [ID](TokenKey::id) of its own, so a record names
    /// the key it needs. Keys with the same ID work too: each of them is
    /// tried, the current one first.
    #[must_use]
    pub fn previous_key(mut self, key: TokenKey) -> Self {
        self.previous.push(key);
        self
    }

    fn record_key(&self, user: UserId) -> String {
        format!("rda:oauth:{}:token:{}", self.application.get(), user.get())
    }

    /// The keys with the ID `id`: more than one when a rotation did not
    /// give the new key another ID.
    fn keys_by_id(&self, id: u8) -> impl Iterator<Item = &TokenKey> {
        std::iter::once(&self.key)
            .chain(&self.previous)
            .filter(move |key| key.id == id)
    }

    fn seal(&self, record_key: &str, token: &TokenGrant) -> Result<Vec<u8>, OAuthError> {
        let mut plain = Writer::default();
        plain.bytes(token.access_token().expose_secret().as_bytes());
        plain.optional(
            token
                .refresh_token()
                .map(|refresh| refresh.expose_secret().as_bytes()),
        );
        plain.bytes(token.scopes().to_string().as_bytes());
        plain.i64(token.expires_at().as_unix_millis());
        let plain = Secret::new(plain.0);
        let sealed = self
            .key
            .key
            .seal(&aad(self.key.id, record_key), plain.expose_secret())
            .map_err(|_| OAuthError::Encrypt)?;
        let mut record = Writer::new(TOKEN_V1);
        record.u8(self.key.id);
        record.0.extend_from_slice(&sealed);
        Ok(record.0)
    }

    fn open(
        &self,
        record_key: &str,
        record: &[u8],
        user: UserId,
    ) -> Result<TokenGrant, OAuthError> {
        let Some((&[version, key_id], sealed)) = record.split_first_chunk::<2>() else {
            return Err(OAuthError::Corrupt("user token"));
        };
        if version != TOKEN_V1 {
            return Err(OAuthError::Corrupt("user token"));
        }
        let aad = aad(key_id, record_key);
        let plain = self
            .keys_by_id(key_id)
            .find_map(|key| key.key.open(&aad, sealed).ok())
            .map(Secret::new)
            .ok_or(OAuthError::Decrypt { user })?;
        decode(plain.expose_secret()).ok_or(OAuthError::Corrupt("user token"))
    }
}

/// The associated data of a record: its format, key ID and store key.
fn aad(key_id: u8, record_key: &str) -> Vec<u8> {
    let mut aad = b"rda-oauth-token".to_vec();
    aad.extend_from_slice(&[TOKEN_V1, key_id]);
    aad.extend_from_slice(record_key.as_bytes());
    aad
}

fn decode(plain: &[u8]) -> Option<TokenGrant> {
    let mut reader = Reader::new(plain);
    let access = AccessToken::new(reader.string()?);
    let refresh = reader.optional_string()?.map(RefreshToken::new);
    let scopes = ScopeSet::parse(&reader.string()?);
    let expires_at = Wall::from_unix_millis(reader.i64()?);
    Some(TokenGrant::new(access, refresh, scopes, expires_at))
}

impl TokenStore for KvTokenStore {
    fn load(&self, user: UserId) -> BoxFuture<'_, Result<Option<StoredToken>, OAuthError>> {
        Box::pin(async move {
            let key = self.record_key(user);
            let Some(entry) = self.kv.get(&key).await? else {
                return Ok(None);
            };
            let token = self.open(&key, &entry.value, user)?;
            Ok(Some(StoredToken::new(token, entry.version)))
        })
    }

    fn save<'a>(
        &'a self,
        user: UserId,
        token: &'a TokenGrant,
        expect: Expect,
    ) -> BoxFuture<'a, Result<u64, OAuthError>> {
        Box::pin(async move {
            let key = self.record_key(user);
            let record = self.seal(&key, token)?;
            Ok(self.kv.put(&key, record, None, expect).await?)
        })
    }

    fn delete(&self, user: UserId, expect: Expect) -> BoxFuture<'_, Result<bool, OAuthError>> {
        Box::pin(async move { Ok(self.kv.delete(&self.record_key(user), expect).await?) })
    }
}

impl fmt::Debug for KvTokenStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KvTokenStore")
            .field("application", &self.application)
            .field("key", &self.key)
            .field("previous", &self.previous)
            .finish_non_exhaustive()
    }
}
