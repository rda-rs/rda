//! Downloading from links that users give the bot: [`Fetcher`].
//!
//! A bot that opens any link a user sends can be used against the network
//! it runs in: `http://169.254.169.254/` hands out a cloud server's
//! credentials, and `http://localhost:8080/` is an admin page nobody else
//! can reach (server-side request forgery, SSRF). A [`Fetcher`] opens only
//! what its [`FetchPolicy`] allows:
//!
//! - `https` on the standard port, without credentials in the link;
//! - only the hosts of the policy, by default Discord's CDN;
//! - only public addresses: the addresses a host name resolves to are
//!   checked, and the connection goes to exactly those, so a name cannot
//!   point somewhere else a moment later;
//! - at most three redirects, each checked like the first link;
//! - a limited size and time.
//!
//! It sends no bot token and no cookies, names itself `rda` in the
//! `User-Agent` header, and it does not use a proxy from
//! the environment (a proxy would resolve names by itself).
//!
//! The rules protect the bot's network. What the downloaded file contains
//! is still up to the person who made it. Not on `wasm32`.
//!
//! # Examples
//!
//! ```no_run
//! # async fn example(link: &str) -> Result<(), Box<dyn std::error::Error>> {
//! use rda_http::fetch::{FetchPolicy, Fetcher};
//!
//! let fetcher = Fetcher::new(
//!     FetchPolicy::hosts(["cdn.discordapp.com", "*.example.com"]).max_bytes(5 * 1024 * 1024),
//! )?;
//! let file = fetcher.get(link).await?;
//! println!("{} bytes", file.len());
//! # Ok(()) }
//! ```

use std::fmt;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use rda_base::time::Clock;
use rda_rt::tokio::RealClock;
use reqwest::Url;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{CONTENT_TYPE, LOCATION};

use crate::transport::{TransportError, TransportErrorKind};

/// Redirects followed for one download.
const MAX_REDIRECTS: u32 = 3;
/// Tells servers what opens the link; some refuse requests without it.
const USER_AGENT: &str = concat!("rda/", env!("CARGO_PKG_VERSION"), " (+https://rda.rs)");
/// The hosts of files on Discord.
const DISCORD_CDN: [&str; 2] = ["cdn.discordapp.com", "media.discordapp.net"];

/// What a [`Fetcher`] may open; see the [module](self).
#[derive(Clone, Debug)]
pub struct FetchPolicy {
    /// `None` allows every host.
    hosts: Option<Vec<String>>,
    max_bytes: usize,
    connect_timeout: Duration,
    timeout: Duration,
    /// Tests use a server on this machine, without TLS.
    #[cfg(test)]
    local: bool,
}

impl Default for FetchPolicy {
    /// [`FetchPolicy::discord_cdn`].
    fn default() -> Self {
        Self::discord_cdn()
    }
}

impl FetchPolicy {
    fn new(hosts: Option<Vec<String>>) -> Self {
        Self {
            hosts,
            max_bytes: 10 * 1024 * 1024,
            connect_timeout: Duration::from_secs(5),
            timeout: Duration::from_secs(10),
            #[cfg(test)]
            local: false,
        }
    }

    /// Only files on Discord: attachments and other media.
    pub fn discord_cdn() -> Self {
        Self::hosts(DISCORD_CDN)
    }

    /// Only these hosts. `example.com` allows that host alone,
    /// `*.example.com` every host below it.
    pub fn hosts<I>(hosts: I) -> Self
    where
        I: IntoIterator,
        I::Item: AsRef<str>,
    {
        let hosts = hosts
            .into_iter()
            .map(|host| host.as_ref().to_ascii_lowercase())
            .collect();
        Self::new(Some(hosts))
    }

    /// Every host on the internet; addresses in private networks stay
    /// refused. The bot then opens links of strangers: whoever runs the
    /// server learns the bot's IP address, and anyone can make the bot
    /// download files up to the limits. Prefer [`hosts`](Self::hosts)
    /// where you can.
    pub fn any_public_host() -> Self {
        Self::new(None)
    }

    /// The most bytes to accept. Default 10 MiB. A download is kept in
    /// memory.
    #[must_use]
    pub fn max_bytes(mut self, bytes: usize) -> Self {
        self.max_bytes = bytes;
        self
    }

