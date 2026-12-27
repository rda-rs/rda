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
use rda_base::time::{Clock, Mono};
use rda_rt::tokio::RealClock;
use reqwest::Url;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{
    ACCEPT, CONTENT_TYPE, ETAG, HeaderMap, HeaderName, HeaderValue, IF_MODIFIED_SINCE,
    IF_NONE_MATCH, LAST_MODIFIED, LOCATION, RETRY_AFTER,
};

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
    /// `*.example.com` every host below it. A name with letters beyond ASCII
    /// may be given as people write it or in its `xn--` form.
    pub fn hosts<I>(hosts: I) -> Self
    where
        I: IntoIterator,
        I::Item: AsRef<str>,
    {
        let hosts = hosts
            .into_iter()
            .map(|host| written_as_in_links(host.as_ref()))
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

/// The host `name`, or `*.name`, as a parsed link has it: in lower case, and
/// in Punycode for letters beyond ASCII.
fn written_as_in_links(name: &str) -> String {
    let (below, host) = match name.strip_prefix("*.") {
        Some(host) => ("*.", host),
        None => ("", name),
    };
    let link = (!host.is_ascii()).then(|| Url::parse(&format!("https://{host}")).ok());
    match link.flatten().as_ref().and_then(Url::host_str) {
        Some(host) => format!("{below}{host}"),
        None => name.to_ascii_lowercase(),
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

/// Answers the requests of a [`Fetcher`] in place of the internet; see
/// [`Fetcher::answered_by`].
///
/// Implemented for closures from [`WebRequest`] to [`WebResponse`].
pub trait FetchAnswers: Send + Sync + 'static {
    /// Answers `request`.
    fn answer(&self, request: &WebRequest) -> WebResponse;
}

impl<F> FetchAnswers for F
where
    F: Fn(&WebRequest) -> WebResponse + Send + Sync + 'static,
{
    fn answer(&self, request: &WebRequest) -> WebResponse {
        self(request)
    }
}

/// A request of a [`Fetcher`] made with [`Fetcher::answered_by`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebRequest {
    /// The link in its normal form, as the server would see it; compare it
    /// with [`is_for`](Self::is_for).
    pub url: String,
    /// The headers set on the request, with lower-case names.
    pub headers: Vec<(String, String)>,
}

impl WebRequest {
    /// A request for `url` without headers, to call a [`FetchAnswers`] of your
    /// own in a test. Requests of a [`Fetcher`] are made by it.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::fetch::{WebRequest, WebResponse};
    ///
    /// fn answer(request: &WebRequest) -> WebResponse {
    ///     match request.header("If-None-Match") {
    ///         Some("\"v1\"") => WebResponse::new(304, ""),
    ///         _ => WebResponse::new(200, "the feed").with_header("ETag", "\"v1\""),
    ///     }
    /// }
    ///
    /// let request = WebRequest::new("https://example.com/feed");
    /// assert_eq!(answer(&request).status(), 200);
    /// let again = request.with_header("If-None-Match", "\"v1\"");
    /// assert_eq!(answer(&again).status(), 304);
    /// ```
    #[must_use]
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            headers: Vec::new(),
        }
    }

    /// Adds a header; its name is kept in lower case.
    #[must_use]
    pub fn with_header(mut self, name: &str, value: impl Into<String>) -> Self {
        let name = name.to_ascii_lowercase();
        self.headers.push((name, value.into()));
        self
    }

    /// The header `name`, in any case.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        let mut headers = self.headers.iter();
        let (_, value) = headers.find(|(known, _)| known.eq_ignore_ascii_case(name))?;
        Some(value)
    }

    /// Whether the request is for `link`, however that is written: `url` is
    /// the link in its normal form, with a `/` after a bare host, the host in
    /// lower case, special characters escaped and no default port.
    ///
    /// The query counts, with the order of its parameters. A `link` that
    /// cannot be read is compared letter by letter.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::fetch::{FetchAnswers, WebRequest, WebResponse};
    ///
    /// fn answer(request: &WebRequest) -> WebResponse {
    ///     // The request's `url` is "https://example.com/".
    ///     if request.is_for("https://example.com") {
    ///         WebResponse::new(200, "Hello")
    ///     } else {
    ///         WebResponse::new(404, "")
    ///     }
    /// }
    /// # fn check(_: impl FetchAnswers) {}
    /// # check(answer);
    /// ```
    #[must_use]
    pub fn is_for(&self, link: &str) -> bool {
        self.url == link || Url::parse(link).is_ok_and(|link| link.as_str() == self.url)
    }
}

