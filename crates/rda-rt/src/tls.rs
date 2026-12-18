//! TLS for RDA's connections: one rustls client configuration with an
//! explicitly chosen crypto provider.
//!
//! Every crate of RDA that opens a TLS connection (REST, the gateway,
//! voice, Lavalink, the stores) takes its configuration from here, so the
//! provider is chosen in one place and never from rustls's process-wide
//! default. That default is ambiguous when more than one provider is
//! compiled into rustls, and rustls then panics at the first connection;
//! a configuration with an explicit provider is never ambiguous.
//!
//! # Backends
//!
//! Two crypto libraries can back TLS, chosen with features:
//!
//! | Feature | Library | Needs |
//! |---|---|---|
//! | `tls-aws-lc` | [aws-lc-rs](https://docs.rs/aws-lc-rs) | a C compiler (on Windows, the Visual Studio build tools); compiles the aws-lc library |
//! | `tls-ring` | [ring](https://docs.rs/ring) | a C compiler for ring's small C and assembly parts only; builds much faster |
//!
//! Features are additive, so both can be on at once (for example when two
//! dependencies ask for different ones). Then aws-lc-rs is used: the
//! precedence is `tls-aws-lc` over `tls-ring`, always, whatever enabled
//! them. With neither, [`TlsBackend::selected`] is `None` and setting up
//! a connection fails with [`TlsError`].
//!
//! Certificates are checked with the operating system's verifier
//! (`rustls-platform-verifier`); verification cannot be turned off.

use std::fmt;
use std::sync::Arc;

/// A crypto library that backs TLS (and, on native targets,
/// [`crypto`](mod@crate::crypto)).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TlsBackend {
    /// aws-lc-rs (feature `tls-aws-lc`), the default.
    AwsLc,
    /// ring (feature `tls-ring`), used when `tls-aws-lc` is off. ring
    /// has no post-quantum key exchange, so connections use classical
    /// key exchange only (aws-lc-rs adds the X25519MLKEM768 hybrid).
    Ring,
}

impl TlsBackend {
    /// The backend this build uses: [`AwsLc`](Self::AwsLc) when the
    /// feature `tls-aws-lc` is on (whether or not `tls-ring` is too),
    /// [`Ring`](Self::Ring) when only `tls-ring` is, and `None` when
    /// neither is.
    #[must_use]
    pub const fn selected() -> Option<Self> {
        if cfg!(feature = "tls-aws-lc") {
            Some(Self::AwsLc)
        } else if cfg!(feature = "tls-ring") {
            Some(Self::Ring)
        } else {
            None
        }
    }

    /// The backend's feature name: `tls-aws-lc` or `tls-ring`.
    #[must_use]
    pub const fn feature(self) -> &'static str {
        match self {
            Self::AwsLc => "tls-aws-lc",
            Self::Ring => "tls-ring",
        }
    }

    /// Whether more than one backend is compiled into rustls by this
    /// build's features, so that rustls cannot pick a process-wide
    /// default by itself. RDA's own connections are not affected (they
    /// name their provider); a library that relies on the process-wide
    /// default needs one installed first.
    #[must_use]
    pub const fn ambiguous() -> bool {
        cfg!(all(feature = "tls-aws-lc", feature = "tls-ring"))
    }
}

impl fmt::Display for TlsBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::AwsLc => "aws-lc-rs",
            Self::Ring => "ring",
        })
    }
}

/// Why a TLS configuration could not be set up.
#[derive(Debug)]
pub struct TlsError {
    message: &'static str,
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl TlsError {
    fn no_backend() -> Self {
        Self {
            message: "no TLS backend is compiled in: enable the feature `tls-aws-lc` (the \
                      default of `rda`) or `tls-ring`",
            source: None,
        }
    }

    fn setup(source: rustls::Error) -> Self {
        Self {
            message: "cannot set up TLS (the operating system's certificate verifier or the \
                      protocol versions failed)",
            source: Some(Box::new(source)),
        }
    }

    /// Whether the error is that no backend is compiled in (rather than a
    /// failure of the verifier).
    #[must_use]
    pub fn is_no_backend(&self) -> bool {
        self.source.is_none()
    }
}

impl fmt::Display for TlsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message)
    }
}

impl std::error::Error for TlsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &(dyn std::error::Error + 'static))
    }
}

