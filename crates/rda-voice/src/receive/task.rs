//! The receiving side of one voice session: a task that reads the UDP
//! socket, decrypts, reorders and decodes the other members' audio.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;

use rda_base::time::{Clock, Mono};
use rda_model::id::UserId;
use rda_rt::tokio::Cancellation;
use tokio::net::UdpSocket;
#[cfg(feature = "dave")]
use tokio::sync::mpsc;

use super::jitter::{JitterBuffer, Released};
use super::{Shared, VoiceFrame};
use crate::call::CallEvent;
use crate::codec::{Decoder, FRAME_LEN, MAX_PACKET_LEN};
use crate::crypto::Cipher;
#[cfg(feature = "dave")]
use crate::dave::{Dave, Received as Decrypted};
#[cfg(feature = "dave")]
use crate::gateway::connection::Command;
use crate::rtp;

/// How long a stream may go without packets before its sender counts as
/// silent: the buffer is flushed and the speaking ends.
// The value discord.js uses for its speaking map (receive/SpeakingMap.ts).
const SILENCE_AFTER: std::time::Duration = std::time::Duration::from_millis(100);

/// What a receive task needs.
pub(crate) struct Settings {
    pub(crate) socket: std::net::UdpSocket,
    pub(crate) cipher: Arc<Cipher>,
    #[cfg(feature = "dave")]
    pub(crate) dave: Arc<std::sync::Mutex<Dave>>,
    pub(crate) shared: Arc<Shared>,
    pub(crate) clock: Arc<dyn Clock>,
    /// The voice gateway connection, for DAVE recovery.
    #[cfg(feature = "dave")]
    pub(crate) connection: mpsc::UnboundedSender<Command>,
}

/// Stops the task when dropped.
#[derive(Debug)]
pub(crate) struct ReceiveTask(Cancellation);

impl Drop for ReceiveTask {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Starts receiving on a session.
pub(crate) fn spawn(settings: Settings) -> std::io::Result<ReceiveTask> {
    let socket = UdpSocket::from_std(settings.socket.try_clone()?)?;
    let cancel = Cancellation::new();
    let task = Receiver {
        socket,
        cipher: settings.cipher,
        #[cfg(feature = "dave")]
        dave: settings.dave,
        shared: settings.shared,
        clock: settings.clock,
        #[cfg(feature = "dave")]
        connection: settings.connection,
        streams: HashMap::new(),
        released: Vec::new(),
        #[cfg(feature = "dave")]
        decrypted: Vec::new(),
        decoded: vec![0.0; MAX_PACKET_LEN].into_boxed_slice(),
    };
    tokio::spawn(task.run(cancel.clone()));
    Ok(ReceiveTask(cancel))
}

/// One sender's stream.
struct Stream {
    user: UserId,
    jitter: JitterBuffer,
    decoder: Decoder,
    /// When the last packet arrived.
    last_packet: Mono,
}

struct Receiver {
    socket: UdpSocket,
    cipher: Arc<Cipher>,
    #[cfg(feature = "dave")]
    dave: Arc<std::sync::Mutex<Dave>>,
    shared: Arc<Shared>,
    clock: Arc<dyn Clock>,
    #[cfg(feature = "dave")]
    connection: mpsc::UnboundedSender<Command>,
    /// Streams by SSRC, while their sender speaks.
    streams: HashMap<u32, Stream>,
    released: Vec<Released>,
    #[cfg(feature = "dave")]
    decrypted: Vec<u8>,
    /// Decoder output, before it is copied into a frame of its length.
    decoded: Box<[f32]>,
}

impl Receiver {
    async fn run(mut self, cancel: Cancellation) {
        let mut buffer = vec![0; 2048];
        let mut sleep = self.clock.sleep_until(Mono::from_nanos(u64::MAX));
        loop {
            let quiet = self
                .streams
                .values()
                .map(|stream| stream.last_packet + SILENCE_AFTER)
                .min()
                .unwrap_or(Mono::from_nanos(u64::MAX));
            if sleep.deadline() != quiet {
                sleep.reset(quiet);
            }
            tokio::select! {
                () = cancel.cancelled() => return,
                received = self.socket.recv(&mut buffer) => match received {
                    Ok(len) => self.packet(&mut buffer[..len]),
                    Err(error) => {
                        // A connected UDP socket reports ICMP errors here
                        // (Windows does); the session goes on.
                        tracing::trace!(%error, "voice receive error");
                    }
                },
                () = &mut sleep => self.end_quiet_streams(),
            }
        }
    }

    fn emit(&self, event: CallEvent) {
        let _ = self.shared.events.send(event);
    }

