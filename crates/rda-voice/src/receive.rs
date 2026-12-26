//! Receiving the audio of the other members of a call, with consent.
//!
//! Receiving is off unless the voice manager is built with
//! [`VoiceBuilder::receive`](crate::VoiceBuilder::receive) (feature
//! `receive`); only then does the bot join undeafened. The call then
//! tracks who speaks ([`CallEvent::SpeakingStart`],
//! [`CallEvent::SpeakingEnd`]) without
//! touching anyone's audio.
//!
//! Audio is reached only through a [`Recording`], and a recording only
//! starts with a [`Consent`]: there is no way around it. While a recording
//! runs, received packets are decrypted (transport encryption, then DAVE),
//! reordered in a 60 ms jitter buffer, decoded (lost packets are filled
//! with loss concealment), and handed out per user as [`VoiceFrame`]s.
//! Packets of users the recording has no consent for are dropped.
//!
//! While every running recording is limited to certain users
//! ([`Consent::announced`] or [`Consent::per_user`]), the call asks the
//! voice server to send only those users' audio (voice gateway opcode 15,
//! Media Sink Wants): the others' audio never reaches the bot, and their
//! [`CallEvent::SpeakingStart`] events stop until the recordings end.
//!
//! Recordings are personal data. Tell the members, keep what you store
//! only as long as you need it, and delete it on request; Discord's
//! Developer Policy forbids recording without the users' knowledge.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rda_base::time::Mono;
use rda_model::id::UserId;
use tokio::sync::{Notify, broadcast, mpsc};

use crate::call::{Call, CallEvent, CallState};
use crate::gateway::connection::MemberEvent;

pub(crate) mod jitter;
pub(crate) mod task;
pub mod writer;

/// One received 20 ms frame of one user.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct VoiceFrame {
    /// Who spoke.
    pub user: UserId,
    /// The RTP stream (SSRC) the frame came on.
    pub ssrc: u32,
    /// The RTP sequence number.
    pub sequence: u16,
    /// The RTP timestamp, in 48 kHz samples; it keeps counting while the
    /// user is silent, so gaps between frames are real time. The sender
    /// chooses it: compare it with [`received_at`](Self::received_at)
    /// before you trust a long gap.
    pub timestamp: u32,
    /// When the frame was handed out, on the call's clock: up to about
    /// 100 ms after its packet arrived, which waits for those before it.
    pub received_at: Mono,
    /// The decoded audio: interleaved stereo `f32` at 48 kHz, normally
    /// 1920 samples (20 ms).
    pub pcm: Vec<f32>,
    /// The Opus frame as received (after decryption), or `None` for a
    /// frame that was lost or could not be decrypted, whose audio is loss
    /// concealment.
    pub opus: Option<Vec<u8>>,
}

impl VoiceFrame {
    /// Whether the frame's audio was estimated by loss concealment rather
    /// than received.
    pub fn is_concealed(&self) -> bool {
        self.opus.is_none()
    }
}

/// Who is in the call, from the voice gateway.
#[derive(Debug, Default)]
struct Members {
    /// Which user sends on which SSRC (opcode 5).
    ssrcs: HashMap<u32, UserId>,
    /// The users connected besides the bot (opcodes 11, 13 and 5).
    connected: HashSet<UserId>,
}

/// Whose audio the call asks the voice server for (opcode 15).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SinkWants {
    /// Everyone's: the voice server's default.
    pub(crate) everyone: bool,
    /// The SSRCs asked for besides, sorted.
    pub(crate) wanted: Vec<u32>,
}

impl SinkWants {
    /// The voice server's default: everyone's audio.
    pub(crate) fn is_default(&self) -> bool {
        self.everyone && self.wanted.is_empty()
    }
}

/// The receive state a call shares with its receive task and its
/// recordings.
pub(crate) struct Shared {
    members: Mutex<Members>,
    frames: broadcast::Sender<Arc<VoiceFrame>>,
    pub(crate) events: broadcast::Sender<CallEvent>,
    undecryptable: AtomicU64,
    /// Whose audio each running recording takes.
    recordings: Mutex<Vec<Arc<Mutex<Allowed>>>>,
    /// Woken when the users to receive may have changed.
    wants_changed: Notify,
}

