//! [`NetworkProxy`]: the HTTP proxy a machine must use to reach the
//! internet, for RDA's connections to Discord.
//!
//! Some networks (companies, schools, some hosting providers) allow
//! connections to the outside only through an HTTP proxy. RDA opens a
//! *tunnel* through it: it asks the proxy with `CONNECT discord.com:443`
//! for a connection to Discord and speaks TLS through that, so the proxy
//! sees the names of the hosts but never a request, the bot token or an
//! event.
//!
//! This is not the REST proxy or the gateway proxy of `rda-proxy`, which
//! share a bot's rate limits and events between processes.
//!
//! # Which connections use it
//!
//! REST requests (`rda-http`) and gateway connections (`rda-gateway`),
//! when their address is `https://` or `wss://`. Never:
//!
//! - an address without TLS (`http://`, `ws://`): the proxy would read
//!   the token. Such addresses are services in the bot's own network, for
//!   example a REST proxy or Lavalink;
//! - the machine itself (`localhost`, `127.0.0.0/8`, `::1`);
//! - a host the settings [except](NetworkProxy::except);
//! - voice. Voice audio is UDP, which an HTTP proxy cannot carry, so a bot
//!   behind one that blocks everything else cannot play audio.
//!
//! # Default
//!
//! Without a setting, both read the variables most programs know (see
//! [`NetworkProxy::from_env`]).

use std::fmt;
use std::net::IpAddr;

/// The outbound HTTP proxy of connections to Discord, and the hosts that
/// are reached without it.
///
/// The default is [`from_env`](Self::from_env). See the [module
/// documentation](self) for what goes through the proxy.
///
/// The `Debug` output shows the proxy's address, never its user name or
/// password.
///
/// # Examples
///
/// ```
/// use rda_rt::proxy::NetworkProxy;
///
/// let proxy = NetworkProxy::new("http://bot:s3cret@proxy.example:3128")
///     .unwrap()
///     .except("internal.example, 10.0.0.0/8");
///
/// let server = proxy.server_for("discord.com", 443).unwrap().unwrap();
/// assert_eq!((server.host(), server.port()), ("proxy.example", 3128));
/// assert!(proxy.server_for("api.internal.example", 443).unwrap().is_none());
/// assert!(!format!("{proxy:?}").contains("s3cret"));
/// ```
#[derive(Clone, Debug)]
pub struct NetworkProxy {
    server: Setting,
    except: Exceptions,
}

/// What the settings say about the proxy.
#[derive(Clone, Debug)]
enum Setting {
    None,
    Server(ProxyServer),
    /// The environment names a proxy RDA cannot use.
    Unusable(InvalidNetworkProxy),
}

impl Default for NetworkProxy {
    /// The proxy of the environment ([`from_env`](Self::from_env)).
    fn default() -> Self {
        Self::from_env()
    }
}

impl NetworkProxy {
    /// The proxy at `url`: `http://host:port`, with a user name and
    /// password if it asks for them (`http://user:password@host:port`,
    /// characters such as `@` percent-encoded). `https://` connects to the
    /// proxy itself over TLS. Without a scheme it is `http://`; without a
    /// port, 80 or 443 by the scheme.
    ///
    /// Every host but the machine itself is reached through it; list
    /// others with [`except`](Self::except). `NO_PROXY` is not read.
    ///
    /// # Errors
    ///
    /// [`InvalidNetworkProxy`] when `url` names no host, has a port that is
    /// not a number from 1 to 65535, or is of another kind (`socks5://`),
    /// which is not supported.
    pub fn new(url: &str) -> Result<Self, InvalidNetworkProxy> {
        Ok(Self {
            server: Setting::Server(ProxyServer::parse(url)?),
            except: Exceptions::default(),
        })
    }

    /// No proxy: every connection is made directly, whatever the
    /// environment says.
    #[must_use]
    pub fn none() -> Self {
        Self {
            server: Setting::None,
            except: Exceptions::default(),
        }
    }

