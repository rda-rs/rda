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

use rda_base::time::Clock;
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

/// Opens a UDP socket connected to the voice server at `server`.
///
/// # Errors
///
/// When the socket cannot be bound or connected.
pub(crate) async fn connect(server: SocketAddr) -> io::Result<UdpSocket> {
    let local: SocketAddr = if server.is_ipv4() {
        (std::net::Ipv4Addr::UNSPECIFIED, 0).into()
    } else {
        (std::net::Ipv6Addr::UNSPECIFIED, 0).into()
    };
    let socket = UdpSocket::bind(local).await?;
    socket.connect(server).await?;
    Ok(socket)
}

/// Finds the external address and port of `socket` with IP discovery.
///
/// # Errors
///
/// When sending fails, or no valid answer arrives after several
/// attempts ([`io::ErrorKind::TimedOut`]).
pub(crate) async fn discover(
    socket: &UdpSocket,
    ssrc: u32,
    clock: &dyn Clock,
) -> io::Result<(IpAddr, u16)> {
    let request = discovery_request(ssrc);
    let mut buffer = [0; 2048];
    for _ in 0..DISCOVERY_ATTEMPTS {
        socket.send(&request).await?;
        let deadline = clock.sleep(DISCOVERY_WAIT);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                () = &mut deadline => break,
                received = socket.recv(&mut buffer) => {
                    // Anything else (a stray packet) is skipped.
                    if let Some(found) = parse_discovery(&buffer[..received?]) {
                        return Ok(found);
                    }
                }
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

    /// The answer a voice server gives to `request` from `from`.
    pub(crate) fn answer(request: &[u8], from: SocketAddr) -> [u8; DISCOVERY_LEN] {
        let mut packet = [0; DISCOVERY_LEN];
        packet[..2].copy_from_slice(&RESPONSE.to_be_bytes());
        packet[2..4].copy_from_slice(&BODY_LEN.to_be_bytes());
        packet[4..8].copy_from_slice(&request[4..8]);
        let address = from.ip().to_string();
        packet[8..8 + address.len()].copy_from_slice(address.as_bytes());
        packet[72..].copy_from_slice(&from.port().to_be_bytes());
        packet
    }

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
        let socket = connect(address).await.unwrap();
        let clock = rda_rt::tokio::RealClock::new();
        let local = socket.local_addr().unwrap();
        let found = discover(&socket, 7, &clock).await.unwrap();
        assert_eq!(found.1, local.port());
        assert!(found.0.is_loopback());
    }
}
