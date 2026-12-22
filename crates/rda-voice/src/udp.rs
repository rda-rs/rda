//! The UDP side of a voice session: the socket and IP discovery.
//!
//! discord: discord-api-docs developers/topics/voice-connections.mdx,
//! "IP Discovery": a 74-byte request (type 1, length 70, SSRC, 64 zero
//! bytes of address, 2 bytes of port) is answered with type 2 carrying the
//! external address as a NUL-terminated string and the external port,
//! all numbers big-endian.

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use rda_base::time::{Clock, Mono};
use tokio::net::UdpSocket;

/// The size of an IP discovery request and response.
pub(crate) const DISCOVERY_LEN: usize = 74;
const REQUEST: u16 = 1;
const RESPONSE: u16 = 2;
/// The length field: the message without type and length.
const BODY_LEN: u16 = 70;

/// How often a discovery request is sent before giving up, and how long
/// each waits for its answer. UDP may drop a request.
const DISCOVERY_ATTEMPTS: u32 = 5;
const DISCOVERY_WAIT: Duration = Duration::from_secs(1);

/// How often the UDP connection is kept open. Without outgoing audio (a
/// paused or listening bot) a router in between forgets the way back, and
/// incoming audio stops.
///
/// Discord does not document it; its own client and the established voice
/// libraries send a counter of 8 bytes at this interval.
#[cfg(not(test))]
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);
#[cfg(test)]
const KEEPALIVE_INTERVAL: Duration = Duration::from_millis(200);
#[cfg(test)]
pub(crate) const KEEPALIVE_LEN: usize = 8;

/// Sends keepalive packets on a session's socket.
pub(crate) struct Keepalive {
    socket: std::sync::Arc<std::net::UdpSocket>,
    count: u64,
    /// When the next one is due.
    pub(crate) next: Mono,
}

impl Keepalive {
    pub(crate) fn new(socket: std::sync::Arc<std::net::UdpSocket>, now: Mono) -> Self {
        Self {
            socket,
            count: 0,
            next: now.saturating_add(KEEPALIVE_INTERVAL),
        }
    }

    /// Sends one if it is due.
    pub(crate) fn tick(&mut self, now: Mono) {
        if now < self.next {
            return;
        }
        // The socket does not block. A lost packet does not matter: more
        // follow, and a broken connection shows on the websocket.
        if let Err(error) = self.socket.send(&self.count.to_le_bytes()) {
            tracing::trace!(%error, "a voice keepalive was not sent");
        }
        self.count = self.count.wrapping_add(1);
        self.next = now.saturating_add(KEEPALIVE_INTERVAL);
    }
}

/// The IP discovery request for `ssrc`.
pub(crate) fn discovery_request(ssrc: u32) -> [u8; DISCOVERY_LEN] {
    let mut packet = [0; DISCOVERY_LEN];
    packet[..2].copy_from_slice(&REQUEST.to_be_bytes());
    packet[2..4].copy_from_slice(&BODY_LEN.to_be_bytes());
    packet[4..8].copy_from_slice(&ssrc.to_be_bytes());
    packet
}

/// Reads an IP discovery response: the external address and port, or
/// `None` when `packet` is not a valid response.
pub(crate) fn parse_discovery(packet: &[u8]) -> Option<(IpAddr, u16)> {
    if packet.len() != DISCOVERY_LEN || packet[..2] != RESPONSE.to_be_bytes() {
        return None;
    }
    let address = &packet[8..72];
    let end = address.iter().position(|byte| *byte == 0)?;
    let address = std::str::from_utf8(&address[..end]).ok()?.parse().ok()?;
    let port = u16::from_be_bytes([packet[72], packet[73]]);
    Some((address, port))
}

/// Opens a UDP socket connected to the voice server at `server`: the
/// async socket for IP discovery and receiving, and a non-blocking handle
/// to the same socket for the mixer thread to send from without a
/// runtime.
///
/// # Errors
///
/// When the socket cannot be bound, connected or registered with the
/// runtime.
pub(crate) fn connect(server: SocketAddr) -> io::Result<(UdpSocket, std::net::UdpSocket)> {
    let local: SocketAddr = if server.is_ipv4() {
        (std::net::Ipv4Addr::UNSPECIFIED, 0).into()
    } else {
        (std::net::Ipv6Addr::UNSPECIFIED, 0).into()
    };
    // Binding and connecting a UDP socket do not block.
    let socket = std::net::UdpSocket::bind(local)?;
    socket.connect(server)?;
    socket.set_nonblocking(true)?;
    let sender = socket.try_clone()?;
    Ok((UdpSocket::from_std(socket)?, sender))
}