    /// The proxy the environment names, as for `curl` and most other
    /// programs:
    ///
    /// - `HTTPS_PROXY`, or else `ALL_PROXY`: the proxy, written as for
    ///   [`new`](Self::new).
    /// - `NO_PROXY`: the hosts to reach without it, written as for
    ///   [`except`](Self::except).
    ///
    /// Each is also read in lower case (`https_proxy`), and an empty one
    /// counts as unset. `HTTP_PROXY` is for addresses without TLS, which
    /// RDA never sends through a proxy, so it is not read. Without any of
    /// them there is no proxy.
    ///
    /// A variable that names a proxy RDA cannot use (`socks5://`) does not
    /// fail here and is not ignored either, since the connection would then
    /// go out directly without anyone noticing: every connection it is
    /// meant for fails with [`InvalidNetworkProxy`], which says what to
    /// change.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_variables(|name| std::env::var(name).ok())
    }

    fn from_variables(variable: impl Fn(&str) -> Option<String>) -> Self {
        let read = |names: [&'static str; 2]| {
            names
                .into_iter()
                .filter_map(|name| Some((name, variable(name)?)))
                .find(|(_, value)| !value.trim().is_empty())
        };
        let named =
            read(["HTTPS_PROXY", "https_proxy"]).or_else(|| read(["ALL_PROXY", "all_proxy"]));
        let server = match named {
            None => Setting::None,
            Some((name, value)) => match ProxyServer::parse(&value) {
                Ok(server) => Setting::Server(server),
                Err(error) => Setting::Unusable(InvalidNetworkProxy {
                    variable: Some(name),
                    ..error
                }),
            },
        };
        let except = read(["NO_PROXY", "no_proxy"])
            .map(|(_, list)| Exceptions::parse(&list))
            .unwrap_or_default();
        Self { server, except }
    }

    /// Reaches the hosts in `list` without the proxy, in addition to those
    /// excepted before. The list is comma-separated, in the form of
    /// `NO_PROXY`:
    ///
    /// - `example.com` or `.example.com`: the domain and everything below
    ///   it;
    /// - `192.0.2.7`, `2001:db8::1` or a network such as `10.0.0.0/8`: an
    ///   address written as such (names are not resolved to compare them);
    /// - any of these with a port (`example.com:8443`): that port only;
    /// - `*`: every host.
    #[must_use]
    pub fn except(mut self, list: &str) -> Self {
        self.except.0.extend(Exceptions::parse(list).0);
        self
    }

    /// The proxy itself, whatever host it is asked for; `None` without one,
    /// and for one that cannot be used.
    #[must_use]
    pub fn server(&self) -> Option<&ProxyServer> {
        match &self.server {
            Setting::Server(server) => Some(server),
            Setting::None | Setting::Unusable(_) => None,
        }
    }

    /// The proxy to reach `host` (a name or an address, without a port) on
    /// `port` through; `None` to connect directly.
    ///
    /// For code that opens its own connections; RDA's clients ask by
    /// themselves. Only ask for connections with TLS (see the [module
    /// documentation](self)).
    ///
    /// # Errors
    ///
    /// [`InvalidNetworkProxy`] when the environment names a proxy for the
    /// host that cannot be used. Do not connect directly then: the machine
    /// is set up not to.
    pub fn server_for(
        &self,
        host: &str,
        port: u16,
    ) -> Result<Option<&ProxyServer>, InvalidNetworkProxy> {
        if matches!(self.server, Setting::None) {
            return Ok(None);
        }
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let address = host.parse::<IpAddr>().ok();
        let this_machine = host == "localhost"
            || host.ends_with(".localhost")
            || address.is_some_and(|address| address.is_loopback());
        if this_machine || self.except.contain(&host, address, port) {
            return Ok(None);
        }
        match &self.server {
            Setting::None => Ok(None),
            Setting::Server(server) => Ok(Some(server)),
            Setting::Unusable(error) => Err(error.clone()),
        }
    }
}

/// The address of an HTTP proxy and how to authenticate to it.
///
/// Read from a [`NetworkProxy`] with
/// [`server_for`](NetworkProxy::server_for). `Display` and `Debug` show
/// the address only.
#[derive(Clone, PartialEq, Eq)]
pub struct ProxyServer {
    tls: bool,
    host: String,
    port: u16,
    /// The value of `Proxy-Authorization`.
    authorization: Option<String>,
}

