//! The handshake with a SOCKS5 proxy (RFC 1928), with or without a user
//! name and password (RFC 1929).

use std::io::{Error, ErrorKind};
use std::net::IpAddr;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The version of the protocol, and of the login inside it.
const VERSION: u8 = 5;
const LOGIN_VERSION: u8 = 1;

/// Ways to log in (RFC 1928, section 3).
const NO_LOGIN: u8 = 0;
const USER_AND_PASSWORD: u8 = 2;

/// The command to open a connection, and the kinds of addresses (sections 4
/// and 5).
const CONNECT: u8 = 1;
const IPV4: u8 = 1;
const NAME: u8 = 3;
const IPV6: u8 = 4;

/// Where the proxy should connect to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Target<'a> {
    /// A host whose address the proxy looks up.
    Name(&'a str),
    /// An address.
    Address(IpAddr),
}

/// Why the proxy made no connection.
#[derive(Debug)]
pub(super) enum SocksError {
    /// The connection to the proxy failed, or it does not speak SOCKS5.
    Io(Error),
    /// It wants a user name and password, and there is none.
    LoginNeeded,
    /// It did not accept the user name and password.
    LoginRefused,
    /// It did not connect to the target, for the reason given.
    Refused(&'static str),
}

impl From<Error> for SocksError {
    fn from(error: Error) -> Self {
        Self::Io(error)
    }
}

/// Asks the proxy at the other end of `stream` for a connection to `port` of
/// `target`, after which `stream` is that connection. `login` is the user
/// name and password, each of 1 to 255 bytes.
pub(super) async fn connect<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    login: Option<(&str, &str)>,
    target: Target<'_>,
    port: u16,
) -> Result<(), SocksError> {
    // With a login, the proxy may still choose to go without.
    let hello: &[u8] = match login {
        Some(_) => &[VERSION, 2, NO_LOGIN, USER_AND_PASSWORD],
        None => &[VERSION, 1, NO_LOGIN],
    };
    send(stream, hello).await?;
    let [version, method] = read(stream).await?;
    if version != VERSION {
        return Err(invalid("it is no SOCKS5 proxy"));
    }
    match (method, login) {
        (NO_LOGIN, _) => {}
        (USER_AND_PASSWORD, Some((user, password))) => {
            let mut request = vec![LOGIN_VERSION];
            push_text(&mut request, user)?;
            push_text(&mut request, password)?;
            send(stream, &request).await?;
            let [_, status] = read(stream).await?;
            if status != 0 {
                return Err(SocksError::LoginRefused);
            }
        }
        (_, None) => return Err(SocksError::LoginNeeded),
        // 0xFF: none of the offered ways, so not this login either.
        (_, Some(_)) => return Err(SocksError::LoginRefused),
    }

    let mut request = vec![VERSION, CONNECT, 0];
    match target {
        Target::Address(IpAddr::V4(address)) => {
            request.push(IPV4);
            request.extend(address.octets());
        }
        Target::Address(IpAddr::V6(address)) => {
            request.push(IPV6);
            request.extend(address.octets());
        }
        Target::Name(name) => {
            request.push(NAME);
            push_text(&mut request, name)?;
        }
    }
    request.extend(port.to_be_bytes());
    send(stream, &request).await?;

    let [version, status, _, kind] = read(stream).await?;
    if version != VERSION {
        return Err(invalid("its answer is not SOCKS5"));
    }
    if status != 0 {
        return Err(SocksError::Refused(reason(status)));
    }
    // The address the proxy connects from. Nobody needs it, but it stands
    // before the first byte of the target.
    let left = match kind {
        IPV4 => 4,
        IPV6 => 16,
        NAME => usize::from(read::<1, _>(stream).await?[0]),
        _ => return Err(invalid("its answer has an unknown kind of address")),
    };
    let mut rest = [0; 255 + 2];
    stream.read_exact(&mut rest[..left + 2]).await?;
    Ok(())
}

async fn send<S: AsyncWrite + Unpin>(stream: &mut S, bytes: &[u8]) -> Result<(), SocksError> {
    stream.write_all(bytes).await?;
    stream.flush().await?;
    Ok(())
}

async fn read<const N: usize, S: AsyncRead + Unpin>(stream: &mut S) -> Result<[u8; N], SocksError> {
    let mut bytes = [0; N];
    stream.read_exact(&mut bytes).await?;
    Ok(bytes)
}

/// Appends `text` with its length in front.
fn push_text(request: &mut Vec<u8>, text: &str) -> Result<(), SocksError> {
    let length = u8::try_from(text.len())
        .map_err(|_| invalid("the host, the user name or the password is over 255 bytes long"))?;
    request.push(length);
    request.extend(text.as_bytes());
    Ok(())
}