impl fmt::Debug for Shared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shared").finish_non_exhaustive()
    }
}

/// Frames buffered for slow recordings before the oldest are skipped.
const FRAME_BUFFER: usize = 1024;

impl Shared {
    pub(crate) fn new(events: broadcast::Sender<CallEvent>) -> Self {
        Self {
            members: Mutex::default(),
            frames: broadcast::Sender::new(FRAME_BUFFER),
            events,
            undecryptable: AtomicU64::new(0),
            recordings: Mutex::default(),
            wants_changed: Notify::new(),
        }
    }

    /// Whose audio the running recordings need: everyone's when none
    /// runs (speaking events need the packets) or one records everyone,
    /// else the SSRCs of the users they record.
    pub(crate) fn sink_wants(&self) -> SinkWants {
        let recordings = self
            .recordings
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut users = HashSet::new();
        for allowed in recordings.iter() {
            match &*lock(allowed) {
                Allowed::Everyone => return EVERYONE,
                Allowed::Announced(allowed) | Allowed::Users(allowed) => {
                    users.extend(allowed.iter().copied());
                }
            }
        }
        if recordings.is_empty() {
            return EVERYONE;
        }
        drop(recordings);
        let mut wanted: Vec<u32> = self
            .members()
            .ssrcs
            .iter()
            .filter(|(_, user)| users.contains(user))
            .map(|(ssrc, _)| *ssrc)
            .collect();
        wanted.sort_unstable();
        SinkWants {
            everyone: false,
            wanted,
        }
    }

    /// Waits until the users to receive may have changed.
    pub(crate) async fn wants_changed(&self) {
        self.wants_changed.notified().await;
    }

    /// Tells the call to check whose audio it receives.
    fn touch(&self) {
        // A stored permit: a change while the driver is busy is not lost.
        self.wants_changed.notify_one();
    }

    fn add_recording(&self, allowed: &Arc<Mutex<Allowed>>) {
        self.recordings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Arc::clone(allowed));
        self.touch();
    }

    fn remove_recording(&self, allowed: &Arc<Mutex<Allowed>>) {
        self.recordings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|other| !Arc::ptr_eq(other, allowed));
        self.touch();
    }

    fn members(&self) -> MutexGuard<'_, Members> {
        self.members.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The user sending on `ssrc`.
    pub(crate) fn user_of(&self, ssrc: u32) -> Option<UserId> {
        self.members().ssrcs.get(&ssrc).copied()
    }

    /// The users connected now.
    pub(crate) fn connected(&self) -> HashSet<UserId> {
        self.members().connected.clone()
    }

    /// Whether a recording runs.
    fn is_listened(&self) -> bool {
        self.frames.receiver_count() > 0
    }

    fn publish(&self, frame: VoiceFrame) {
        let _ = self.frames.send(Arc::new(frame));
    }

    fn count_undecryptable(&self) {
        self.undecryptable.fetch_add(1, Ordering::Relaxed);
    }

    /// Packets that could not be decrypted so far.
    pub(crate) fn undecryptable(&self) -> u64 {
        self.undecryptable.load(Ordering::Relaxed)
    }

    /// Applies a member change from the voice gateway; returns the user
    /// that left, if one did.
    pub(crate) fn member(&self, event: MemberEvent) -> Option<UserId> {
        let mut changed = self.apply_member(event);
        if let Some(left) = changed.0 {
            // Here rather than where the recording runs: an event it missed
            // must not keep a user recorded who joins again.
            changed.1 |= self.forget_announced(|user| user == left);
        }
        if changed.1 {
            self.touch();
        }
        changed.0
    }

    /// Applies a member change; returns the user that left and whether
    /// the SSRC map changed.
    fn apply_member(&self, event: MemberEvent) -> (Option<UserId>, bool) {
        let mut members = self.members();
        match event {
            MemberEvent::Connected(users) => {
                members
                    .connected
                    .extend(users.into_iter().filter_map(UserId::new));
                (None, false)
            }
            MemberEvent::Disconnected(user) => {
                let Some(user) = UserId::new(user) else {
                    return (None, false);
                };
                members.connected.remove(&user);
                let before = members.ssrcs.len();
                members.ssrcs.retain(|_, owner| *owner != user);
                (Some(user), members.ssrcs.len() != before)
            }
            MemberEvent::Speaking { user, ssrc } => {
                let Some(user) = UserId::new(user) else {
                    return (None, false);
                };
                members.connected.insert(user);
                let changed = members.ssrcs.insert(ssrc, user) != Some(user);
                (None, changed)
            }
        }
    }

    /// Takes the users for whom `gone` holds out of the announced
    /// recordings: they need a new notice to be recorded again. Returns
    /// whether there were any.
    fn forget_announced(&self, gone: impl Fn(UserId) -> bool) -> bool {
        let recordings = self
            .recordings
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut changed = false;
        for allowed in recordings.iter() {
            if let Allowed::Announced(users) = &mut *lock(allowed) {
                let before = users.len();
                users.retain(|user| !gone(*user));
                changed |= users.len() != before;
            }
        }
        changed
    }

    /// Takes the users who are not in the call out of the announced
    /// recordings. For a new voice session once its members are known: the
    /// server does not tell who left while the connection was away.
    pub(crate) fn forget_absent(&self) {
        let connected = self.connected();
        if self.forget_announced(|user| !connected.contains(&user)) {
            self.touch();
        }
    }

    /// Forgets the members: a new voice session starts.
    pub(crate) fn clear(&self) {
        *self.members() = Members::default();
    }
}