impl ProxyServer {
    fn parse(url: &str) -> Result<Self, InvalidNetworkProxy> {
        let invalid = |problem| InvalidNetworkProxy {
            variable: None,
            problem,
        };
        let url = url.trim();
        let (scheme, rest) = url.split_once("://").unwrap_or(("http", url));
        let tls = match scheme.to_ascii_lowercase().as_str() {
            "http" => false,
            "https" => true,
            scheme if scheme.starts_with("socks") => return Err(invalid(Problem::Socks)),
            _ => return Err(invalid(Problem::Scheme)),
        };
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        let (user, address) = match authority.rsplit_once('@') {
            Some((user, address)) => (Some(user), address),
            None => (None, authority),
        };
        let (host, port) = split_port(address);
        let port = match port {
            None | Some("") => {
                if tls {
                    443
                } else {
                    80
                }
            }
            Some(port) => port
                .parse()
                .ok()
                .filter(|port| *port != 0)
                .ok_or_else(|| invalid(Problem::Port))?,
        };
        let host = host.trim_start_matches('[').trim_end_matches(']');
        // The host goes into a request line and a header.
        if host.is_empty() || !host.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(invalid(Problem::Host));
        }
        let authorization = user.map(|user| {
            let (name, password) = user.split_once(':').unwrap_or((user, ""));
            let mut pair = percent_decode(name);
            pair.push(b':');
            pair.extend(percent_decode(password));
            format!("Basic {}", base64(&pair))
        });
        Ok(Self {
            tls,
            host: host.to_ascii_lowercase(),
            port,
            authorization,
        })
    }

    /// The host name or address, without brackets around an IPv6 address.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The port.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Whether the connection to the proxy itself uses TLS (`https://`).
    #[must_use]
    pub fn is_tls(&self) -> bool {
        self.tls
    }

    /// The value of the `Proxy-Authorization` header to send with
    /// `CONNECT`, when the settings hold a user name. A secret: it holds
    /// the password, only encoded.
    #[must_use]
    pub fn authorization(&self) -> Option<&str> {
        self.authorization.as_deref()
    }
}

impl fmt::Display for ProxyServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let scheme = if self.tls { "https" } else { "http" };
        if self.host.contains(':') {
            write!(f, "{scheme}://[{}]:{}", self.host, self.port)
        } else {
            write!(f, "{scheme}://{}:{}", self.host, self.port)
        }
    }
}

impl fmt::Debug for ProxyServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyServer")
            .field("url", &format_args!("{self}"))
            .field("authorization", &self.authorization.as_ref().map(|_| "***"))
            .finish()
    }
}

/// The settings name an outbound proxy RDA cannot use.
///
/// Its message says why and what to change. It never shows the proxy's
/// URL, which can hold a password.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidNetworkProxy {
    /// The variable the proxy came from.
    variable: Option<&'static str>,
    problem: Problem,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Problem {
    Socks,
    Scheme,
    Host,
    Port,
}

impl InvalidNetworkProxy {
    /// The environment variable that names the proxy; `None` for one given
    /// in code.
    #[must_use]
    pub fn variable(&self) -> Option<&'static str> {
        self.variable
    }
}

