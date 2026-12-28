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
//!
//! # Private CAs and client certificates
//!
//! Connections inside a deployment, such as from a bot to its
//! `rda-proxy`, can use certificates from a private CA instead:
//! [`TrustRoots`] replaces the operating system's store for such a
//! connection, and an [`Identity`] is the certificate a client presents
//! when the server asks for one (mutual TLS).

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

    /// Makes the [selected](Self::selected) backend the default of the whole
    /// process for every crate that uses rustls.
    ///
    /// RDA's own connections never look at that default. Other crates do,
    /// among them the Redis client behind `rediss://` URLs, and with both
    /// backends compiled in ([`ambiguous`](Self::ambiguous)) rustls cannot
    /// choose one by itself. Call this first in `main` then. Libraries should
    /// leave it to the application.
    ///
    /// Calling it again does nothing.
    ///
    /// # Errors
    ///
    /// [`TlsError`] when no backend is compiled in, or when the application
    /// installed another provider before.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_rt::tls::TlsBackend;
    ///
    /// if TlsBackend::selected().is_some() {
    ///     TlsBackend::install_default()?;
    /// }
    /// # Ok::<(), rda_rt::tls::TlsError>(())
    /// ```
    pub fn install_default() -> Result<(), TlsError> {
        use rustls::crypto::CryptoProvider;

        let provider = crypto_provider()?;
        // Whoever installs one at the same time wins; look at it after.
        let _ = CryptoProvider::clone(&provider).install_default();
        let is_ours = CryptoProvider::get_default().is_some_and(|installed| {
            std::ptr::eq(
                std::ptr::from_ref(installed.secure_random).cast::<()>(),
                std::ptr::from_ref(provider.secure_random).cast::<()>(),
            )
        });
        if is_ours {
            Ok(())
        } else {
            Err(TlsError::taken())
        }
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
    no_backend: bool,
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl TlsError {
    fn no_backend() -> Self {
        Self {
            message: "no TLS backend is compiled in: enable the feature `tls-aws-lc` (the \
                      default of `rda`) or `tls-ring`",
            no_backend: true,
            source: None,
        }
    }

    fn setup(source: rustls::Error) -> Self {
        Self::new(
            "cannot set up TLS (the operating system's certificate verifier or the \
             protocol versions failed)",
            Some(Box::new(source)),
        )
    }

    fn new(
        message: &'static str,
        source: Option<Box<dyn std::error::Error + Send + Sync>>,
    ) -> Self {
        Self {
            message,
            no_backend: false,
            source,
        }
    }

    fn taken() -> Self {
        Self::new(
            "another crypto provider is already installed for this process",
            None,
        )
    }

    /// Whether the error is that no backend is compiled in (rather than a
    /// failure of the verifier or a certificate that cannot be used).
    #[must_use]
    pub fn is_no_backend(&self) -> bool {
        self.no_backend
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
    connector_with(None, None)
}

/// A connector like [`connector`], with the server certificates and the
/// client certificate of [`client_config_with`].
///
/// For RDA's own crates: the type is tokio-rustls's, so this is not part
/// of the stable API.
///
/// # Errors
///
/// As [`client_config_with`].
#[doc(hidden)]
pub fn connector_with(
    roots: Option<&TrustRoots>,
    identity: Option<&Identity>,
) -> Result<tokio_rustls::TlsConnector, TlsError> {
    let config = client_config_with(&[], roots, identity)?;
    Ok(tokio_rustls::TlsConnector::from(Arc::new(config)))
}

/// Which kind of TLS failure `error` is, or was caused by; `None` when no
/// TLS error is behind it. The values are those of the `kind` label of
/// `rda_tls_failures_total`
/// ([`TLS_FAILURES_TOTAL`](rda_base::metrics::TLS_FAILURES_TOTAL)):
/// `certificate`, `alert`, `incompatible`, `protocol` and `other`.
///
/// Follows the [sources](std::error::Error::source) of the error and the
/// errors wrapped in [`std::io::Error`]s, which is how rustls's errors
/// reach the users of a TLS stream.
///
/// For RDA's own crates, to count failures; not part of the stable API.
#[doc(hidden)]
#[must_use]
pub fn failure_kind(error: &(dyn std::error::Error + 'static)) -> Option<&'static str> {
    use rustls::Error as Tls;

    let mut next = Some(error);
    while let Some(error) = next {
        if let Some(error) = error.downcast_ref::<Tls>() {
            return Some(match error {
                Tls::InvalidCertificate(_)
                | Tls::InvalidCertRevocationList(_)
                | Tls::NoCertificatesPresented
                | Tls::UnsupportedNameType => "certificate",
                Tls::AlertReceived(_) => "alert",
                Tls::PeerIncompatible(_) | Tls::NoApplicationProtocol => "incompatible",
                Tls::InappropriateMessage { .. }
                | Tls::InappropriateHandshakeMessage { .. }
                | Tls::InvalidMessage(_)
                | Tls::PeerMisbehaved(_)
                | Tls::PeerSentOversizedRecord
                | Tls::DecryptError => "protocol",
                _ => "other",
            });
        }
        // `source` of an I/O error skips the error it wraps.
        next = match error
            .downcast_ref::<std::io::Error>()
            .and_then(std::io::Error::get_ref)
        {
            Some(wrapped) => Some(wrapped),
            None => error.source(),
        };
    }
    None
}

/// A certificate chain and its private key, read from PEM: what one side
/// of a connection shows the other to prove who it is.
///
/// A server presents its identity to every client; a client presents one
/// only to servers that ask for a certificate (mutual TLS), such as an
/// `rda-proxy` configured with a client CA. Servers that do not ask, like
/// Discord's, never see it.
///
/// The `Debug` output names the number of certificates only, never the
/// key.
///
/// ```
/// use rda_rt::tls::Identity;
///
/// let error = Identity::from_pem(b"", b"").unwrap_err();
/// assert!(error.to_string().contains("no certificate"));
/// ```
pub struct Identity {
    chain: Vec<rustls::pki_types::CertificateDer<'static>>,
    key: rustls::pki_types::PrivateKeyDer<'static>,
    /// What it was read from: the chain and the key.
    pem: Arc<(Vec<u8>, Vec<u8>)>,
}

impl Identity {
    /// Reads an identity from PEM text: `chain` holds the certificate
    /// first, then the intermediate certificates that lead to the CA (if
    /// any); `key` holds its private key (PKCS#8, PKCS#1 RSA or SEC1 EC).
    /// Text around the PEM blocks is ignored.
    ///
    /// Whether the key belongs to the certificate is checked when a
    /// connection is set up with it, not here.
    ///
    /// # Errors
    ///
    /// [`TlsError`] when `chain` holds no certificate, `key` holds no
    /// private key, or either is not valid PEM.
    pub fn from_pem(chain: &[u8], key: &[u8]) -> Result<Self, TlsError> {
        use rustls::pki_types::pem::PemObject as _;
        use rustls::pki_types::{CertificateDer, PrivateKeyDer};

        let pem = Arc::new((chain.to_vec(), key.to_vec()));
        let chain = CertificateDer::pem_slice_iter(chain)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| {
                TlsError::new("the certificate PEM cannot be read", Some(Box::new(error)))
            })?;
        if chain.is_empty() {
            return Err(TlsError::new(
                "the certificate PEM holds no certificate (a `BEGIN CERTIFICATE` block)",
                None,
            ));
        }
        let key = PrivateKeyDer::from_pem_slice(key).map_err(|error| {
            TlsError::new(
                "the private key PEM holds no usable private key (a `BEGIN PRIVATE KEY`, \
                 `BEGIN RSA PRIVATE KEY` or `BEGIN EC PRIVATE KEY` block)",
                Some(Box::new(error)),
            )
        })?;
        Ok(Self { chain, key, pem })
    }

    /// The PEM text of the chain and of the key, for a client library that
    /// takes nothing else. For RDA's own crates.
    #[doc(hidden)]
    #[must_use]
    pub fn pem(&self) -> (&[u8], &[u8]) {
        (&self.pem.0, &self.pem.1)
    }

    /// How many certificates the chain holds (at least one).
    #[must_use]
    pub fn chain_len(&self) -> usize {
        self.chain.len()
    }
}

impl Clone for Identity {
    fn clone(&self) -> Self {
        Self {
            chain: self.chain.clone(),
            key: self.key.clone_key(),
            pem: Arc::clone(&self.pem),
        }
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity")
            .field("certificates", &self.chain.len())
            .finish_non_exhaustive()
    }
}

/// Certificate authorities, read from PEM: the only issuers a connection
/// accepts the other side's certificate from.
///
/// A client given trust roots checks the server against them instead of
/// the operating system's store (for a private CA that issued a proxy's
/// certificate); a server given trust roots asks every client for a
/// certificate and accepts only those they issued (mutual TLS).
///
/// ```
/// use rda_rt::tls::TrustRoots;
///
/// assert!(TrustRoots::from_pem(b"no certificates here").is_err());
/// ```
#[derive(Clone)]
pub struct TrustRoots {
    certificates: Vec<rustls::pki_types::CertificateDer<'static>>,
    /// What they were read from.
    pem: Arc<[u8]>,
}

impl TrustRoots {
    /// Reads every certificate in the PEM text `pem` as a trusted
    /// authority. Text around the PEM blocks is ignored.
    ///
    /// # Errors
    ///
    /// [`TlsError`] when `pem` is not valid PEM, holds no certificate, or
    /// holds one that cannot be a trust anchor.
    pub fn from_pem(pem: &[u8]) -> Result<Self, TlsError> {
        use rustls::pki_types::CertificateDer;
        use rustls::pki_types::pem::PemObject as _;

        let text = pem.into();
        let certificates = CertificateDer::pem_slice_iter(pem)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| TlsError::new("the CA PEM cannot be read", Some(Box::new(error))))?;
        if certificates.is_empty() {
            return Err(TlsError::new(
                "the CA PEM holds no certificate (a `BEGIN CERTIFICATE` block)",
                None,
            ));
        }
        let roots = Self {
            certificates,
            pem: text,
        };
        roots.store()?;
        Ok(roots)
    }

    /// The PEM text, for a client library that takes nothing else. For RDA's
    /// own crates.
    #[doc(hidden)]
    #[must_use]
    pub fn pem(&self) -> &[u8] {
        &self.pem
    }

    /// How many authorities there are (at least one).
    #[must_use]
    pub fn len(&self) -> usize {
        self.certificates.len()
    }

    /// Always `false`: [`from_pem`](Self::from_pem) refuses PEM without a
    /// certificate.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.certificates.is_empty()
    }

    /// The authorities as a rustls root store.
    fn store(&self) -> Result<Arc<rustls::RootCertStore>, TlsError> {
        let mut store = rustls::RootCertStore::empty();
        for certificate in &self.certificates {
            store.add(certificate.clone()).map_err(|error| {
                TlsError::new(
                    "a certificate in the CA PEM cannot be a trust anchor",
                    Some(Box::new(error)),
                )
            })?;
        }
        Ok(Arc::new(store))
    }
}

impl fmt::Debug for TrustRoots {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrustRoots")
            .field("certificates", &self.certificates.len())
            .finish()
    }
}