    /// How long a download may take, redirects included. Default
    /// 10 seconds.
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// How long connecting to a server may take. Default 5 seconds.
    #[must_use]
    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    #[cfg(test)]
    fn is_local(&self) -> bool {
        self.local
    }

    #[cfg(not(test))]
    #[allow(clippy::unused_self)]
    fn is_local(&self) -> bool {
        false
    }

    /// Checks a link before it is opened. The addresses of a host name are
    /// checked later, when it is resolved.
    fn check(&self, url: &Url) -> Result<(), FetchError> {
        if !url.username().is_empty() || url.password().is_some() {
            return Err(FetchError::InvalidUrl("it contains a user name"));
        }
        let host = url
            .host_str()
            .ok_or(FetchError::InvalidUrl("it names no server"))?;
        if self.is_local() {
            return Ok(());
        }
        if url.scheme() != "https" {
            return Err(FetchError::InvalidUrl("only https links are opened"));
        }
        // `port` is `None` for the scheme's own port.
        if url.port().is_some() {
            return Err(FetchError::InvalidUrl("only the standard port is opened"));
        }
        if let Some(hosts) = &self.hosts
            && !hosts.iter().any(|allowed| matches(allowed, host))
        {
            return Err(FetchError::HostNotAllowed {
                host: host.to_owned(),
            });
        }
        let literal = host.trim_start_matches('[').trim_end_matches(']');
        if literal.parse().is_ok_and(|ip| !is_public(ip)) {
            return Err(FetchError::PrivateAddress);
        }
        Ok(())
    }
}

/// Whether `host` is the `allowed` one, or below it for `*.name`.
fn matches(allowed: &str, host: &str) -> bool {
    // A name may be written with the dot of the DNS root.
    let host = host.strip_suffix('.').unwrap_or(host);
    match allowed.strip_prefix("*.") {
        Some(parent) => host
            .strip_suffix(parent)
            .is_some_and(|below| below.len() > 1 && below.ends_with('.')),
        None => host == allowed,
    }
}

/// Whether `ip` is an address on the public internet, by the IANA
/// special-purpose address registries (RFC 6890 and its updates).
fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => is_public_v6(ip),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0
        || ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_documentation()
        // Multicast, reserved and broadcast.
        || a >= 224
        // Carrier-grade NAT, 100.64.0.0/10.
        || (a == 100 && (64..128).contains(&b))
        // Protocol assignments, 192.0.0.0/24, and the old 6to4 relays.
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 88 && c == 99)
        // Benchmarks, 198.18.0.0/15.
        || (a == 198 && (b == 18 || b == 19)))
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let segments = ip.segments();
    let last = || {
        let [.., a, b, c, d] = ip.octets();
        Ipv4Addr::new(a, b, c, d)
    };
    match segments {
        // An IPv4 address: mapped, or behind NAT64 (64:ff9b::/96).
        [0, 0, 0, 0, 0, 0xffff, ..] | [0x64, 0xff9b, 0, 0, 0, 0, ..] => is_public_v4(last()),
        // Protocol assignments (Teredo among them), documentation, 6to4.
        [0x2001, second, ..] if second < 0x200 || second == 0xdb8 => false,
        [0x2002, ..] => false,
        [0x3fff, second, ..] if second < 0x1000 => false,
        // Everything public is in 2000::/3.
        [first, ..] => (0x2000..0x4000).contains(&first),
    }
}

/// A host whose addresses are all private.
#[derive(Debug)]
struct Private;

impl fmt::Display for Private {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the host has no public address")
    }
}

impl std::error::Error for Private {}

/// Resolves host names to their public addresses. The client connects to
/// what this returns, so the checked address is the one used.
struct PublicOnly;

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let public: Vec<SocketAddr> = found.filter(|address| is_public(address.ip())).collect();
            if public.is_empty() {
                return Err(Private.into());
            }
            Ok(Box::new(public.into_iter()) as Addrs)
        })
    }
}

/// Downloads files from links users give, within a [`FetchPolicy`]. Make
/// one and reuse it; cheap to clone. See the [module](self).
#[derive(Clone)]
pub struct Fetcher {
    client: reqwest::Client,
    policy: Arc<FetchPolicy>,
    clock: RealClock,
}