/// The answer to a [`WebRequest`].
///
/// # Examples
///
/// ```
/// use rda_http::fetch::WebResponse;
///
/// let answer = WebResponse::new(200, "{\"text\": \"Hello\"}").with_header("ETag", "\"v1\"");
/// # let _ = answer;
/// ```
#[derive(Clone, Debug)]
#[must_use]
pub struct WebResponse {
    status: u16,
    headers: HeaderMap,
    body: Bytes,
    /// There is no answer: the connection failed.
    failure: Option<TransportErrorKind>,
}

impl WebResponse {
    /// An answer with `status` and `body`.
    pub fn new(status: u16, body: impl Into<Bytes>) -> Self {
        Self {
            status,
            headers: HeaderMap::new(),
            body: body.into(),
            failure: None,
        }
    }

    /// No answer: the connection fails, as when the server is down
    /// ([`Connect`](TransportErrorKind::Connect)) or says nothing for too long
    /// ([`Timeout`](TransportErrorKind::Timeout)). The download then ends at
    /// once with [`FetchError::Transport`].
    pub fn failed(kind: TransportErrorKind) -> Self {
        Self {
            failure: Some(kind),
            ..Self::new(0, "")
        }
    }

    /// The HTTP status; 0 for a [failed](Self::failed) connection.
    #[must_use]
    pub fn status(&self) -> u16 {
        self.status
    }

    /// The body.
    #[must_use]
    pub fn body(&self) -> &Bytes {
        &self.body
    }

    /// Adds a header.
    ///
    /// # Panics
    ///
    /// When `name` or `value` cannot be a header: a mistake in the test.
    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        let name = HeaderName::try_from(name).expect("a valid header name");
        let value = HeaderValue::try_from(value).expect("a valid header value");
        self.headers.append(name, value);
        self
    }
}

/// Where a [`Fetcher`] sends its requests.
#[derive(Clone)]
enum Web {
    Internet(reqwest::Client),
    Answers(Arc<dyn FetchAnswers>),
}

/// An answer whose body was not read yet.
enum Opened {
    Internet(reqwest::Response),
    /// The link, and the answer with what is left of its body.
    Made(Url, WebResponse),
}

impl Opened {
    fn status(&self) -> u16 {
        match self {
            Self::Internet(response) => response.status().as_u16(),
            Self::Made(_, response) => response.status,
        }
    }

    fn headers(&self) -> &HeaderMap {
        match self {
            Self::Internet(response) => response.headers(),
            Self::Made(_, response) => &response.headers,
        }
    }

    fn url(&self) -> &Url {
        match self {
            Self::Internet(response) => response.url(),
            Self::Made(url, _) => url,
        }
    }

    fn content_length(&self) -> Option<u64> {
        match self {
            Self::Internet(response) => response.content_length(),
            Self::Made(_, response) => u64::try_from(response.body.len()).ok(),
        }
    }

    async fn chunk(&mut self) -> Result<Option<Bytes>, FetchError> {
        match self {
            Self::Internet(response) => response.chunk().await.map_err(failed),
            Self::Made(_, response) => {
                let body = std::mem::take(&mut response.body);
                Ok((!body.is_empty()).then_some(body))
            }
        }
    }
}

