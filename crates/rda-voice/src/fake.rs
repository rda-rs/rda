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
/// The voice channel of DAVE calls: the MLS group ID.
#[cfg(feature = "dave")]
pub(crate) const DAVE_CHANNEL: u64 = 9;
/// The other member of DAVE calls.
#[cfg(feature = "dave")]
pub(crate) const PEER: u64 = 77;
/// The transition that welcomes the client into the group.
#[cfg(feature = "dave")]
pub(crate) const WELCOME_TRANSITION: u16 = 5;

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
    /// Never answers over UDP, like behind a firewall.
    pub(crate) udp_blocked: bool,
    /// The heartbeat interval announced in Hello, in milliseconds.
    pub(crate) heartbeat_ms: f64,
    /// Every JSON message clients sent, in order.
    pub(crate) received: Vec<Value>,
    /// The websocket connections so far.
    pub(crate) connections: u32,
    /// The keepalive packets received over UDP.
    pub(crate) keepalives: usize,
    /// The audio packets received over UDP.
    pub(crate) packets: Vec<Vec<u8>>,
    /// Every binary message clients sent.
    pub(crate) binary: Vec<Vec<u8>>,
    /// Makes calls end-to-end encrypted: Session Description selects DAVE
    /// version 1, and a peer in the channel welcomes the client into its
    /// MLS group.
    #[cfg(feature = "dave")]
    pub(crate) dave: Option<dave::Peer>,
    /// Sends to the connected client; `Close` ends the connection.
    outbox: Option<mpsc::UnboundedSender<Push>>,
    /// The client's UDP address, from IP discovery.
    #[cfg(feature = "receive")]
    pub(crate) client: Option<SocketAddr>,
    /// The encryption mode the client selected.
    #[cfg(feature = "receive")]
    pub(crate) mode: Option<String>,
}

enum Push {
    Text(String),
    Close(u16),
}

/// A binary server message: sequence number, opcode, payload.
#[cfg(feature = "dave")]
fn binary(seq: &mut u16, op: u8, payload: &[u8]) -> Message {
    *seq += 1;
    let mut data = seq.to_be_bytes().to_vec();
    data.push(op);
    data.extend_from_slice(payload);
    Message::binary(data)
}