impl fmt::Debug for Fetcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Fetcher")
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

impl Fetcher {
    /// A fetcher with `policy`.
    ///
    /// # Errors
    ///
    /// [`FetchError::Transport`] when TLS cannot be set up, for example
    /// because neither the feature `tls-aws-lc` nor `tls-ring` is on.
    pub fn new(policy: FetchPolicy) -> Result<Self, FetchError> {
        let tls = rda_rt::tls::client_config(&[b"h2", b"http/1.1"]).map_err(|error| {
            FetchError::Transport(TransportError::new(
                TransportErrorKind::Other,
                Some(Box::new(error)),
            ))
        })?;
        let mut client = reqwest::Client::builder()
            .tls_backend_preconfigured(tls)
            .connect_timeout(policy.connect_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(USER_AGENT)
            .referer(false)
            .no_proxy();
        if !policy.is_local() {
            client = client.dns_resolver(PublicOnly).https_only(true);
        }
        Ok(Self {
            client: client.build().map_err(failed)?,
            policy: Arc::new(policy),
            clock: RealClock::new(),
        })
    }

    /// Downloads the file at `url`.
    ///
    /// # Errors
    ///
    /// A [`FetchError`] when the policy forbids the link, or one of the
    /// places it redirects to, and when the download fails, is too large
    /// or takes too long. Its text can be shown to the user who gave the
    /// link.
    pub async fn get(&self, url: &str) -> Result<Bytes, FetchError> {
        let deadline = self.clock.mono() + self.policy.timeout;
        let response = self
            .follow(url, |request| {
                request.timeout(deadline.saturating_duration_since(self.clock.mono()))
            })
            .await?;
        self.body(response).await
    }

    /// Opens the link `url` to read it piece by piece, for something that
    /// does not end, such as a radio stream.
    ///
    /// The policy decides what may be opened, as for [`get`](Self::get), but
    /// its size limit does not apply, and its timeout counts for the start
    /// and then for each piece: a server that sends nothing for that long
    /// is given up.
    ///
    /// # Errors
    ///
    /// A [`FetchError`] when the policy forbids the link, or one of the
    /// places it redirects to, and when it cannot be opened in time.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(link: &str) -> Result<(), Box<dyn std::error::Error>> {
    /// use rda_http::fetch::{FetchPolicy, Fetcher};
    ///
    /// let fetcher = Fetcher::new(FetchPolicy::hosts(["radio.example.com"]))?;
    /// let mut stream = fetcher.open(link).await?;
    /// while let Some(piece) = stream.next().await? {
    ///     println!("{} bytes", piece.len());
    /// }
    /// # Ok(()) }
    /// ```
    pub async fn open(&self, url: &str) -> Result<FetchStream, FetchError> {
        let opened = self.in_time(self.follow(url, |request| request)).await??;
        Ok(FetchStream {
            response: opened,
            fetcher: self.clone(),
        })
    }

    /// Waits for `work`, at most as long as the policy allows.
    async fn in_time<T>(&self, work: impl Future<Output = T>) -> Result<T, FetchError> {
        tokio::select! {
            done = work => Ok(done),
            () = self.clock.sleep(self.policy.timeout) => Err(FetchError::Transport(
                TransportError::new(TransportErrorKind::Timeout, None),
            )),
        }
    }

    /// Requests `url` and what it redirects to, until there is an answer
    /// with a body.
    async fn follow(
        &self,
        url: &str,
        prepare: impl Fn(reqwest::RequestBuilder) -> reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, FetchError> {
        let mut url = Url::parse(url).map_err(|_| FetchError::InvalidUrl("it is not a link"))?;
        for _ in 0..=MAX_REDIRECTS {
            self.policy.check(&url)?;
            let request = prepare(self.client.get(url.clone()));
            let response = request.send().await.map_err(failed)?;
            let status = response.status();
            if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
                url = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|location| location.to_str().ok())
                    .and_then(|location| url.join(location).ok())
                    .ok_or(FetchError::InvalidUrl("it redirects to nowhere"))?;
                continue;
            }
            if status != 200 {
                return Err(FetchError::Status(status.as_u16()));
            }
            return Ok(response);
        }
        Err(FetchError::TooManyRedirects)
    }