/// A client configuration like [`client_config`], except that the server
/// is checked against `roots` instead of the operating system's store when
/// they are given, and `identity` is presented to servers that ask for a
/// client certificate.
///
/// For RDA's own crates: the type is rustls's, so this is not part of the
/// stable API.
///
/// # Errors
///
/// [`TlsError`] when no backend is compiled in, the verifier cannot be set
/// up, or the identity's key does not fit its certificate.
#[doc(hidden)]
pub fn client_config_with(
    alpn: &[&[u8]],
    roots: Option<&TrustRoots>,
    identity: Option<&Identity>,
) -> Result<rustls::ClientConfig, TlsError> {
    use rustls_platform_verifier::BuilderVerifierExt as _;

    let builder = rustls::ClientConfig::builder_with_provider(crypto_provider()?)
        .with_safe_default_protocol_versions()
        .map_err(TlsError::setup)?;
    let builder = match roots {
        Some(roots) => builder.with_root_certificates(roots.store()?),
        None => builder.with_platform_verifier().map_err(TlsError::setup)?,
    };
    let mut config = match identity {
        Some(identity) => builder
            .with_client_auth_cert(identity.chain.clone(), identity.key.clone_key())
            .map_err(mismatch)?,
        None => builder.with_no_client_auth(),
    };
    config.alpn_protocols = alpn.iter().map(|protocol| protocol.to_vec()).collect();
    Ok(config)
}

