//! Signing requests as Discord does, for tests.

use std::fmt;

use rda_base::time::Wall;

use super::{PublicKey, SIGNATURE_HEADER, TIMESTAMP_HEADER, backend};

/// Signs requests as Discord signs interactions and webhook events, for the
/// tests of an HTTP endpoint (feature `test-util`).
///
/// It stands for the key pair that Discord has for an application. Set the
/// endpoint up with its [`public_key`](Self::public_key), then send it
/// requests with the [`headers`](Self::headers) for their bodies.
///
/// The key is a fixed one that everybody can read in this source code, so an
/// endpoint in production must never trust it.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
///
/// use rda_base::time::{Clock, Wall};
/// use rda_rt::crypto::{RequestSigner, RequestVerifier};
/// use rda_rt::test::TestClock;
///
/// let clock = TestClock::new(Wall::from_unix_millis(1_765_000_000_000));
/// let signer = RequestSigner::new();
/// let verifier = RequestVerifier::new(signer.public_key(), Arc::new(clock.clone()));
///
/// let body = br#"{"type":1}"#;
/// let [(_, signature), (_, timestamp)] = signer.headers(clock.wall(), body);
/// assert!(verifier.verify(&signature, &timestamp, body).is_ok());
/// assert!(verifier.verify(&signature, &timestamp, b"{}").is_err());
/// ```
#[derive(Clone)]
pub struct RequestSigner {
    seed: [u8; 32],
}

impl RequestSigner {
    /// The signer with the fixed test key.
    #[must_use]
    pub const fn new() -> Self {
        Self::from_seed([42; 32])
    }

    /// A signer with the key pair of `seed`, any 32 bytes: for a second
    /// application, or to see that an endpoint refuses the wrong key.
    #[must_use]
    pub const fn from_seed(seed: [u8; 32]) -> Self {
        Self { seed }
    }

    /// The public key to give to the endpoint, in place of the one from the
    /// Developer Portal.
    #[must_use]
    pub fn public_key(&self) -> PublicKey {
        PublicKey::from_bytes(backend::sign_ed25519(&self.seed, b"").0)
    }

    /// The value of the signature header for `body`, sent with the text
    /// `timestamp` as the timestamp header. [`headers`](Self::headers) makes
    /// both; this is for a timestamp that is wrong on purpose.
    #[must_use]
    pub fn sign(&self, timestamp: &str, body: &[u8]) -> String {
        // discord: developers/interactions/overview.mdx, "Validating Security
        // Request Headers" (`timestamp + body`).
        let message = [timestamp.as_bytes(), body].concat();
        let (_, signature) = backend::sign_ed25519(&self.seed, &message);
        signature.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// The names and values of the two headers Discord sends with `body` at
    /// the time `now`: first the [signature](SIGNATURE_HEADER), then the
    /// [timestamp](TIMESTAMP_HEADER).
    ///
    /// An endpoint refuses a request whose time is too far from its own
    /// clock, so give it the time of the clock the endpoint has.
    #[must_use]
    pub fn headers(&self, now: Wall, body: &[u8]) -> [(&'static str, String); 2] {
        let timestamp = now.as_unix_millis().div_euclid(1000).to_string();
        [
            (SIGNATURE_HEADER, self.sign(&timestamp, body)),
            (TIMESTAMP_HEADER, timestamp),
        ]
    }
}

impl Default for RequestSigner {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for RequestSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequestSigner")
            .field("public_key", &self.public_key())
            .finish_non_exhaustive()
    }
}