    async fn body(&self, mut response: reqwest::Response) -> Result<Bytes, FetchError> {
        let limit = self.policy.max_bytes;
        let too_large = || FetchError::TooLarge { limit };
        let announced = response.content_length().unwrap_or(0);
        if usize::try_from(announced).map_or(true, |length| length > limit) {
            return Err(too_large());
        }
        let mut body = BytesMut::new();
        while let Some(chunk) = response.chunk().await.map_err(failed)? {
            if body.len() + chunk.len() > limit {
                return Err(too_large());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body.freeze())
    }
}

/// An open link, from [`Fetcher::open`]. Dropping it closes the connection.
pub struct FetchStream {
    response: reqwest::Response,
    fetcher: Fetcher,
}

impl fmt::Debug for FetchStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FetchStream")
            .field("content_type", &self.content_type())
            .finish_non_exhaustive()
    }
}

impl FetchStream {
    /// What the server says it sends, such as `audio/mpeg`.
    pub fn content_type(&self) -> Option<&str> {
        let header = self.response.headers().get(CONTENT_TYPE)?;
        header.to_str().ok()
    }

    /// The link the data comes from: the one that was opened, or the last one
    /// it redirected to. Relative links in the data start from here.
    pub fn url(&self) -> &str {
        self.response.url().as_str()
    }

    /// How many bytes the server announced; `None` for something without an
    /// end, such as a radio stream.
    pub fn content_length(&self) -> Option<u64> {
        self.response.content_length()
    }

    /// The next piece, as it arrives; `None` at the end.
    ///
    /// # Errors
    ///
    /// [`FetchError::Transport`] when the connection fails or nothing comes
    /// for as long as the policy's timeout.
    pub async fn next(&mut self) -> Result<Option<Bytes>, FetchError> {
        let Self { response, fetcher } = self;
        fetcher.in_time(response.chunk()).await?.map_err(failed)
    }
}

/// Names a failure of the HTTP client, without the link.
fn failed(error: reqwest::Error) -> FetchError {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(&error);
    while let Some(error) = source {
        if error.is::<Private>() {
            return FetchError::PrivateAddress;
        }
        source = error.source();
    }
    let kind = if error.is_timeout() {
        TransportErrorKind::Timeout
    } else if error.is_connect() {
        TransportErrorKind::Connect
    } else {
        TransportErrorKind::Other
    };
    FetchError::Transport(TransportError::new(
        kind,
        Some(Box::new(error.without_url())),
    ))
}

/// Why a [`Fetcher`] did not download a file.
#[derive(Debug)]
#[non_exhaustive]
pub enum FetchError {
    /// The link cannot be opened; the text says why.
    InvalidUrl(&'static str),
    /// The policy does not allow this host.
    HostNotAllowed {
        /// The host of the link, or of a redirect.
        host: String,
    },
    /// The host is in a private network, or on the bot's own machine.
    PrivateAddress,
    /// The link redirects more than three times.
    TooManyRedirects,
    /// The server answered with this HTTP status instead of 200.
    Status(u16),
    /// The file is larger than the policy allows.
    TooLarge {
        /// The most bytes the policy accepts.
        limit: usize,
    },
    /// The connection failed or took too long.
    Transport(TransportError),
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(why) => write!(f, "the link cannot be opened: {why}"),
            Self::HostNotAllowed { host } => {
                write!(f, "links to {host} are not allowed")
            }
            Self::PrivateAddress => f.write_str("the link does not lead to a public server"),
            Self::TooManyRedirects => f.write_str("the link redirects too many times"),
            Self::Status(status) => {
                write!(
                    f,
                    "the server answered with status {status} instead of the file"
                )
            }
            Self::TooLarge { limit } => {
                write!(
                    f,
                    "the file is larger than {limit} bytes, the most that is accepted"
                )
            }
            Self::Transport(error) if error.kind() == TransportErrorKind::Timeout => {
                f.write_str("the download took too long")
            }
            Self::Transport(_) => f.write_str("the server could not be reached"),
        }
    }
}

impl std::error::Error for FetchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Transport(error) => Some(error),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