/// Which client certificates a server built with [`acceptor`] asks for.
///
/// For RDA's own crates; not part of the stable API.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub enum ClientCertificates<'a> {
    /// None are asked for.
    None,
    /// Every client must present one these authorities issued, or the
    /// handshake fails.
    Required(&'a TrustRoots),
    /// Clients may present one; a certificate these authorities did not
    /// issue fails the handshake, no certificate does not.
    Optional(&'a TrustRoots),
}

/// A `tokio-rustls` acceptor that presents `identity` with the
/// [selected](TlsBackend::selected) backend and rustls's safe default
/// protocol versions, asking for `clients` certificates. `alpn` lists the
/// protocols offered (empty for none).
///
/// After the handshake, the connection's peer certificates are set exactly
/// when the client presented a certificate that was verified.
///
/// For RDA's own crates: the type is tokio-rustls's, so this is not part
/// of the stable API.
///
/// # Errors
///
/// [`TlsError`] when no backend is compiled in, the client verifier cannot
/// be built, or the identity's key does not fit its certificate.
#[doc(hidden)]
pub fn acceptor(
    identity: &Identity,
    clients: ClientCertificates<'_>,
    alpn: &[&[u8]],
) -> Result<tokio_rustls::TlsAcceptor, TlsError> {
    let provider = crypto_provider()?;
    let builder = rustls::ServerConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .map_err(TlsError::setup)?;
    let (roots, optional) = match clients {
        ClientCertificates::None => (None, false),
        ClientCertificates::Required(roots) => (Some(roots), false),
        ClientCertificates::Optional(roots) => (Some(roots), true),
    };
    let builder = match roots {
        Some(roots) => {
            let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
                roots.store()?,
                provider,
            );
            let verifier = if optional {
                verifier.allow_unauthenticated()
            } else {
                verifier
            };
            let verifier = verifier.build().map_err(|error| {
                TlsError::new(
                    "cannot check client certificates against the CA",
                    Some(Box::new(error)),
                )
            })?;
            builder.with_client_cert_verifier(verifier)
        }
        None => builder.with_no_client_auth(),
    };
    let mut config = builder
        .with_single_cert(identity.chain.clone(), identity.key.clone_key())
        .map_err(mismatch)?;
    config.alpn_protocols = alpn.iter().map(|protocol| protocol.to_vec()).collect();
    Ok(tokio_rustls::TlsAcceptor::from(Arc::new(config)))
}