/// Downloads files from links users give, within a [`FetchPolicy`]. Make
/// one and reuse it; cheap to clone. See the [module](self).
#[derive(Clone)]
pub struct Fetcher {
    web: Web,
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
            web: Web::Internet(client.build().map_err(failed)?),
            policy: Arc::new(policy),
            clock: RealClock::new(),
        })
    }

    /// A fetcher with `policy` whose requests `answers` answers, without any
    /// connection: for tests. The policy decides as always which links are
    /// opened and how large an answer may be, except that no host name is
    /// looked up.
    ///
    /// `rda_test::web::MockWeb` is built on this, and is easier to use.
    pub fn answered_by(policy: FetchPolicy, answers: impl FetchAnswers) -> Self {
        Self {
            web: Web::Answers(Arc::new(answers)),
            policy: Arc::new(policy),
            clock: RealClock::new(),
        }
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
        let mut opened = self.follow(url, &HeaderMap::new(), Some(deadline)).await?;
        // The page that comes with an error is not read: it may be larger
        // than the file was allowed to be.
        match opened.status() {
            200 => self.body(&mut opened).await,
            status => Err(FetchError::Status(status)),
        }
    }

    /// A request for `url` that can ask whether the file has changed, and
    /// whose answer has the status and the headers; sent with
    /// [`FetchRequest::send`].
    ///
    /// # Examples
    ///
    /// A feed that is read every ten minutes, but only loaded when there is
    /// something new:
    ///
    /// ```no_run
    /// # async fn example(link: &str, mut tag: Option<String>)
    /// # -> Result<(), Box<dyn std::error::Error>> {
    /// use rda_http::fetch::{FetchPolicy, Fetcher};
    ///
    /// let fetcher = Fetcher::new(FetchPolicy::any_public_host())?;
    /// let answer = fetcher.request(link).if_none_match(tag.as_deref()).send().await?;
    /// match answer.status() {
    ///     200 => {
    ///         tag = answer.etag().map(str::to_owned);
    ///         println!("{} new bytes", answer.body().len());
    ///     }
    ///     304 => println!("nothing new"),
    ///     status => println!("{status}, ask again in {:?}", answer.retry_after()),
    /// }
    /// # let _ = tag;
    /// # Ok(()) }
    /// ```
    pub fn request(&self, url: impl Into<String>) -> FetchRequest<'_> {
        FetchRequest {
            fetcher: self,
            url: url.into(),
            headers: HeaderMap::new(),
            problem: None,
        }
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
        let headers = HeaderMap::new();
        let opened = self.in_time(self.follow(url, &headers, None)).await??;
        if opened.status() != 200 {
            return Err(FetchError::Status(opened.status()));
        }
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

    /// Requests `url` and what it redirects to, until there is an answer that
    /// does not redirect; until `deadline`, when there is one.
    async fn follow(
        &self,
        url: &str,
        headers: &HeaderMap,
        deadline: Option<Mono>,
    ) -> Result<Opened, FetchError> {
        let mut url = Url::parse(url).map_err(|_| FetchError::InvalidUrl("it is not a link"))?;
        let mut headers = headers.clone();
        for _ in 0..=MAX_REDIRECTS {
            self.policy.check(&url)?;
            let opened = self.send(&url, &headers, deadline).await?;
            if !matches!(opened.status(), 301 | 302 | 303 | 307 | 308) {
                return Ok(opened);
            }
            let next = opened
                .headers()
                .get(LOCATION)
                .and_then(|location| location.to_str().ok())
                .and_then(|location| url.join(location).ok())
                .ok_or(FetchError::InvalidUrl("it redirects to nowhere"))?;
            // A key is meant for the server it was given for. What asks for a
            // form or a version of the file goes along: the version is the
            // one that the last server named.
            if next.host_str() != url.host_str() {
                headers = [ACCEPT, IF_NONE_MATCH, IF_MODIFIED_SINCE]
                    .into_iter()
                    .filter_map(|name| Some((name.clone(), headers.get(&name)?.clone())))
                    .collect();
            }
            url = next;
        }
        Err(FetchError::TooManyRedirects)
    }

    async fn send(
        &self,
        url: &Url,
        headers: &HeaderMap,
        deadline: Option<Mono>,
    ) -> Result<Opened, FetchError> {
        match &self.web {
            Web::Internet(client) => {
                let mut request = client.get(url.clone()).headers(headers.clone());
                if let Some(deadline) = deadline {
                    let left = deadline.saturating_duration_since(self.clock.mono());
                    request = request.timeout(left);
                }
                Ok(Opened::Internet(request.send().await.map_err(failed)?))
            }
            Web::Answers(answers) => {
                let text =
                    |value: &HeaderValue| String::from_utf8_lossy(value.as_bytes()).into_owned();
                let request = WebRequest {
                    url: url.as_str().to_owned(),
                    headers: headers
                        .iter()
                        .map(|(name, value)| (name.as_str().to_owned(), text(value)))
                        .collect(),
                };
                let answer = answers.answer(&request);
                match answer.failure {
                    Some(kind) => Err(FetchError::Transport(TransportError::new(kind, None))),
                    None => Ok(Opened::Made(url.clone(), answer)),
                }
            }
        }
    }

    async fn body(&self, opened: &mut Opened) -> Result<Bytes, FetchError> {
        let limit = self.policy.max_bytes;
        let too_large = || FetchError::TooLarge { limit };
        let announced = opened.content_length().unwrap_or(0);
        if usize::try_from(announced).map_or(true, |length| length > limit) {
            return Err(too_large());
        }
        let mut body = BytesMut::new();
        while let Some(chunk) = opened.chunk().await? {
            if body.len() + chunk.len() > limit {
                return Err(too_large());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body.freeze())
    }
}