/// Everyone's audio, the voice server's default.
const EVERYONE: SinkWants = SinkWants {
    everyone: true,
    wanted: Vec::new(),
};

/// A future that posts a recording notice.
type Announcement = Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;
/// What posts recording notices.
type Announcer = Arc<dyn Fn(String) -> Announcement + Send + Sync>;

enum ConsentKind {
    Announced { notice: String, announce: Announcer },
    PerUser(HashSet<UserId>),
    External,
}

/// The consent a [`Recording`] is made with; there is no recording
/// without one.
///
/// - [`announced`](Self::announced): a notice is posted when the
///   recording starts; the users in the call at that moment are recorded,
///   users who join later only after [`Recording::announce_again`].
/// - [`per_user`](Self::per_user): only these users, who agreed, are
///   recorded.
/// - [`externally_obtained`](Self::externally_obtained): you obtained
///   everyone's consent elsewhere; logged as a warning.
pub struct Consent {
    kind: ConsentKind,
}

impl fmt::Debug for Consent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match &self.kind {
            ConsentKind::Announced { notice, .. } => format!("announced({notice:?})"),
            ConsentKind::PerUser(users) => format!("per_user({} users)", users.len()),
            ConsentKind::External => "externally_obtained".to_owned(),
        };
        f.debug_struct("Consent").field("kind", &kind).finish()
    }
}

impl Consent {
    /// Consent by announcement: `announce` posts `notice` where the
    /// members see it (the voice channel's text chat, for example) before
    /// anything is recorded. This crate has no HTTP client of its own, so
    /// `announce` does the posting.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(call: rda_voice::Call) -> Result<(), Box<dyn std::error::Error>> {
    /// use rda_voice::receive::{Consent, Recording};
    ///
    /// let consent = Consent::announced("This channel is being recorded.", |notice| async move {
    ///     // Post `notice`, for example with rda's HTTP client.
    ///     # let _ = notice;
    ///     Ok::<(), std::io::Error>(())
    /// });
    /// let recording = Recording::start(&call, consent).await?;
    /// # Ok(()) }
    /// ```
    pub fn announced<F, Fut, E>(notice: impl Into<String>, announce: F) -> Self
    where
        F: Fn(String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), E>> + Send + 'static,
        E: fmt::Display,
    {
        let announce = Arc::new(announce);
        let announcer: Announcer = Arc::new(move |notice| {
            let posted = announce(notice);
            Box::pin(async move { posted.await.map_err(|error| error.to_string()) })
        });
        Self {
            kind: ConsentKind::Announced {
                notice: notice.into(),
                announce: announcer,
            },
        }
    }

