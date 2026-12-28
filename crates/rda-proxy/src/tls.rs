//! TLS on the proxy's ports: the certificate it serves and, for mutual
//! TLS, the CA whose client certificates it accepts.
//!
//! The same three options exist for both subcommands; `rda-proxy rest`
//! serves its data port over TLS and `rda-proxy gateway` its management
//! port. With a client CA, the REST proxy refuses every client without a
//! certificate that CA issued during the handshake; the gateway proxy
//! lets health checks and metric scrapes in without one and requires it
//! for `/snapshot/{partition}` only.
//!
//! [`TlsFiles`] are the certificates of the other direction: what the proxy
//! trusts and shows when it connects to Redis or to a broker.

use std::fmt;

use rda_rt::tls::{ClientCertificates, Identity, TlsError, TrustRoots};
use tokio_rustls::TlsAcceptor;

use crate::config::ConfigError;

/// The TLS options, in the order of the help text.
pub(crate) const FLAGS: [&str; 3] = ["--tls-cert-file", "--tls-key-file", "--tls-client-ca-file"];

/// Set on a request that came over a connection whose client presented a
/// certificate the client CA issued (and that was verified).
#[derive(Clone, Copy, Debug)]
pub(crate) struct ClientCertified;

/// TLS for one port.
#[derive(Clone)]
pub(crate) struct ServerTls {
    /// Accepts connections with the configured certificate.
    pub(crate) acceptor: TlsAcceptor,
    /// Whether clients are asked for a certificate the client CA issued.
    pub(crate) client_ca: bool,
}

impl fmt::Debug for ServerTls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerTls")
            .field("client_ca", &self.client_ca)
            .finish_non_exhaustive()
    }
}

/// Whether a port with a client CA refuses clients without a certificate
/// during the handshake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClientCa {
    /// Every connection needs one (the REST proxy's data port).
    Required,
    /// Connections without one get in; endpoints check
    /// [`ClientCertified`] themselves (the gateway proxy's management
    /// port, which health checks reach without a certificate).
    Optional,
}

/// Reads the TLS options through `value` (flag → source and value) and
/// `read` (source, path → file contents); `None` when none is set.
///
/// # Errors
///
/// [`ConfigError::Invalid`] when only one of certificate and key is set,
/// a client CA comes without them, a file cannot be read, or the PEM
/// cannot be used.
pub(crate) fn load(
    value: &dyn Fn(&str) -> Option<(String, String)>,
    read: &dyn Fn(&str, &str) -> Result<String, ConfigError>,
    client_ca: ClientCa,
) -> Result<Option<ServerTls>, ConfigError> {
    let [cert_flag, key_flag, ca_flag] = FLAGS;
    let (cert, key, ca) = (value(cert_flag), value(key_flag), value(ca_flag));
    let (cert, key) = match (cert, key) {
        (None, None) => {
            if let Some((source, _)) = ca {
                return Err(ConfigError::Invalid(format!(
                    "`{source}` needs the proxy's own certificate; set `--tls-cert-file` and \
                     `--tls-key-file`"
                )));
            }
            return Ok(None);
        }
        (Some(cert), Some(key)) => (cert, key),
        (Some((source, _)), None) | (None, Some((source, _))) => {
            return Err(ConfigError::Invalid(format!(
                "`{source}` needs its pair; set both `--tls-cert-file` and `--tls-key-file`"
            )));
        }
    };
    let invalid = |source: &str, error: TlsError| {
        let cause = std::error::Error::source(&error)
            .map(|cause| format!(" ({cause})"))
            .unwrap_or_default();
        ConfigError::Invalid(format!("the file named by `{source}`: {error}{cause}"))
    };
    let identity = Identity::from_pem(
        read(&cert.0, &cert.1)?.as_bytes(),
        read(&key.0, &key.1)?.as_bytes(),
    )
    .map_err(|error| invalid(&format!("{}` / `{}", cert.0, key.0), error))?;
    let roots = match &ca {
        Some((source, path)) => Some(
            TrustRoots::from_pem(read(source, path)?.as_bytes())
                .map_err(|error| invalid(source, error))?,
        ),
        None => None,
    };
    let clients = match (&roots, client_ca) {
        (None, _) => ClientCertificates::None,
        (Some(roots), ClientCa::Required) => ClientCertificates::Required(roots),
        (Some(roots), ClientCa::Optional) => ClientCertificates::Optional(roots),
    };
    let acceptor = rda_rt::tls::acceptor(&identity, clients, &[b"http/1.1"])
        .map_err(|error| invalid(&format!("{}` / `{}", cert.0, key.0), error))?;
    Ok(Some(ServerTls {
        acceptor,
        client_ca: roots.is_some(),
    }))
}

/// The PEM texts for TLS connections to a server, already checked.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct TlsFiles {
    /// The authorities; the operating system's when `None`.
    pub(crate) ca: Option<String>,
    /// The client's certificate chain and private key; never shown.
    pub(crate) identity: Option<(String, String)>,
}

impl TlsFiles {
    /// The authorities and the client certificate, for a client.
    pub(crate) fn read(&self) -> Result<(Option<TrustRoots>, Option<Identity>), TlsError> {
        let roots = self
            .ca
            .as_ref()
            .map(|ca| TrustRoots::from_pem(ca.as_bytes()));
        let identity = self.identity.as_ref();
        let identity =
            identity.map(|(chain, key)| Identity::from_pem(chain.as_bytes(), key.as_bytes()));
        Ok((roots.transpose()?, identity.transpose()?))
    }
}