/// A download with headers, from [`Fetcher::request`].
///
/// Its debug output has the names of the headers and the link without its
/// query, since either may hold a key.
#[must_use = "it is sent with `send`"]
pub struct FetchRequest<'a> {
    fetcher: &'a Fetcher,
    url: String,
    headers: HeaderMap,
    /// A header that cannot be sent, as in [`FetchError::InvalidHeader`].
    problem: Option<Option<String>>,
}

impl fmt::Debug for FetchRequest<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FetchRequest")
            .field("url", &without_query(&self.url))
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// `url` without what follows the path, for debug output.
fn without_query(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or_default()
}

impl FetchRequest<'_> {
    /// Sets the header `name`, such as `Accept` or a key the service gave
    /// you. When the link redirects to another host, only `Accept`,
    /// `If-None-Match` and `If-Modified-Since` go along, so a key stays with
    /// its server.
    ///
    /// A name or value that cannot be in a header, such as one with a line
    /// break, makes [`send`](Self::send) fail with
    /// [`FetchError::InvalidHeader`]. Do not set headers from what a user
    /// typed.
    pub fn header(mut self, name: &str, value: &str) -> Self {
        let Ok(name) = HeaderName::try_from(name) else {
            // Not named: name and value may have been swapped, and the value
            // may be a key.
            self.problem.get_or_insert(None);
            return self;
        };
        match HeaderValue::try_from(value) {
            Ok(mut value) => {
                // Kept out of the debug output: it may be a key.
                value.set_sensitive(true);
                self.headers.insert(name, value);
            }
            Err(_) => {
                self.problem.get_or_insert(Some(name.as_str().to_owned()));
            }
        }
        self
    }

    /// Asks for the file only if it is another version than the one with this
    /// [`etag`](FetchResponse::etag); else the answer is 304 without a body.
    /// `None`, for the first download, asks for the file as always.
    pub fn if_none_match(self, tag: Option<&str>) -> Self {
        match tag {
            Some(tag) => self.header(IF_NONE_MATCH.as_str(), tag),
            None => self,
        }
    }

    /// Asks for the file only if it changed after `date`, the
    /// [`last_modified`](FetchResponse::last_modified) of the download
    /// before, for servers that send no `ETag`.
    pub fn if_modified_since(self, date: Option<&str>) -> Self {
        match date {
            Some(date) => self.header(IF_MODIFIED_SINCE.as_str(), date),
            None => self,
        }
    }

    /// Sends the request, and reads the answer whatever its status is.
    ///
    /// # Errors
    ///
    /// As [`Fetcher::get`], except that a status other than 200 is an answer
    /// too, and [`FetchError::InvalidHeader`] for a header that cannot be
    /// sent.
    pub async fn send(self) -> Result<FetchResponse, FetchError> {
        let Self {
            fetcher,
            url,
            headers,
            problem,
        } = self;
        if let Some(name) = problem {
            return Err(FetchError::InvalidHeader { name });
        }
        let deadline = fetcher.clock.mono() + fetcher.policy.timeout;
        let mut opened = fetcher.follow(&url, &headers, Some(deadline)).await?;
        let body = fetcher.body(&mut opened).await?;
        Ok(FetchResponse {
            status: opened.status(),
            url: opened.url().as_str().to_owned(),
            headers: opened.headers().clone(),
            body,
        })
    }
}