    /// Consent of these users only: everyone else stays unrecorded.
    pub fn per_user(users: impl IntoIterator<Item = UserId>) -> Self {
        Self {
            kind: ConsentKind::PerUser(users.into_iter().collect()),
        }
    }

    /// Consent you obtained outside the bot, from everyone in the call.
    /// Starting a recording with it is logged as a warning.
    pub fn externally_obtained() -> Self {
        Self {
            kind: ConsentKind::External,
        }
    }
}

/// Why a recording could not start or go on.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RecordError {
    /// The voice manager was built without
    /// [`VoiceBuilder::receive`](crate::VoiceBuilder::receive): the bot is
    /// deafened and gets no audio.
    ReceiveDisabled,
    /// Posting the recording notice failed; nothing was recorded.
    Announce(String),
    /// [`Recording::announce_again`] needs a recording made with
    /// [`Consent::announced`].
    NotAnnounced,
    /// The call has ended: nobody is heard any more.
    CallEnded,
}

impl fmt::Display for RecordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReceiveDisabled => f.write_str(
                "the voice manager does not receive audio; build it with \
                 `Voice::builder().receive()`",
            ),
            Self::Announce(error) => write!(
                f,
                "the recording notice could not be posted, so nothing is recorded: {error}"
            ),
            Self::CallEnded => {
                f.write_str("the call has ended, so there is nothing to record; join again first")
            }
            Self::NotAnnounced => {
                f.write_str("only a recording made with `Consent::announced` can announce again")
            }
        }
    }
}

impl std::error::Error for RecordError {}

/// Whose audio a recording may take.
#[derive(Debug)]
enum Allowed {
    /// The users who were in the call when the notice was posted; one who
    /// leaves is taken out.
    Announced(HashSet<UserId>),
    Users(HashSet<UserId>),
    Everyone,
}

impl Allowed {
    fn contains(&self, user: UserId) -> bool {
        match self {
            Self::Announced(users) | Self::Users(users) => users.contains(&user),
            Self::Everyone => true,
        }
    }
}

/// Live frames buffered for [`Recording::next`] before new ones are
/// dropped.
const LIVE_BUFFER: usize = 512;

/// A running recording of a call: the received audio of the users who
/// consented.
///
/// [`next`](Self::next) hands out their frames as they arrive. Frames of
/// users without consent never reach the recording.
pub struct Recording {
    call: Call,
    shared: Arc<Shared>,
    /// For announced consent: the announcer and notice.
    announcement: Option<(String, Announcer)>,
    allowed: Arc<Mutex<Allowed>>,
    live: mpsc::Receiver<Arc<VoiceFrame>>,
    task: tokio::task::JoinHandle<()>,
}

impl fmt::Debug for Recording {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Recording")
            .field("allowed", &self.allowed)
            .finish_non_exhaustive()
    }
}