    fn packet(&mut self, packet: &mut [u8]) {
        let Some(ssrc) = rtp::voice_ssrc(packet) else {
            return;
        };
        let Some(user) = self.shared.user_of(ssrc) else {
            // Unmapped SSRCs are not received: the speaking payload that
            // names their user has not arrived (or the user left).
            return;
        };
        let now = self.clock.mono();
        // A stream starts with the first packet, or anew when its SSRC now
        // belongs to someone else.
        match self.streams.entry(ssrc) {
            Entry::Occupied(mut entry) if entry.get().user == user => {
                entry.get_mut().last_packet = now;
            }
            entry => {
                let Ok(decoder) = Decoder::new() else {
                    return;
                };
                let stream = Stream {
                    user,
                    jitter: JitterBuffer::default(),
                    decoder,
                    last_packet: now,
                };
                match entry {
                    Entry::Occupied(mut entry) => {
                        entry.insert(stream);
                    }
                    Entry::Vacant(entry) => {
                        entry.insert(stream);
                    }
                }
                self.emit(CallEvent::SpeakingStart { user });
            }
        }
        if !self.shared.is_listened() {
            // Nobody records: speaking is tracked, audio is not touched.
            return;
        }
        let Some(received) = rtp::open(&self.cipher, packet) else {
            self.shared.count_undecryptable();
            return;
        };
        let (sequence, timestamp) = (received.sequence, received.timestamp);
        #[cfg(feature = "dave")]
        let opus = {
            let mut dave = self
                .dave
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match dave.decrypt(user.get(), received.payload, &mut self.decrypted) {
                Decrypted::Plain => received.payload.to_vec(),
                Decrypted::Decrypted => self.decrypted.clone(),
                Decrypted::Drop => {
                    // Marked as a gap: the jitter buffer conceals it.
                    self.shared.count_undecryptable();
                    return;
                }
                Decrypted::Recover => {
                    self.shared.count_undecryptable();
                    let _ = self.connection.send(Command::RecoverDave);
                    return;
                }
            }
        };
        #[cfg(not(feature = "dave"))]
        let opus = received.payload.to_vec();
        let Some(stream) = self.streams.get_mut(&ssrc) else {
            return;
        };
        stream
            .jitter
            .push(sequence, timestamp, opus, &mut self.released);
        self.deliver(ssrc);
    }

    /// Decodes and publishes the frames released for `ssrc`.
    fn deliver(&mut self, ssrc: u32) {
        let received_at = self.clock.mono();
        let Some(stream) = self.streams.get_mut(&ssrc) else {
            self.released.clear();
            return;
        };
        for released in self.released.drain(..) {
            let pcm = &mut self.decoded;
            let (sequence, timestamp, opus, decoded) = match released {
                Released::Frame {
                    sequence,
                    timestamp,
                    opus,
                } => {
                    let decoded = if opus == rtp::SILENCE_FRAME {
                        // Discord's silence frames: decoded as silence.
                        pcm[..FRAME_LEN].fill(0.0);
                        Ok(FRAME_LEN)
                    } else {
                        stream.decoder.decode(&opus, pcm)
                    };
                    (sequence, timestamp, Some(opus), decoded)
                }
                Released::Lost {
                    sequence,
                    timestamp,
                } => {
                    let concealed = match (&mut pcm[..FRAME_LEN]).try_into() {
                        Ok(frame) => stream.decoder.conceal(frame).map(|()| FRAME_LEN),
                        Err(_) => continue,
                    };
                    (sequence, timestamp, None, concealed)
                }
            };
            let len = match decoded {
                Ok(len) => len,
                Err(error) => {
                    tracing::debug!(%error, "could not decode a received frame");
                    continue;
                }
            };
            let pcm = pcm[..len].to_vec();
            self.shared.publish(VoiceFrame {
                user: stream.user,
                ssrc,
                sequence,
                timestamp,
                received_at,
                pcm,
                opus,
            });
        }
    }

    /// Flushes and ends the streams whose sender went quiet.
    fn end_quiet_streams(&mut self) {
        let now = self.clock.mono();
        let quiet: Vec<u32> = self
            .streams
            .iter()
            .filter(|(_, stream)| {
                now.saturating_duration_since(stream.last_packet) >= SILENCE_AFTER
            })
            .map(|(ssrc, _)| *ssrc)
            .collect();
        for ssrc in quiet {
            if let Some(stream) = self.streams.get_mut(&ssrc) {
                stream.jitter.flush(&mut self.released);
            }
            self.deliver(ssrc);
            if let Some(stream) = self.streams.remove(&ssrc) {
                self.emit(CallEvent::SpeakingEnd { user: stream.user });
            }
        }
    }
}