/// The answer to a [`FetchRequest`].
///
/// Its debug output has the names of the headers, the length of the body and
/// the link without its query, not their contents.
#[derive(Clone)]
pub struct FetchResponse {
    status: u16,
    url: String,
    headers: HeaderMap,
    body: Bytes,
}

impl fmt::Debug for FetchResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FetchResponse")
            .field("status", &self.status)
            .field("url", &without_query(&self.url))
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .field("body_bytes", &self.body.len())
            .finish()
    }
}

impl FetchResponse {
    /// The HTTP status: 200 with the file, 304 when it has not changed, or
    /// what went wrong.
    #[must_use]
    pub fn status(&self) -> u16 {
        self.status
    }

    /// Whether the file has not changed since the version asked about.
    #[must_use]
    pub fn is_not_modified(&self) -> bool {
        self.status == 304
    }

    /// The link the answer comes from: the last one it redirected to.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The header `name`, in any case; `None` when it is missing or no text.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name)?.to_str().ok()
    }

    /// The version of the file, for
    /// [`if_none_match`](FetchRequest::if_none_match) next time.
    #[must_use]
    pub fn etag(&self) -> Option<&str> {
        self.header(ETAG.as_str())
    }

    /// When the file changed last, for
    /// [`if_modified_since`](FetchRequest::if_modified_since) next time.
    #[must_use]
    pub fn last_modified(&self) -> Option<&str> {
        self.header(LAST_MODIFIED.as_str())
    }

    /// How long a busy server asks to wait before the next request
    /// (`Retry-After` in seconds). A server may also name a date there: read
    /// it with [`header`](Self::header).
    #[must_use]
    pub fn retry_after(&self) -> Option<Duration> {
        let seconds = self.header(RETRY_AFTER.as_str())?.trim().parse().ok()?;
        Some(Duration::from_secs(seconds))
    }

    /// The file, or the text a server sends with an error.
    #[must_use]
    pub fn body(&self) -> &Bytes {
        &self.body
    }

    /// The file, taken out.
    #[must_use]
    pub fn into_body(self) -> Bytes {
        self.body
    }
}

/// An open link, from [`Fetcher::open`]. Dropping it closes the connection.
pub struct FetchStream {
    response: Opened,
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
        fetcher.in_time(response.chunk()).await?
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
    /// A header set with [`FetchRequest::header`] cannot be sent, and neither
    /// was the request: a mistake in the program, not in the link.
    #[non_exhaustive]
    InvalidHeader {
        /// The header whose value is not valid, in lower case; `None` when it
        /// is the name that is not valid.
        name: Option<String>,
    },
    /// The policy does not allow this host.
    #[non_exhaustive]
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
    #[non_exhaustive]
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
            Self::InvalidHeader { name: Some(name) } => write!(
                f,
                "the request was not sent: the value of its header `{name}` is not valid; \
                 remove line breaks and other control characters"
            ),
            Self::InvalidHeader { name: None } => f.write_str(
                "the request was not sent: a header has a name that is not valid; \
                 use letters, digits and hyphens",
            ),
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