impl fmt::Display for InvalidNetworkProxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.variable {
            Some(name) => write!(f, "the network proxy in {name} cannot be used: ")?,
            None => f.write_str("the network proxy cannot be used: ")?,
        }
        f.write_str(match self.problem {
            Problem::Socks => {
                "SOCKS proxies are not supported; give the address of an HTTP proxy \
                 (http://host:port)"
            }
            Problem::Scheme => "its URL must start with http:// or https://",
            Problem::Host => "its URL names no host; write it as http://host:port",
            Problem::Port => "its port must be a number from 1 to 65535",
        })?;
        if self.variable.is_some() {
            f.write_str(
                ". Change the variable, list the host in NO_PROXY, or set \
                 `NetworkProxy::none()` to connect directly",
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for InvalidNetworkProxy {}

/// The hosts reached without the proxy.
#[derive(Clone, Debug, Default)]
struct Exceptions(Vec<Exception>);

#[derive(Clone, Debug)]
struct Exception {
    host: Pattern,
    /// Only this port, if named.
    port: Option<u16>,
}

#[derive(Clone, Debug)]
enum Pattern {
    Any,
    /// The domain and its subdomains, in lower case, without a leading dot.
    Domain(String),
    /// Addresses whose first `u8` bits match.
    Network(IpAddr, u8),
}

impl Exceptions {
    fn parse(list: &str) -> Self {
        Self(list.split(',').filter_map(Exception::parse).collect())
    }

    fn contain(&self, host: &str, address: Option<IpAddr>, port: u16) -> bool {
        self.0.iter().any(|exception| {
            exception.port.is_none_or(|only| only == port)
                && match &exception.host {
                    Pattern::Any => true,
                    Pattern::Domain(domain) => host
                        .strip_suffix(domain.as_str())
                        .is_some_and(|below| below.is_empty() || below.ends_with('.')),
                    Pattern::Network(network, bits) => {
                        address.is_some_and(|address| same_network(address, *network, *bits))
                    }
                }
        })
    }
}

impl Exception {
    fn parse(entry: &str) -> Option<Self> {
        let entry = entry.trim().to_ascii_lowercase();
        // An address first: the colons of IPv6 are not a port.
        if let Some(host) = network(&entry) {
            return Some(Self { host, port: None });
        }
        let (host, port) = split_port(&entry);
        let port = match port {
            Some(port) => Some(port.parse().ok()?),
            None => None,
        };
        let host = network(host.trim_start_matches('[').trim_end_matches(']')).or_else(|| {
            let domain = host.trim_start_matches("*.").trim_matches('.');
            match domain {
                "" => None,
                "*" => Some(Pattern::Any),
                domain => Some(Pattern::Domain(domain.to_owned())),
            }
        })?;
        Some(Self { host, port })
    }
}

/// Reads an address or a network (`10.0.0.0/8`).
fn network(text: &str) -> Option<Pattern> {
    let (address, bits) = match text.split_once('/') {
        Some((address, bits)) => (address, Some(bits)),
        None => (text, None),
    };
    let address: IpAddr = address.parse().ok()?;
    let longest = if address.is_ipv4() { 32 } else { 128 };
    let bits = match bits {
        Some(bits) => bits.parse().ok().filter(|bits| *bits <= longest)?,
        None => longest,
    };
    Some(Pattern::Network(address, bits))
}

/// Whether the first `bits` bits of both addresses are the same.
fn same_network(address: IpAddr, network: IpAddr, bits: u8) -> bool {
    let (address, network, width) = match (address, network) {
        (IpAddr::V4(a), IpAddr::V4(b)) => (u128::from(a.to_bits()), u128::from(b.to_bits()), 32),
        (IpAddr::V6(a), IpAddr::V6(b)) => (a.to_bits(), b.to_bits(), 128),
        _ => return false,
    };
    let ignored = u32::from(width - bits.min(width));
    // `None` when all 128 bits are ignored.
    (address ^ network).checked_shr(ignored).unwrap_or(0) == 0
}

/// Splits `host:port`, leaving the colons inside `[...]` alone.
fn split_port(address: &str) -> (&str, Option<&str>) {
    let after_brackets = address.rfind(']').map_or(0, |end| end + 1);
    match address[after_brackets..].rfind(':') {
        Some(colon) => {
            let colon = after_brackets + colon;
            (&address[..colon], Some(&address[colon + 1..]))
        }
        None => (address, None),
    }
}

fn percent_decode(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let hex = |at: usize| {
        let digit = char::from(*bytes.get(at)?).to_digit(16)?;
        u8::try_from(digit).ok()
    };
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        match (bytes[at], hex(at + 1), hex(at + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high << 4) | low);
                at += 3;
            }
            (byte, ..) => {
                out.push(byte);
                at += 1;
            }
        }
    }
    out
}

