//! PKCE (RFC 7636): code verifiers and their S256 challenges, plus the
//! SHA-256 and base64 encodings they are built from.
//!
//! SHA-256 is written out here instead of pulled from a crypto library so
//! that this module builds on every target, `wasm32` included. It hashes a
//! verifier the caller already holds; nothing secret depends on its timing.

use std::fmt;

use rda_model::secret::Secret;

/// The number of random bytes a [`CodeVerifier`] is made from: 32 bytes
/// encode to 43 base64url characters, the shortest verifier RFC 7636 allows
/// and the length it recommends.
pub const CODE_VERIFIER_RANDOM_BYTES: usize = 32;

/// The shortest and longest code verifier (RFC 7636, section 4.1).
const VERIFIER_LEN: std::ops::RangeInclusive<usize> = 43..=128;

/// A PKCE code verifier: the secret that proves the code exchange comes from
/// whoever started the authorization.
///
/// Make one per authorization from fresh random bytes with
/// [`from_random_bytes`](Self::from_random_bytes), put its
/// [`challenge`](Self::challenge) into the authorization URL with
/// [`AuthorizationUrl::pkce`](super::AuthorizationUrl::pkce), keep the
/// verifier until the user comes back, and send it with the code exchange
/// ([`ExchangeCode::code_verifier`](super::ExchangeCode::code_verifier)).
/// Discord accepts a code exchange without the client secret when it
/// carries a verifier, which is what public clients (desktop apps, CLIs,
/// Activities) rely on.
///
/// RDA has no random number generator of its own: pass bytes from a
/// cryptographically secure source, such as the operating system's
/// (`getrandom`, `aws_lc_rs::rand::SystemRandom`, `ring::rand`). Never use
/// a fast, predictable generator such as `fastrand` here.
///
/// `Debug` hides the verifier and it is wiped from memory on drop.
///
/// # Examples
///
/// ```
/// use rda_http::oauth::CodeVerifier;
///
/// // In real code, fill these bytes from a secure random source.
/// let verifier = CodeVerifier::from_random_bytes([7; 32]);
/// assert_eq!(verifier.expose_secret().len(), 43);
/// assert_eq!(verifier.challenge().len(), 43);
/// assert_eq!(format!("{verifier:?}"), "CodeVerifier(***)");
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct CodeVerifier(Secret<String>);

impl CodeVerifier {
    /// A verifier made from `bytes`, which must come from a
    /// cryptographically secure random source: the 43-character base64url
    /// encoding of the 32 bytes.
    pub fn from_random_bytes(bytes: [u8; CODE_VERIFIER_RANDOM_BYTES]) -> Self {
        Self(Secret::new(base64url(&bytes)))
    }

    /// Wraps a verifier made elsewhere, for example one restored from the
    /// session store after the redirect.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidCodeVerifier`] unless the verifier is 43 to 128
    /// characters of `A-Z`, `a-z`, `0-9`, `-`, `.`, `_` and `~` (RFC 7636,
    /// section 4.1).
    pub fn new(verifier: impl Into<String>) -> Result<Self, InvalidCodeVerifier> {
        let verifier = Secret::new(verifier.into());
        let text = verifier.expose_secret();
        let valid = VERIFIER_LEN.contains(&text.len())
            && text.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
            });
        if valid {
            Ok(Self(verifier))
        } else {
            Err(InvalidCodeVerifier)
        }
    }

    /// The S256 code challenge: the unpadded base64url encoding of the
    /// verifier's SHA-256 digest. It is not secret; it goes into the
    /// authorization URL.
    pub fn challenge(&self) -> String {
        base64url(&sha256(self.0.expose_secret().as_bytes()))
    }

    /// The verifier in clear, to store it until the user comes back. Keep it
    /// out of logs and URLs.
    pub fn expose_secret(&self) -> &str {
        self.0.expose_secret()
    }
}

impl fmt::Debug for CodeVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CodeVerifier(***)")
    }
}

/// A text was not a valid PKCE code verifier; returned by
/// [`CodeVerifier::new`]. It never repeats the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidCodeVerifier;

impl fmt::Display for InvalidCodeVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "invalid PKCE code verifier: expected 43 to 128 characters of A-Z, a-z, 0-9, \
             `-`, `.`, `_` and `~`; make one with `CodeVerifier::from_random_bytes`",
        )
    }
}

impl std::error::Error for InvalidCodeVerifier {}

/// A `state` value for an authorization URL, made from `bytes`, which must
/// come from a cryptographically secure random source: the 22-character
/// base64url encoding of the 16 bytes (128 bits).
///
/// Store it with the user's session before redirecting and compare it with
/// the `state` of the redirect ([`Redirect::verify`](super::Redirect::verify)).
///
/// # Examples
///
/// ```
/// let state = rda_http::oauth::state_from_random_bytes([1; 16]);
/// assert_eq!(state.len(), 22);
/// ```
pub fn state_from_random_bytes(bytes: [u8; 16]) -> String {
    base64url(&bytes)
}