/// Whether `error` is an ICMP error a connected UDP socket reports (on
/// Windows as a reset, elsewhere as a refused connection): the answer to
/// an earlier packet, such as one sent before the voice server listened,
/// and no reason to stop waiting for the answer to the next one.
fn is_icmp_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionRefused
    )
}

/// Finds the external address and port of `socket` with IP discovery.
///
/// ICMP errors (see [`is_icmp_error`]) do not end it: it keeps sending and
/// waiting until its attempts are used up.
///
/// # Errors
///
/// When sending fails for another reason, or no valid answer arrives
/// after several attempts ([`io::ErrorKind::TimedOut`]).
pub(crate) async fn discover(
    socket: &UdpSocket,
    ssrc: u32,
    clock: &dyn Clock,
) -> io::Result<(IpAddr, u16)> {
    let request = discovery_request(ssrc);
    let mut buffer = [0; 2048];
    for _ in 0..DISCOVERY_ATTEMPTS {
        match socket.send(&request).await {
            Ok(_) => {}
            Err(error) if is_icmp_error(&error) => {
                tracing::trace!(%error, "IP discovery send reported an ICMP error");
            }
            Err(error) => return Err(error),
        }
        let deadline = clock.sleep(DISCOVERY_WAIT);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                () = &mut deadline => break,
                received = socket.recv(&mut buffer) => match received {
                    // Anything else (a stray packet) is skipped.
                    Ok(len) => {
                        if let Some(found) = parse_discovery(&buffer[..len]) {
                            return Ok(found);
                        }
                    }
                    Err(error) if is_icmp_error(&error) => {
                        tracing::trace!(%error, "IP discovery received an ICMP error");
                    }
                    Err(error) => return Err(error),
                },
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "the voice server did not answer IP discovery",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::answer;

    #[test]
    fn requests_and_responses_follow_the_layout() {
        let request = discovery_request(0x0102_0304);
        assert_eq!(&request[..8], &[0, 1, 0, 70, 1, 2, 3, 4]);
        assert!(request[8..].iter().all(|byte| *byte == 0));

        let from: SocketAddr = "203.0.113.5:50004".parse().unwrap();
        let response = answer(&request, from);
        assert_eq!(parse_discovery(&response), Some((from.ip(), 50004)));
        assert_eq!(parse_discovery(&request), None, "a request is no answer");
        assert_eq!(parse_discovery(&response[..73]), None);
        let mut unterminated = response;
        unterminated[8..72].fill(b'1');
        assert_eq!(parse_discovery(&unterminated), None);
    }

    #[tokio::test]
    async fn keeps_waiting_after_an_icmp_error() {
        // Nothing listens at first: the first request comes back as an
        // ICMP "port unreachable", which the socket reports on receive.
        let closed = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let address = closed.local_addr().unwrap();
        drop(closed);
        let (socket, _) = connect(address).unwrap();
        let clock = rda_rt::tokio::RealClock::new();
        let local = socket.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let clock = rda_rt::tokio::RealClock::new();
            clock.sleep(Duration::from_millis(300)).await;
            let mut attempts = 0;
            let server = loop {
                match UdpSocket::bind(address).await {
                    Ok(server) => break server,
                    Err(error) => {
                        attempts += 1;
                        assert!(attempts < 50, "could not listen again: {error}");
                        clock.sleep(Duration::from_millis(20)).await;
                    }
                }
            };
            let mut buffer = [0; 128];
            let (len, from) = server.recv_from(&mut buffer).await.unwrap();
            server
                .send_to(&answer(&buffer[..len], from), from)
                .await
                .unwrap();
        });
        let found = discover(&socket, 7, &clock).await.unwrap();
        assert_eq!(found.1, local.port());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn discovers_through_a_server_that_drops_the_first_request() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = server.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buffer = [0; 128];
            let (_, _) = server.recv_from(&mut buffer).await.unwrap();
            // The second request gets a stray packet, then the answer.
            let (len, from) = server.recv_from(&mut buffer).await.unwrap();
            server.send_to(b"noise", from).await.unwrap();
            let response = answer(&buffer[..len], from);
            server.send_to(&response, from).await.unwrap();
        });
        let (socket, _) = connect(address).unwrap();
        let clock = rda_rt::tokio::RealClock::new();
        let local = socket.local_addr().unwrap();
        let found = discover(&socket, 7, &clock).await.unwrap();
        assert_eq!(found.1, local.port());
        assert!(found.0.is_loopback());
    }
}