fn invalid(problem: &'static str) -> SocksError {
    SocksError::Io(Error::new(ErrorKind::InvalidData, problem))
}

/// What a status other than 0 means (RFC 1928, section 6).
fn reason(status: u8) -> &'static str {
    match status {
        2 => "its rules do not allow the connection",
        3 => "it cannot reach the network",
        4 => "it cannot reach the host",
        5 => "the host refused the connection",
        6 => "the connection took too long",
        7 => "it does not open connections for others",
        8 => {
            "it does not know this kind of address; try socks5h:// instead of socks5://, or the \
             other way round"
        }
        _ => "it failed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs a handshake against a proxy that sends `answers` one after the
    /// other. Returns the result, what the proxy was sent, and what the
    /// connection still holds afterwards.
    async fn handshake(
        login: Option<(&str, &str)>,
        target: Target<'_>,
        answers: &[u8],
    ) -> (Result<(), SocksError>, Vec<u8>, Vec<u8>) {
        let (mut ours, mut theirs) = tokio::io::duplex(1024);
        theirs.write_all(answers).await.unwrap();
        // Nothing follows, so a handshake that waits for more ends.
        theirs.shutdown().await.unwrap();
        let result = connect(&mut ours, login, target, 443).await;
        ours.shutdown().await.unwrap();
        let (mut sent, mut left) = (Vec::new(), Vec::new());
        theirs.read_to_end(&mut sent).await.unwrap();
        ours.read_to_end(&mut left).await.unwrap();
        (result, sent, left)
    }

    #[tokio::test]
    async fn a_name_is_sent_as_it_is_and_the_connection_begins_after_the_answer() {
        let answers = b"\x05\x00\x05\x00\x00\x01\x0a\x00\x00\x01\x12\x34first";
        let (result, sent, left) = handshake(None, Target::Name("a.test"), answers).await;
        result.unwrap();
        assert_eq!(sent, b"\x05\x01\x00\x05\x01\x00\x03\x06a.test\x01\xbb");
        assert_eq!(left, b"first");
    }

    #[tokio::test]
    async fn a_login_is_sent_when_the_proxy_asks_for_it() {
        let login = Some(("bot", "pass"));
        let address = Target::Address("192.0.2.7".parse().unwrap());
        // The proxy answers with a name of its own as the address.
        let answers = b"\x05\x02\x01\x00\x05\x00\x00\x03\x02ab\x00\x01";
        let (result, sent, left) = handshake(login, address, answers).await;
        result.unwrap();
        assert_eq!(
            sent,
            b"\x05\x02\x00\x02\x01\x03bot\x04pass\x05\x01\x00\x01\xc0\x00\x02\x07\x01\xbb"
        );
        assert_eq!(left, b"");

        // It may also let the bot in without.
        let address = Target::Address("2001:db8::1".parse().unwrap());
        let mut answers = b"\x05\x00\x05\x00\x00\x04".to_vec();
        answers.extend([0; 18]);
        let (result, sent, _) = handshake(login, address, &answers).await;
        result.unwrap();
        assert!(sent.starts_with(b"\x05\x02\x00\x02\x05\x01\x00\x04\x20\x01\x0d\xb8"));
    }

    #[tokio::test]
    async fn a_refusal_says_why() {
        let name = Target::Name("a.test");
        let login = Some(("bot", "wrong"));
        let (result, ..) = handshake(None, name, b"\x05\xff").await;
        assert!(matches!(result, Err(SocksError::LoginNeeded)), "{result:?}");
        for answers in [&b"\x05\xff"[..], b"\x05\x02\x01\x01"] {
            let (result, ..) = handshake(login, name, answers).await;
            assert!(
                matches!(result, Err(SocksError::LoginRefused)),
                "{result:?}"
            );
        }
        let (result, ..) = handshake(None, name, b"\x05\x00\x05\x02\x00\x01").await;
        assert!(
            matches!(result, Err(SocksError::Refused(why)) if why.contains("rules")),
            "{result:?}"
        );
        for answers in [&b"HTTP/1.1 400"[..], b"\x05", b"\x05\x00\x05\x00\x00\x09"] {
            let (result, ..) = handshake(None, name, answers).await;
            assert!(matches!(result, Err(SocksError::Io(_))), "{result:?}");
        }
        let long = "x".repeat(256);
        let (result, sent, _) = handshake(Some(("bot", &long)), name, b"\x05\x02").await;
        assert!(matches!(result, Err(SocksError::Io(_))), "{result:?}");
        assert_eq!(sent, b"\x05\x02\x00\x02", "no part of a login leaves");
    }
}
