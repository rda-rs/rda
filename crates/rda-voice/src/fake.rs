//! A fake voice server for the tests: a voice gateway websocket and a UDP
//! socket on localhost, with enough behaviour to check what the client
//! sends.

use std::future::poll_fn;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures_core::Stream;
use futures_sink::Sink;
use rda_base::time::Clock;
use serde_json::{Value, json};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::mpsc;
use tokio_websockets::{CloseCode, Message, ServerBuilder};

/// The secret key the fake server hands out.
pub(crate) const KEY: [u8; 32] = [9; 32];
/// The SSRC it assigns.
pub(crate) const SSRC: u32 = 4242;

/// What the fake server does with a Resume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OnResume {
    Accept,
    /// Close with this code.
    Close(u16),
}

pub(crate) struct State {
    /// The modes offered in Ready.
    pub(crate) modes: Vec<&'static str>,
    pub(crate) on_resume: OnResume,
    /// Closes every new connection with this code right after Identify.
    pub(crate) on_identify: Option<u16>,
    /// The heartbeat interval announced in Hello, in milliseconds.
    pub(crate) heartbeat_ms: f64,
    /// Every JSON message clients sent, in order.
    pub(crate) received: Vec<Value>,
    /// The websocket connections so far.
    pub(crate) connections: u32,
    /// The audio packets received over UDP.
    pub(crate) packets: Vec<Vec<u8>>,
    /// Sends to the connected client; `Close` ends the connection.
    outbox: Option<mpsc::UnboundedSender<Push>>,
}

enum Push {
    Text(String),
    Close(u16),
}

/// The fake server.
pub(crate) struct FakeVoice {
    state: Mutex<State>,
    /// The websocket address, `host:port`: the endpoint to connect to.
    pub(crate) endpoint: String,
    pub(crate) udp: SocketAddr,
}

impl FakeVoice {
    /// Starts a server.
    pub(crate) async fn start() -> Arc<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let fake = Arc::new(Self {
            state: Mutex::new(State {
                modes: vec!["aead_aes256_gcm_rtpsize", "aead_xchacha20_poly1305_rtpsize"],
                on_resume: OnResume::Accept,
                on_identify: None,
                heartbeat_ms: 41_250.0,
                received: Vec::new(),
                connections: 0,
                packets: Vec::new(),
                outbox: None,
            }),
            endpoint: listener.local_addr().unwrap().to_string(),
            udp: udp.local_addr().unwrap(),
        });
        tokio::spawn(Arc::clone(&fake).serve_udp(udp));
        let server = Arc::clone(&fake);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let Ok((_, socket)) = ServerBuilder::new().accept(stream).await else {
                    continue;
                };
                tokio::spawn(Arc::clone(&server).serve(socket));
            }
        });
        fake
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// The messages with opcode `op` clients sent.
    pub(crate) fn sent(&self, op: u64) -> Vec<Value> {
        self.state()
            .received
            .iter()
            .filter(|message| message["op"] == op)
            .cloned()
            .collect()
    }

    /// Sends `message` to the connected client.
    pub(crate) fn push(&self, message: &Value) {
        if let Some(outbox) = &self.state().outbox {
            let _ = outbox.send(Push::Text(message.to_string()));
        }
    }

    /// Closes the current connection with `code`.
    pub(crate) fn close(&self, code: u16) {
        if let Some(outbox) = self.state().outbox.take() {
            let _ = outbox.send(Push::Close(code));
        }
    }

    async fn serve_udp(self: Arc<Self>, socket: UdpSocket) {
        let mut buffer = [0; 2048];
        while let Ok((len, from)) = socket.recv_from(&mut buffer).await {
            let packet = &buffer[..len];
            if len == crate::udp::DISCOVERY_LEN && packet[..2] == [0, 1] {
                let answer = answer(packet, from);
                let _ = socket.send_to(&answer, from).await;
            } else {
                self.state().packets.push(packet.to_vec());
            }
        }
    }

    async fn serve<S>(self: Arc<Self>, mut socket: tokio_websockets::WebSocketStream<S>)
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let (outbox, mut pushes) = mpsc::unbounded_channel();
        let hello = {
            let mut state = self.state();
            state.connections += 1;
            state.outbox = Some(outbox);
            json!({"op": 8, "d": {"heartbeat_interval": state.heartbeat_ms, "v": 8}})
        };
        let mut seq = 0;
        let mut out = vec![hello.to_string()];
        loop {
            for text in out.drain(..) {
                if send(&mut socket, Message::text(text)).await.is_err() {
                    return;
                }
            }
            let message = tokio::select! {
                push = pushes.recv() => match push {
                    Some(Push::Text(text)) => {
                        out.push(text);
                        continue;
                    }
                    Some(Push::Close(code)) => {
                        let code = CloseCode::try_from(code).unwrap();
                        let _ = send(&mut socket, Message::close(Some(code), "")).await;
                        return;
                    }
                    None => return,
                },
                message = poll_fn(|cx| Pin::new(&mut socket).poll_next(cx)) => message,
            };
            let Some(Ok(message)) = message else {
                return;
            };
            let Some(text) = message.as_text() else {
                if message.is_close() {
                    return;
                }
                continue;
            };
            let value: Value = serde_json::from_str(text).unwrap();
            let close = {
                let mut state = self.state();
                state.received.push(value.clone());
                let d = &value["d"];
                match value["op"].as_u64().unwrap() {
                    0 => match state.on_identify {
                        Some(code) => Some(code),
                        None => {
                            out.push(
                                json!({"op": 2, "d": {"ssrc": SSRC, "ip": "127.0.0.1",
                                "port": self.udp.port(), "modes": state.modes}})
                                .to_string(),
                            );
                            None
                        }
                    },
                    1 => {
                        seq += 1;
                        out.push(
                            json!({"op": 4, "seq": seq, "d": {"mode": d["data"]["mode"],
                            "secret_key": KEY, "dave_protocol_version": 0}})
                            .to_string(),
                        );
                        None
                    }
                    3 => {
                        out.push(json!({"op": 6, "d": {"t": d["t"]}}).to_string());
                        None
                    }
                    7 => match state.on_resume {
                        OnResume::Accept => {
                            out.push(json!({"op": 9, "d": null}).to_string());
                            None
                        }
                        OnResume::Close(code) => Some(code),
                    },
                    _ => None,
                }
            };
            if let Some(code) = close {
                let code = CloseCode::try_from(code).unwrap();
                let _ = send(&mut socket, Message::close(Some(code), "")).await;
                return;
            }
        }
    }
}