const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL_SAFE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Unpadded base64url (RFC 4648, section 5), as PKCE uses it.
pub(crate) fn base64url(bytes: &[u8]) -> String {
    encode(bytes, URL_SAFE, false)
}

/// Padded standard base64 (RFC 4648, section 4), as HTTP Basic
/// authentication uses it.
pub(crate) fn base64(bytes: &[u8]) -> String {
    encode(bytes, STANDARD, true)
}

fn encode(bytes: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let group = chunk
            .iter()
            .enumerate()
            .fold(0u32, |group, (index, &byte)| {
                group | u32::from(byte) << (16 - 8 * index)
            });
        // One input byte gives two output characters, two give three.
        let chars = chunk.len() + 1;
        for index in 0..4 {
            if index < chars {
                let sextet = (group >> (18 - 6 * index)) & 0x3F;
                out.push(char::from(alphabet[sextet as usize]));
            } else if pad {
                out.push('=');
            }
        }
    }
    out
}

/// The SHA-256 round constants (FIPS 180-4, section 4.2.2).
const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// The SHA-256 digest of `message` (FIPS 180-4).
pub(crate) fn sha256(message: &[u8]) -> [u8; 32] {
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    // Padding: a 1 bit, zeros, then the message length in bits, filling
    // the last block to 64 bytes.
    let mut padded = message.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    let bits = (message.len() as u64).wrapping_mul(8);
    padded.extend_from_slice(&bits.to_be_bytes());

    let (blocks, _) = padded.as_chunks::<64>();
    for block in blocks {
        let mut w = [0u32; 64];
        let (words, _) = block.as_chunks::<4>();
        for (word, bytes) in w.iter_mut().zip(words) {
            *word = u32::from_be_bytes(*bytes);
        }
        for t in 16..64 {
            let s0 = w[t - 15].rotate_right(7) ^ w[t - 15].rotate_right(18) ^ (w[t - 15] >> 3);
            let s1 = w[t - 2].rotate_right(17) ^ w[t - 2].rotate_right(19) ^ (w[t - 2] >> 10);
            w[t] = w[t - 16]
                .wrapping_add(s0)
                .wrapping_add(w[t - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for t in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choice = (e & f) ^ (!e & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(choice)
                .wrapping_add(K[t])
                .wrapping_add(w[t]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(majority);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (word, value) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *word = word.wrapping_add(value);
        }
    }

    let mut digest = [0u8; 32];
    let (chunks, _) = digest.as_chunks_mut::<4>();
    for (bytes, word) in chunks.iter_mut().zip(state) {
        bytes.copy_from_slice(&word.to_be_bytes());
    }
    digest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn sha256_matches_the_fips_test_vectors() {
        // FIPS 180-4 examples and the NIST short/long message vectors.
        let cases: [(&[u8], &str); 4] = [
            (
                b"",
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                b"abc",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
                "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            ),
            (
                &[b'a'; 1000],
                "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3",
            ),
        ];
        for (message, digest) in cases {
            assert_eq!(hex(&sha256(message)), digest, "{} bytes", message.len());
        }
        // Lengths around the padding boundary (55, 56 and 64 bytes).
        assert_eq!(
            hex(&sha256(&[b'a'; 55])),
            "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318"
        );
        assert_eq!(
            hex(&sha256(&[b'a'; 56])),
            "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a"
        );
        assert_eq!(
            hex(&sha256(&[b'a'; 64])),
            "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb"
        );
    }

    #[test]
    fn base64_matches_the_rfc_4648_vectors() {
        let cases = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ];
        for (input, output) in cases {
            assert_eq!(base64(input.as_bytes()), output);
            assert_eq!(base64url(input.as_bytes()), output.trim_end_matches('='));
        }
        assert_eq!(base64(&[0xfb, 0xff]), "+/8=");
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
    }

    #[test]
    fn verifier_and_challenge_match_rfc_7636_appendix_b() {
        let bytes = [
            116, 24, 223, 180, 151, 153, 224, 37, 79, 250, 96, 125, 216, 173, 187, 186, 22, 212,
            37, 77, 105, 214, 191, 240, 91, 88, 5, 88, 83, 132, 141, 121,
        ];
        let verifier = CodeVerifier::from_random_bytes(bytes);
        assert_eq!(
            verifier.expose_secret(),
            "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"
        );
        assert_eq!(
            verifier.challenge(),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn restored_verifiers_are_checked() {
        let valid = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(CodeVerifier::new(valid).unwrap().expose_secret(), valid);
        assert!(CodeVerifier::new("a".repeat(128)).is_ok());
        assert!(CodeVerifier::new("a~.-_".repeat(9)).is_ok());
        for invalid in [
            "a".repeat(42),
            "a".repeat(129),
            format!("{}=", "a".repeat(43)),
        ] {
            assert_eq!(CodeVerifier::new(invalid), Err(InvalidCodeVerifier));
        }
    }

    #[test]
    fn states_are_22_url_safe_characters() {
        let state = state_from_random_bytes([0xff; 16]);
        assert_eq!(state, "_____________________w");
    }
}