/// Standard base64 with padding (RFC 4648, section 4).
fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let byte = |at: usize| u32::from(chunk.get(at).copied().unwrap_or(0));
        let group = (byte(0) << 16) | (byte(1) << 8) | byte(2);
        for digit in 0..4 {
            if digit <= chunk.len() {
                let index = (group >> (18 - 6 * digit)) & 63;
                out.push(char::from(DIGITS[index as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(variables: &[(&str, &str)]) -> NetworkProxy {
        NetworkProxy::from_variables(|name| {
            variables
                .iter()
                .find(|(known, _)| *known == name)
                .map(|(_, value)| (*value).to_owned())
        })
    }

    fn server(proxy: &NetworkProxy) -> Option<String> {
        proxy
            .server_for("discord.com", 443)
            .unwrap()
            .map(ToString::to_string)
    }

    #[test]
    fn urls_are_read_in_their_usual_forms() {
        let read = |url| server(&NetworkProxy::new(url).unwrap()).unwrap();
        assert_eq!(
            read("http://proxy.example:3128"),
            "http://proxy.example:3128"
        );
        assert_eq!(read("proxy.example:3128/"), "http://proxy.example:3128");
        assert_eq!(read(" HTTP://Proxy.Example "), "http://proxy.example:80");
        assert_eq!(read("https://proxy.example"), "https://proxy.example:443");
        assert_eq!(
            read("http://[2001:db8::1]:8080"),
            "http://[2001:db8::1]:8080"
        );
        for bad in [
            "",
            "http://",
            "http://:80",
            "http://host:0",
            "http://host:99999",
            "http://a b:80",
            "socks5://host:1080",
            "ftp://host",
        ] {
            assert!(NetworkProxy::new(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn credentials_are_decoded_and_never_shown() {
        let proxy = NetworkProxy::new("http://Aladdin:open%20ses%40me@proxy.example:1").unwrap();
        let server = proxy.server_for("discord.com", 443).unwrap().unwrap();
        // "Aladdin:open ses@me"
        assert_eq!(
            server.authorization(),
            Some("Basic QWxhZGRpbjpvcGVuIHNlc0BtZQ==")
        );
        let shown = format!("{proxy:?} {server} {server:?}");
        for secret in ["Aladdin", "open", "QWxh"] {
            assert!(!shown.contains(secret), "{shown}");
        }
        let error = NetworkProxy::new("socks5://user:hunter2@host").unwrap_err();
        assert!(!format!("{error} {error:?}").contains("hunter2"));
    }

    #[test]
    fn base64_pads_every_length() {
        for (plain, encoded) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v")] {
            assert_eq!(base64(plain.as_bytes()), encoded);
        }
    }

    #[test]
    fn the_environment_names_the_proxy_in_the_usual_order() {
        assert_eq!(server(&env(&[])), None);
        assert_eq!(server(&env(&[("HTTPS_PROXY", " ")])), None);
        assert_eq!(server(&env(&[("HTTP_PROXY", "http://plain:1")])), None);
        assert_eq!(
            server(&env(&[
                ("all_proxy", "socks5://all:3"),
                ("https_proxy", "http://lower:2")
            ])),
            Some("http://lower:2".to_owned())
        );
        assert_eq!(
            server(&env(&[
                ("https_proxy", "http://lower:2"),
                ("HTTPS_PROXY", "http://upper:1")
            ])),
            Some("http://upper:1".to_owned())
        );
        assert_eq!(
            server(&env(&[("ALL_PROXY", "all:3")])),
            Some("http://all:3".to_owned())
        );
    }

    #[test]
    fn an_unusable_variable_fails_the_connections_it_is_meant_for() {
        let proxy = env(&[
            ("ALL_PROXY", "socks5://user:hunter2@host:1080"),
            ("NO_PROXY", "internal.example"),
        ]);
        let error = proxy.server_for("discord.com", 443).unwrap_err();
        assert_eq!(error.variable(), Some("ALL_PROXY"));
        let message = error.to_string();
        assert!(
            message.contains("ALL_PROXY") && message.contains("SOCKS"),
            "{message}"
        );
        assert!(!message.contains("hunter2"));
        assert_eq!(proxy.server_for("internal.example", 443), Ok(None));
        assert_eq!(proxy.server_for("127.0.0.1", 443), Ok(None));
    }

    #[test]
    fn excepted_hosts_and_the_machine_itself_are_reached_directly() {
        let proxy = NetworkProxy::new("http://proxy.example:3128")
            .unwrap()
            .except(
                "example.com, .Example.org,*.example.net, 192.0.2.7, 10.0.0.0/8, 2001:db8::/32, \
                 port.example:8443, ,",
            )
            .except("late.example");
        let direct = |host| proxy.server_for(host, 443).unwrap().is_none();
        for host in [
            "example.com",
            "api.example.com",
            "EXAMPLE.com.",
            "example.org",
            "a.b.example.net",
            "192.0.2.7",
            "10.200.0.1",
            "[2001:db8::5]",
            "late.example",
            "localhost",
            "127.0.0.9",
            "[::1]",
        ] {
            assert!(direct(host), "{host}");
        }
        for host in [
            "discord.com",
            "notexample.com",
            "example.com.evil.test",
            "192.0.2.8",
            "11.0.0.1",
            "2001:db9::5",
            "port.example",
        ] {
            assert!(!direct(host), "{host}");
        }
        assert_eq!(proxy.server_for("port.example", 8443), Ok(None));
        assert_eq!(server(&NetworkProxy::new("p:1").unwrap().except("*")), None);
        assert_eq!(server(&NetworkProxy::none()), None);
    }
}