async fn send<S>(
    socket: &mut tokio_websockets::WebSocketStream<S>,
    message: Message,
) -> Result<(), tokio_websockets::Error>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    poll_fn(|cx| Pin::new(&mut *socket).poll_ready(cx)).await?;
    Pin::new(&mut *socket).start_send(message)?;
    poll_fn(|cx| Pin::new(&mut *socket).poll_flush(cx)).await
}

/// Waits until `condition` holds, for at most five seconds.
pub(crate) async fn until(what: &str, mut condition: impl FnMut() -> bool) {
    let clock = rda_rt::tokio::RealClock::new();
    for _ in 0..500 {
        if condition() {
            return;
        }
        clock.sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

/// The answer a voice server gives to IP discovery `request` from `from`.
pub(crate) fn answer(request: &[u8], from: SocketAddr) -> [u8; crate::udp::DISCOVERY_LEN] {
    let mut packet = [0; crate::udp::DISCOVERY_LEN];
    packet[..4].copy_from_slice(&[0, 2, 0, 70]);
    packet[4..8].copy_from_slice(&request[4..8]);
    let address = from.ip().to_string();
    packet[8..8 + address.len()].copy_from_slice(address.as_bytes());
    packet[72..].copy_from_slice(&from.port().to_be_bytes());
    packet
}

/// The voice gateway's side of DAVE: the MLS external sender that
/// proposes members.
#[cfg(feature = "dave")]
pub(crate) mod dave {
    use openmls::prelude::tls_codec::DeserializeBytes;
    use openmls::prelude::tls_codec::Serialize;
    use openmls::prelude::{
        BasicCredential, Ciphersuite, ExternalProposal, ExternalSender, GroupEpoch, GroupId,
        KeyPackageIn, OpenMlsProvider, ProtocolVersion, SenderExtensionIndex, VLBytes,
    };
    use openmls_basic_credential::SignatureKeyPair;
    use openmls_rust_crypto::OpenMlsRustCrypto;

    /// The external sender of the MLS group of one voice channel.
    pub(crate) struct GatewaySender {
        provider: OpenMlsRustCrypto,
        group_id: GroupId,
        signer: SignatureKeyPair,
        sender: ExternalSender,
    }

    impl GatewaySender {
        /// An external sender for the group of `channel_id`.
        pub(crate) fn new(channel_id: u64) -> Self {
            // discord: the DAVE protocol version 1 ciphersuite.
            let ciphersuite = Ciphersuite::MLS_128_DHKEMP256_AES128GCM_SHA256_P256;
            let signer = SignatureKeyPair::new(ciphersuite.signature_algorithm()).unwrap();
            let sender = ExternalSender::new(
                signer.public().into(),
                BasicCredential::new(b"voice gateway".to_vec()).into(),
            );
            Self {
                provider: OpenMlsRustCrypto::default(),
                group_id: GroupId::from_slice(&channel_id.to_be_bytes()),
                signer,
                sender,
            }
        }

        /// The payload of opcode 25.
        pub(crate) fn package(&self) -> Vec<u8> {
            self.sender.tls_serialize_detached().unwrap()
        }

        /// The payload of an appending opcode 27 (operation byte
        /// included) that proposes to add the owner of `key_package` in
        /// `epoch`.
        pub(crate) fn propose_add(&self, epoch: u64, key_package: &[u8]) -> Vec<u8> {
            let key_package = KeyPackageIn::tls_deserialize_exact_bytes(key_package)
                .unwrap()
                .validate(self.provider.crypto(), ProtocolVersion::Mls10)
                .unwrap();
            let message = ExternalProposal::new_add::<OpenMlsRustCrypto>(
                key_package,
                self.group_id.clone(),
                GroupEpoch::from(epoch),
                &self.signer,
                SenderExtensionIndex::new(0),
            )
            .unwrap();
            let proposals = VLBytes::new(message.tls_serialize_detached().unwrap());
            let mut payload = vec![0];
            payload.extend(proposals.tls_serialize_detached().unwrap());
            payload
        }
    }

    /// Splits the payload of opcode 28 into the commit and the welcome.
    pub(crate) fn split_commit_welcome(data: &[u8]) -> (&[u8], &[u8]) {
        let (_, welcome) = openmls::prelude::MlsMessageIn::tls_deserialize_bytes(data).unwrap();
        data.split_at(data.len() - welcome.len())
    }
}