impl fmt::Debug for TlsFiles {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsFiles")
            .field("own_ca", &self.ca.is_some())
            .field("client_certificate", &self.identity.is_some())
            .finish()
    }
}

/// The options for the TLS connection to Redis: authorities, certificate, key.
pub(crate) const REDIS_FLAGS: [&str; 3] =
    ["--redis-ca-file", "--redis-cert-file", "--redis-key-file"];

/// The files for the Redis server at `url`, which must use TLS when one is
/// given.
pub(crate) fn redis_tls_files(
    url: &str,
    value: &dyn Fn(&str) -> Option<(String, String)>,
    read: &dyn Fn(&str, &str) -> Result<String, ConfigError>,
) -> Result<TlsFiles, ConfigError> {
    let with_tls = url
        .get(..6)
        .is_some_and(|start| start.eq_ignore_ascii_case("rediss"));
    if !with_tls && let Some((source, _)) = REDIS_FLAGS.iter().find_map(|flag| value(flag)) {
        return Err(ConfigError::Invalid(format!(
            "`{source}` only applies to a Redis server with TLS; start its URL with rediss://"
        )));
    }
    tls_files(REDIS_FLAGS, value, read)
}

/// Reads the files that `flags` (authorities, certificate, key) name and checks
/// them.
pub(crate) fn tls_files(
    flags: [&str; 3],
    value: &dyn Fn(&str) -> Option<(String, String)>,
    read: &dyn Fn(&str, &str) -> Result<String, ConfigError>,
) -> Result<TlsFiles, ConfigError> {
    let [_, cert_flag, key_flag] = flags;
    let [ca, cert, key] = flags.map(value);
    let invalid = |source: &str, error: TlsError| {
        ConfigError::Invalid(format!("the file named by `{source}`: {error}"))
    };
    let ca = match ca {
        Some((source, path)) => {
            let pem = read(&source, &path)?;
            TrustRoots::from_pem(pem.as_bytes()).map_err(|error| invalid(&source, error))?;
            Some(pem)
        }
        None => None,
    };
    let identity = match (cert, key) {
        (None, None) => None,
        (Some(cert), Some(key)) => {
            let (chain, private) = (read(&cert.0, &cert.1)?, read(&key.0, &key.1)?);
            Identity::from_pem(chain.as_bytes(), private.as_bytes())
                .map_err(|error| invalid(&format!("{}` / `{}", cert.0, key.0), error))?;
            Some((chain, private))
        }
        (Some((source, _)), None) | (None, Some((source, _))) => {
            return Err(ConfigError::Invalid(format!(
                "`{source}` needs its pair; set both `{cert_flag}` and `{key_flag}`"
            )));
        }
    };
    Ok(TlsFiles { ca, identity })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> std::io::Result<String> {
        std::fs::read_to_string(format!(
            "{}/../rda-rt/tests/fixtures/tls/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
    }

    fn load_with(flags: &[(&str, &str)]) -> Result<Option<ServerTls>, ConfigError> {
        let value = |flag: &str| {
            flags
                .iter()
                .find(|(name, _)| *name == flag)
                .map(|(name, file)| ((*name).to_owned(), (*file).to_owned()))
        };
        let read = |source: &str, path: &str| {
            fixture(path).map_err(|error| {
                ConfigError::Invalid(format!("cannot read the file named by `{source}`: {error}"))
            })
        };
        load(&value, &read, ClientCa::Required)
    }

    fn message(result: Result<Option<ServerTls>, ConfigError>) -> String {
        match result {
            Err(ConfigError::Invalid(message)) => message,
            other => panic!("expected a config error, got {other:?}"),
        }
    }

    #[test]
    fn certificates_are_paired_and_checked() {
        assert!(load_with(&[]).unwrap().is_none());
        let server = [
            ("--tls-cert-file", "server.pem"),
            ("--tls-key-file", "server-key.pem"),
        ];
        assert!(!load_with(&server).unwrap().unwrap().client_ca);
        let mutual = [server[0], server[1], ("--tls-client-ca-file", "ca.pem")];
        assert!(load_with(&mutual).unwrap().unwrap().client_ca);
        assert!(message(load_with(&server[..1])).contains("--tls-key-file"));
        assert!(message(load_with(&[("--tls-client-ca-file", "ca.pem")])).contains("needs"));
        let swapped = [
            ("--tls-cert-file", "server.pem"),
            ("--tls-key-file", "client-key.pem"),
        ];
        assert!(message(load_with(&swapped)).contains("together"));
        let unreadable = [
            server[0],
            server[1],
            ("--tls-client-ca-file", "missing.pem"),
        ];
        assert!(message(load_with(&unreadable)).contains("cannot read"));
        let not_a_ca = [
            server[0],
            server[1],
            ("--tls-client-ca-file", "server-key.pem"),
        ];
        let error = message(load_with(&not_a_ca));
        assert!(error.contains("no certificate"), "{error}");
        assert!(
            !error.contains("BEGIN PRIVATE KEY\n"),
            "never the key itself"
        );
    }
}