impl Recording {
    /// Starts recording `call` with `consent`. With
    /// [`Consent::announced`] the notice is posted first, and the users in
    /// the call once it is posted are the ones recorded.
    ///
    /// # Errors
    ///
    /// - [`RecordError::ReceiveDisabled`] when the voice manager does not
    ///   receive audio.
    /// - [`RecordError::Announce`] when the notice could not be posted.
    /// - [`RecordError::CallEnded`] when the call has ended, also while the
    ///   notice was being posted.
    pub async fn start(call: &Call, consent: Consent) -> Result<Self, RecordError> {
        let shared = call.receive_shared().ok_or(RecordError::ReceiveDisabled)?;
        let ended = || matches!(call.state(), CallState::Disconnected(_));
        if ended() {
            return Err(RecordError::CallEnded);
        }
        let (allowed, announcement) = match consent.kind {
            ConsentKind::Announced { notice, announce } => {
                announce(notice.clone())
                    .await
                    .map_err(RecordError::Announce)?;
                (
                    Allowed::Announced(shared.connected()),
                    Some((notice, announce)),
                )
            }
            ConsentKind::PerUser(users) => (Allowed::Users(users), None),
            ConsentKind::External => {
                tracing::warn!(
                    guild = %call.guild_id(),
                    "recording a call with consent obtained outside the bot"
                );
                (Allowed::Everyone, None)
            }
        };
        // Subscribed before the check: a call that ends later still tells.
        let events = shared.events.subscribe();
        if ended() {
            return Err(RecordError::CallEnded);
        }
        let allowed = Arc::new(Mutex::new(allowed));
        shared.add_recording(&allowed);
        let (live_sender, live) = mpsc::channel(LIVE_BUFFER);
        let task = tokio::spawn(record(
            shared.frames.subscribe(),
            events,
            Arc::clone(&allowed),
            live_sender,
        ));
        Ok(Self {
            call: call.clone(),
            shared,
            announcement,
            allowed,
            live,
            task,
        })
    }

    /// Posts the notice again and adds the users in the call now (those
    /// who joined since the last notice) to the recording.
    ///
    /// # Errors
    ///
    /// - [`RecordError::NotAnnounced`] when the recording was not made
    ///   with [`Consent::announced`].
    /// - [`RecordError::Announce`] when the notice could not be posted;
    ///   the recorded users stay as they were.
    /// - [`RecordError::CallEnded`] when the call has ended, before anything
    ///   is posted.
    pub async fn announce_again(&self) -> Result<(), RecordError> {
        let (notice, announce) = self
            .announcement
            .as_ref()
            .ok_or(RecordError::NotAnnounced)?;
        if matches!(self.call.state(), CallState::Disconnected(_)) {
            return Err(RecordError::CallEnded);
        }
        announce(notice.clone())
            .await
            .map_err(RecordError::Announce)?;
        let connected = self.shared.connected();
        if let Allowed::Announced(users) = &mut *lock(&self.allowed) {
            users.extend(connected);
        }
        self.shared.touch();
        Ok(())
    }

    /// Whether `user`'s audio is recorded.
    pub fn records(&self, user: UserId) -> bool {
        lock(&self.allowed).contains(user)
    }

    /// The next received frame of a recorded user, or `None` once the call
    /// has ended. Take them without long pauses: only the last 512 frames
    /// are kept, for all recorded users together, which is about ten seconds
    /// when one person speaks and two when five do.
    pub async fn next(&mut self) -> Option<Arc<VoiceFrame>> {
        self.live.recv().await
    }

    /// Received packets that could not be decrypted so far in the call
    /// (they are gaps, filled with loss concealment).
    pub fn undecryptable_packets(&self) -> u64 {
        self.shared.undecryptable()
    }

    /// Stops the recording.
    pub fn stop(self) {
        self.task.abort();
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.task.abort();
        self.shared.remove_recording(&self.allowed);
    }
}

fn lock(allowed: &Mutex<Allowed>) -> MutexGuard<'_, Allowed> {
    allowed.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The task of a recording: takes the call's frames and keeps those of
/// recorded users.
async fn record(
    mut frames: broadcast::Receiver<Arc<VoiceFrame>>,
    mut events: broadcast::Receiver<CallEvent>,
    allowed: Arc<Mutex<Allowed>>,
    live: mpsc::Sender<Arc<VoiceFrame>>,
) {
    loop {
        tokio::select! {
            frame = frames.recv() => match frame {
                Ok(frame) => {
                    if lock(&allowed).contains(frame.user) {
                        // A full buffer drops the frame: the consumer is
                        // too slow, and waiting would stall the others.
                        let _ = live.try_send(frame);
                    }
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::debug!(skipped, "a recording fell behind and skipped frames");
                }
                Err(broadcast::error::RecvError::Closed) => return,
            },
            event = events.recv() => match event {
                Ok(CallEvent::Disconnected(_)) | Err(broadcast::error::RecvError::Closed) => {
                    return;
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
            },
        }
    }
}