/// The error for an identity rustls refused.
fn mismatch(error: rustls::Error) -> TlsError {
    TlsError::new(
        "the certificate and private key cannot be used together (does the key belong to the \
         first certificate, and is its algorithm supported?)",
        Some(Box::new(error)),
    )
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

    #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
    mod private_ca {
        use super::super::*;

        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        const CA: &[u8] = include_bytes!("../tests/fixtures/tls/ca.pem");
        const OTHER_CA: &[u8] = include_bytes!("../tests/fixtures/tls/other-ca.pem");
        const SERVER: &[u8] = include_bytes!("../tests/fixtures/tls/server.pem");
        const SERVER_KEY: &[u8] = include_bytes!("../tests/fixtures/tls/server-key.pem");
        const CLIENT: &[u8] = include_bytes!("../tests/fixtures/tls/client.pem");
        const CLIENT_KEY: &[u8] = include_bytes!("../tests/fixtures/tls/client-key.pem");
        const OTHER_CLIENT: &[u8] = include_bytes!("../tests/fixtures/tls/other-client.pem");
        const OTHER_CLIENT_KEY: &[u8] =
            include_bytes!("../tests/fixtures/tls/other-client-key.pem");

        /// Runs one handshake over an in-memory pipe and an echo of one
        /// byte; whether the server saw a verified client certificate, or
        /// `Err` with the side that failed.
        async fn handshake(
            server_clients: ClientCertificates<'_>,
            client_roots: &TrustRoots,
            client: Option<&Identity>,
        ) -> Result<bool, &'static str> {
            let server = Identity::from_pem(SERVER, SERVER_KEY).unwrap();
            let acceptor = acceptor(&server, server_clients, &[]).unwrap();
            let connector = tokio_rustls::TlsConnector::from(Arc::new(
                client_config_with(&[], Some(client_roots), client).unwrap(),
            ));
            let (near, far) = tokio::io::duplex(16 * 1024);
            let serving = tokio::spawn(async move {
                let mut stream = acceptor.accept(far).await.map_err(|_| "server")?;
                let certified = stream.get_ref().1.peer_certificates().is_some();
                let mut byte = [0; 1];
                stream.read_exact(&mut byte).await.map_err(|_| "server")?;
                stream.write_all(&byte).await.map_err(|_| "server")?;
                stream.flush().await.map_err(|_| "server")?;
                Ok(certified)
            });
            let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
            let client_side = async {
                let mut stream = connector.connect(name, near).await.map_err(|_| "client")?;
                stream.write_all(b"x").await.map_err(|_| "client")?;
                let mut byte = [0; 1];
                // TLS 1.3 reports a refused client certificate only on the
                // first read after the handshake.
                stream.read_exact(&mut byte).await.map_err(|_| "client")?;
                Ok::<_, &'static str>(())
            };
            let client_result = client_side.await;
            let server_result = serving.await.unwrap();
            client_result.and(server_result)
        }

        #[test]
        fn pem_is_read_and_checked() {
            let identity = Identity::from_pem(CLIENT, CLIENT_KEY).unwrap();
            assert_eq!(identity.chain_len(), 1);
            assert!(!format!("{identity:?}").contains("PRIVATE"));
            let error = Identity::from_pem(CLIENT, b"").unwrap_err();
            assert!(error.to_string().contains("private key"), "{error}");
            assert!(!error.is_no_backend());
            let error = Identity::from_pem(CLIENT_KEY, CLIENT_KEY).unwrap_err();
            assert!(error.to_string().contains("no certificate"), "{error}");
            let both = [CA, OTHER_CA].concat();
            assert_eq!(TrustRoots::from_pem(&both).unwrap().len(), 2);
            assert!(TrustRoots::from_pem(CLIENT_KEY).is_err());
        }

        #[test]
        fn a_key_of_another_certificate_is_refused() {
            let wrong = Identity::from_pem(CLIENT, OTHER_CLIENT_KEY).unwrap();
            let error = client_config_with(&[], None, Some(&wrong)).unwrap_err();
            assert!(error.to_string().contains("together"), "{error}");
            assert!(acceptor(&wrong, ClientCertificates::None, &[]).is_err());
        }

        #[test]
        fn failures_are_named_through_the_errors_that_wrap_them() {
            use std::io;

            use rustls::{AlertDescription, CertificateError, Error};

            let wrapped = |error| io::Error::new(io::ErrorKind::InvalidData, error);
            let expired = || Error::InvalidCertificate(CertificateError::Expired);
            assert_eq!(failure_kind(&expired()), Some("certificate"));
            assert_eq!(failure_kind(&wrapped(expired())), Some("certificate"));
            assert_eq!(
                failure_kind(&io::Error::other(wrapped(expired()))),
                Some("certificate")
            );
            let refused = Error::AlertReceived(AlertDescription::HandshakeFailure);
            assert_eq!(failure_kind(&wrapped(refused)), Some("alert"));
            assert_eq!(failure_kind(&io::Error::other("no TLS")), None);
            assert_eq!(
                failure_kind(&io::Error::from(io::ErrorKind::ConnectionRefused)),
                None
            );
        }

        #[tokio::test]
        async fn client_certificates_are_required_and_checked() {
            let ca = TrustRoots::from_pem(CA).unwrap();
            let client = Identity::from_pem(CLIENT, CLIENT_KEY).unwrap();
            let intruder = Identity::from_pem(OTHER_CLIENT, OTHER_CLIENT_KEY).unwrap();
            let required = ClientCertificates::Required(&ca);
            assert_eq!(handshake(required, &ca, Some(&client)).await, Ok(true));
            assert!(handshake(required, &ca, None).await.is_err());
            assert!(handshake(required, &ca, Some(&intruder)).await.is_err());
            // Optional: no certificate passes unverified, a foreign one fails.
            let optional = ClientCertificates::Optional(&ca);
            assert_eq!(handshake(optional, &ca, Some(&client)).await, Ok(true));
            assert_eq!(handshake(optional, &ca, None).await, Ok(false));
            assert!(handshake(optional, &ca, Some(&intruder)).await.is_err());
            // Without client roots no certificate is asked for.
            let none = ClientCertificates::None;
            assert_eq!(handshake(none, &ca, Some(&client)).await, Ok(false));
            // A server from a CA the client does not trust is refused.
            let other = TrustRoots::from_pem(OTHER_CA).unwrap();
            assert!(handshake(none, &other, None).await.is_err());
        }
    }
}