/// The fake server.
pub(crate) struct FakeVoice {
    state: Mutex<State>,
    socket: Arc<UdpSocket>,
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
                udp_blocked: false,
                heartbeat_ms: 41_250.0,
                received: Vec::new(),
                connections: 0,
                keepalives: 0,
                packets: Vec::new(),
                binary: Vec::new(),
                #[cfg(feature = "dave")]
                dave: None,
                outbox: None,
                #[cfg(feature = "receive")]
                client: None,
                #[cfg(feature = "receive")]
                mode: None,
            }),
            endpoint: listener.local_addr().unwrap().to_string(),
            udp: udp.local_addr().unwrap(),
            socket: Arc::new(udp),
        });
        tokio::spawn(Arc::clone(&fake).serve_udp());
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

    /// Sends the voice packet of another member to the client: `opus`
    /// with RTP `sequence` and `timestamp` on `ssrc`, transport encrypted
    /// with the session's key.
    #[cfg(feature = "receive")]
    pub(crate) async fn send_audio(&self, ssrc: u32, sequence: u16, timestamp: u32, opus: &[u8]) {
        let (client, mode) = {
            let state = self.state();
            (state.client.unwrap(), state.mode.clone().unwrap())
        };
        let cipher =
            crate::crypto::Cipher::new(crate::crypto::Mode::from_name(&mode).unwrap(), &KEY)
                .unwrap();
        let mut packet = vec![0x80, 0x78];
        packet.extend_from_slice(&sequence.to_be_bytes());
        packet.extend_from_slice(&timestamp.to_be_bytes());
        packet.extend_from_slice(&ssrc.to_be_bytes());
        packet.extend_from_slice(opus);
        cipher
            .seal(&mut packet, crate::rtp::HEADER_LEN, u32::from(sequence))
            .unwrap();
        self.socket.send_to(&packet, client).await.unwrap();
    }

    async fn serve_udp(self: Arc<Self>) {
        let socket = Arc::clone(&self.socket);
        let mut buffer = [0; 2048];
        while let Ok((len, from)) = socket.recv_from(&mut buffer).await {
            if self.state().udp_blocked {
                continue;
            }
            let packet = &buffer[..len];
            if len == crate::udp::DISCOVERY_LEN && packet[..2] == [0, 1] {
                #[cfg(feature = "receive")]
                {
                    self.state().client = Some(from);
                }
                let answer = answer(packet, from);
                let _ = socket.send_to(&answer, from).await;
            } else if len == crate::udp::KEEPALIVE_LEN {
                self.state().keepalives += 1;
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
        let mut seq: u16 = 0;
        let mut out = vec![Message::text(hello.to_string())];
        loop {
            for message in out.drain(..) {
                if send(&mut socket, message).await.is_err() {
                    return;
                }
            }
            let message = tokio::select! {
                push = pushes.recv() => match push {
                    Some(Push::Text(text)) => {
                        out.push(Message::text(text));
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
            if message.is_binary() {
                let data = message.as_payload().to_vec();
                let mut state = self.state();
                #[cfg(feature = "dave")]
                if let Some(peer) = state.dave.as_mut().filter(|peer| peer.welcomes)
                    && data.first() == Some(&crate::gateway::payload::op::DAVE_MLS_KEY_PACKAGE)
                {
                    let welcome = peer.welcome(&data[1..]);
                    out.push(binary(
                        &mut seq,
                        crate::gateway::payload::op::DAVE_MLS_WELCOME,
                        &welcome,
                    ));
                }
                state.binary.push(data);
                continue;
            }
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
                            out.push(Message::text(
                                json!({"op": 2, "d": {"ssrc": SSRC, "ip": "127.0.0.1",
                                "port": self.udp.port(), "modes": state.modes}})
                                .to_string(),
                            ));
                            None
                        }
                    },
                    1 => {
                        #[cfg(feature = "receive")]
                        {
                            state.mode = d["data"]["mode"].as_str().map(str::to_owned);
                        }
                        seq += 1;
                        #[cfg(feature = "dave")]
                        let version = u8::from(state.dave.is_some());
                        #[cfg(not(feature = "dave"))]
                        let version = 0;
                        out.push(Message::text(
                            json!({"op": 4, "seq": seq, "d": {"mode": d["data"]["mode"],
                            "secret_key": KEY, "dave_protocol_version": version}})
                            .to_string(),
                        ));
                        #[cfg(feature = "dave")]
                        if let Some(peer) = &state.dave {
                            seq += 1;
                            out.push(Message::text(
                                json!({"op": 11, "seq": seq,
                                "d": {"user_ids": [PEER.to_string()]}})
                                .to_string(),
                            ));
                            out.push(binary(
                                &mut seq,
                                crate::gateway::payload::op::DAVE_MLS_EXTERNAL_SENDER,
                                &peer.gateway.package(),
                            ));
                        }
                        None
                    }
                    3 => {
                        out.push(Message::text(
                            json!({"op": 6, "d": {"t": d["t"]}}).to_string(),
                        ));
                        None
                    }
                    7 => match state.on_resume {
                        OnResume::Accept => {
                            out.push(Message::text(json!({"op": 9, "d": null}).to_string()));
                            None
                        }
                        OnResume::Close(code) => Some(code),
                    },
                    #[cfg(feature = "dave")]
                    23 => {
                        if let Some(peer) = &mut state.dave {
                            let transition = d["transition_id"].as_u64().unwrap();
                            peer.execute(u16::try_from(transition).unwrap());
                            seq += 1;
                            out.push(Message::text(
                                json!({"op": 22, "seq": seq,
                                "d": {"transition_id": transition}})
                                .to_string(),
                            ));
                        }
                        None
                    }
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

    use davey::{DaveSession, MediaType, ProposalsOperationType};

    use super::{DAVE_CHANNEL, PEER, WELCOME_TRANSITION};

    /// The other member of a DAVE call, and the voice gateway's external
    /// sender of its group.
    pub(crate) struct Peer {
        pub(crate) gateway: GatewaySender,
        session: DaveSession,
        /// The user the peer welcomed.
        joined: Option<u64>,
        /// Whether the peer welcomes clients that send a key package.
        pub(crate) welcomes: bool,
    }

    impl Peer {
        /// A peer alone in the call so far.
        pub(crate) fn new() -> Self {
            let gateway = GatewaySender::new(DAVE_CHANNEL);
            let version = std::num::NonZeroU16::MIN;
            let mut session = DaveSession::new(version, PEER, DAVE_CHANNEL, None).unwrap();
            session.set_external_sender(&gateway.package()).unwrap();
            Self {
                gateway,
                session,
                joined: None,
                welcomes: true,
            }
        }

        /// Adds the owner of `key_package` to the group (creating it) and
        /// returns the payload of the welcome (opcode 30) for it.
        pub(crate) fn welcome(&mut self, key_package: &[u8]) -> Vec<u8> {
            let proposals = self.gateway.propose_add(0, key_package);
            let commit = self
                .session
                .process_proposals(ProposalsOperationType::APPEND, &proposals[1..], None)
                .unwrap()
                .unwrap();
            assert!(self.session.process_commit(&commit.commit).unwrap());
            self.session
                .prepare_transition(WELCOME_TRANSITION, 1)
                .unwrap();
            let users = self.session.get_user_ids().unwrap();
            self.joined = users.into_iter().find(|user| *user != PEER);
            let mut payload = WELCOME_TRANSITION.to_be_bytes().to_vec();
            payload.extend(commit.welcome.unwrap());
            payload
        }

        /// Executes a transition the client is ready for.
        pub(crate) fn execute(&mut self, transition_id: u16) {
            self.session.execute_transition(transition_id).unwrap();
        }

        /// Encrypts a frame end to end, as the peer sends it.
        #[cfg(feature = "receive")]
        pub(crate) fn encrypt(&mut self, frame: &[u8]) -> Vec<u8> {
            self.session.encrypt_opus(frame).unwrap().into_owned()
        }

        /// The peer's voice privacy code, once a transition was executed.
        pub(crate) fn privacy_code(&self) -> Option<String> {
            self.session.voice_privacy_code().map(str::to_owned)
        }

        /// The verification code of the peer and the welcomed user.
        pub(crate) fn verification_code(&self) -> String {
            let user = self.joined.expect("nobody was welcomed");
            self.session.get_verification_code(user).unwrap()
        }

        /// Decrypts an end-to-end encrypted frame of the welcomed user.
        pub(crate) fn decrypt(&mut self, frame: &[u8]) -> Vec<u8> {
            let user = self.joined.expect("nobody was welcomed");
            self.session.decrypt(user, MediaType::AUDIO, frame).unwrap()
        }
    }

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