/// The crypto provider of the [selected](TlsBackend::selected) backend.
///
/// For RDA's own crates: the type is rustls's, so this is not part of the
/// stable API.
///
/// # Errors
///
/// [`TlsError`] when no backend is compiled in.
#[doc(hidden)]
pub fn crypto_provider() -> Result<Arc<rustls::crypto::CryptoProvider>, TlsError> {
    #[cfg(feature = "tls-aws-lc")]
    let provider = Some(rustls::crypto::aws_lc_rs::default_provider());
    #[cfg(all(feature = "tls-ring", not(feature = "tls-aws-lc")))]
    #[expect(
        deprecated,
        reason = "ring has no post-quantum key exchange; `tls-ring` trades it for a lighter build"
    )]
    let provider = Some(rustls::crypto::ring::default_provider());
    #[cfg(not(any(feature = "tls-aws-lc", feature = "tls-ring")))]
    let provider: Option<rustls::crypto::CryptoProvider> = None;
    provider.map(Arc::new).ok_or_else(TlsError::no_backend)
}

/// A client configuration with the [selected](TlsBackend::selected)
/// backend, rustls's safe default protocol versions, the operating
/// system's certificate verifier, no client certificate and `alpn` as the
/// ALPN protocols (empty for none).
///
/// For RDA's own crates: the type is rustls's, so this is not part of the
/// stable API.
///
/// # Errors
///
/// [`TlsError`] when no backend is compiled in or the verifier cannot be
/// set up.
#[doc(hidden)]
pub fn client_config(alpn: &[&[u8]]) -> Result<rustls::ClientConfig, TlsError> {
    use rustls_platform_verifier::BuilderVerifierExt as _;

    let mut config = rustls::ClientConfig::builder_with_provider(crypto_provider()?)
        .with_safe_default_protocol_versions()
        .and_then(|builder| builder.with_platform_verifier())
        .map_err(TlsError::setup)?
        .with_no_client_auth();
    config.alpn_protocols = alpn.iter().map(|protocol| protocol.to_vec()).collect();
    Ok(config)
}

/// A `tokio-rustls` connector with [`client_config`] (no ALPN), for
/// WebSocket and other stream clients.
///
/// For RDA's own crates: the type is tokio-rustls's, so this is not part
/// of the stable API.
///
/// # Errors
///
/// As [`client_config`].
#[doc(hidden)]
pub fn connector() -> Result<tokio_rustls::TlsConnector, TlsError> {
    Ok(tokio_rustls::TlsConnector::from(Arc::new(client_config(
        &[],
    )?)))
}

/// The crypto library of the [selected](TlsBackend::selected) backend,
/// for RDA's own crates (the transport encryption of voice): its `aead`
/// and `rand` modules, whose API aws-lc-rs and ring share. Empty without a
/// backend. Not part of the stable API.
#[doc(hidden)]
pub mod library {
    #[cfg(feature = "tls-aws-lc")]
    pub use aws_lc_rs::{aead, rand};
    #[cfg(all(feature = "tls-ring", not(feature = "tls-aws-lc")))]
    pub use ring::{aead, rand};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_selected_backend_follows_the_precedence() {
        let expected = if cfg!(feature = "tls-aws-lc") {
            Some(TlsBackend::AwsLc)
        } else if cfg!(feature = "tls-ring") {
            Some(TlsBackend::Ring)
        } else {
            None
        };
        assert_eq!(TlsBackend::selected(), expected);
    }

    #[test]
    #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
    fn configurations_name_their_provider_and_alpn() {
        // Never the process-wide default: building works even when both
        // providers are compiled in and none is installed.
        let config = client_config(&[b"h2", b"http/1.1"]).unwrap();
        assert_eq!(
            config.alpn_protocols,
            [b"h2".to_vec(), b"http/1.1".to_vec()]
        );
        assert!(rustls::crypto::CryptoProvider::get_default().is_none());
        assert!(connector().is_ok());
    }

    #[test]
    #[cfg(not(any(feature = "tls-aws-lc", feature = "tls-ring")))]
    fn without_a_backend_setup_fails_with_a_clear_error() {
        let error = client_config(&[]).unwrap_err();
        assert!(error.is_no_backend());
        assert!(error.to_string().contains("tls-aws-lc"));
    }
}
