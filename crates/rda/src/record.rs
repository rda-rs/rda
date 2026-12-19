//! Recording a running bot's traffic to a file, redacted, so a production
//! incident can be replayed in a test (feature `record`).
//!
//! A [`Recorder`] writes every gateway dispatch the bot receives, every
//! Reconnect and Invalid Session frame with which Discord ended a
//! connection or session, and every REST exchange the bot makes to a
//! [recording file](Recording), with timestamps. `rda_test::replay` (feature `replay` of `rda-test`) feeds
//! a recording to a bot under test with a fake clock and compares the REST
//! calls it makes with the recorded ones.
//!
//! ```no_run
//! use rda::prelude::*;
//! use rda::record::{RecordOptions, Recorder};
//!
//! # async fn run(token: rda::model::secret::Token) -> rda::Result {
//! let recorder = Recorder::start(RecordOptions::new("/var/lib/my-bot/recordings"))?;
//! Client::builder(token).record(recorder).build()?.run().await
//! # }
//! ```
//!
//! # Privacy
//!
//! Recording is opt-in and never on by default. Everything written goes
//! through the [`Redactor`]: secrets (the token is never seen at all:
//! request headers are not recorded and interaction and webhook tokens
//! in paths are reduced to the route template), IDs remapped with a key
//! that is never stored, user names, message content (unless
//! [`keep_content`](RecordOptions::keep_content)), contact details and
//! CDN signatures. A recording still describes what people did on a
//! server: the file is created readable by its owner only (mode 0600 on
//! Unix; on Windows it inherits the directory's permissions, so pick a
//! private directory), it has a [size limit](RecordOptions::max_bytes)
//! and older recordings in the directory are deleted after the
//! [retention period](RecordOptions::retention).
//!
//! # File format
//!
//! See [`Recording`]: JSON Lines, a header line with the format version,
//! then one line per gateway frame or REST exchange.

mod format;
pub mod redact;

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Mono, Wall};
use rda_gateway::shard::task::FrameTap;
use rda_http::transport::{Transport, TransportError};
use rda_rt::tokio::RealClock;

pub use format::{Body, Entry, GatewayEntry, GatewaySignal, Recording, RecordingError, RestEntry};
pub use redact::Redactor;

use format::Item;

/// How many entries may wait for the writer before new ones are dropped.
const QUEUE: usize = 4096;
/// The file name prefix of recordings; retention only touches these files.
const PREFIX: &str = "rda-recording-";
/// The file name suffix of recordings.
const SUFFIX: &str = ".jsonl";

/// Where and how a [`Recorder`] records.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct RecordOptions {
    /// The directory the recording file is created in (created if
    /// missing). Nothing else in it is touched except older recordings.
    pub dir: PathBuf,
    /// Keep message content and embeds instead of placeholders. Default
    /// `false`.
    pub keep_content: bool,
    /// The largest file size in bytes; once reached, nothing more is
    /// written (and a warning is logged). Default 256 MiB.
    pub max_bytes: u64,
    /// Recordings in the directory older than this are deleted when a
    /// recorder starts. Default 7 days.
    pub retention: Duration,
}

impl RecordOptions {
    /// Records into `dir` with the default limits: content replaced by
    /// placeholders, at most 256 MiB, older recordings kept 7 days.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            keep_content: false,
            max_bytes: 256 * 1024 * 1024,
            retention: Duration::from_secs(7 * 24 * 60 * 60),
        }
    }

    /// Keeps message content and embeds, for incidents that depend on the
    /// text (such as prefix commands). Secrets, IDs, names and contact
    /// details are still redacted.
    #[must_use]
    pub fn keep_content(self) -> Self {
        self.keep_content_if(true)
    }

    /// Keeps message content and embeds like
    /// [`keep_content`](Self::keep_content) if `condition` is true and
    /// redacts them (the default) if it is false.
    #[must_use]
    pub fn keep_content_if(mut self, condition: bool) -> Self {
        self.keep_content = condition;
        self
    }

    /// Stops writing once the file reaches `bytes`.
    #[must_use]
    pub fn max_bytes(mut self, bytes: u64) -> Self {
        self.max_bytes = bytes;
        self
    }

    /// Deletes recordings older than `retention` when a recorder starts.
    #[must_use]
    pub fn retention(mut self, retention: Duration) -> Self {
        self.retention = retention;
        self
    }
}

/// Writes a redacted recording of a bot's gateway dispatches and REST
/// exchanges. Cheap to clone; every clone writes to the same file.
///
/// Give it to [`ClientBuilder::record`](crate::client::ClientBuilder::record),
/// which records the shards' dispatches and, when the client builds its
/// own REST client ([`Client::run`](crate::client::Client::run)), the
/// REST exchanges. With a REST client of your own, wrap its transport
/// with [`transport`](Self::transport).
///
/// Redacting and writing happen on a thread of the recorder's own, so
/// neither the shards nor the REST calls wait for the disk. When the
/// writer falls behind by more than 4096 entries, new entries are dropped
/// and counted ([`dropped`](Self::dropped)).
#[derive(Clone)]
pub struct Recorder {
    shared: Arc<Shared>,
}

struct Shared {
    sender: Mutex<Option<SyncSender<Item>>>,
    clock: Arc<dyn Clock>,
    started: Mono,
    path: PathBuf,
    dropped: AtomicU64,
    full: Arc<AtomicBool>,
}

impl fmt::Debug for Recorder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Recorder")
            .field("path", &self.shared.path)
            .field("dropped", &self.dropped())
            .finish_non_exhaustive()
    }
}

impl Recorder {
    /// Creates a new recording file in `options.dir`, deletes the
    /// recordings there older than the retention period, and starts the
    /// writer thread. Timestamps come from the system clock.
    ///
    /// # Errors
    ///
    /// When the directory cannot be created or read, or the file cannot
    /// be created.
    pub fn start(options: RecordOptions) -> io::Result<Self> {
        Self::start_with_clock(options, Arc::new(RealClock::new()))
    }

    /// [`start`](Self::start) with timestamps from `clock`.
    ///
    /// # Errors
    ///
    /// As for [`start`](Self::start).
    pub fn start_with_clock(options: RecordOptions, clock: Arc<dyn Clock>) -> io::Result<Self> {
        std::fs::create_dir_all(&options.dir)?;
        let started_at = clock.wall();
        delete_expired(&options.dir, started_at, options.retention)?;
        let name = format!(
            "{PREFIX}{}-{}{SUFFIX}",
            started_at.as_unix_millis(),
            std::process::id()
        );
        let path = options.dir.join(name);
        let file = create_private(&path)?;
        let (sender, receiver) = std::sync::mpsc::sync_channel(QUEUE);
        let full = Arc::new(AtomicBool::new(false));
        let writer = format::Writer::new(
            file,
            started_at,
            options.keep_content,
            options.max_bytes,
            Arc::clone(&full),
        )?;
        std::thread::Builder::new()
            .name("rda-recorder".to_owned())
            .spawn(move || write_all(writer, &receiver))?;
        tracing::warn!(
            path = %path.display(),
            keep_content = options.keep_content,
            "recording gateway dispatches and REST calls (redacted) to a file"
        );
        Ok(Self {
            shared: Arc::new(Shared {
                sender: Mutex::new(Some(sender)),
                started: clock.mono(),
                clock,
                path,
                dropped: AtomicU64::new(0),
                full,
            }),
        })
    }

    /// The recording file.
    pub fn path(&self) -> &Path {
        &self.shared.path
    }

    /// How many entries were dropped because the writer fell behind.
    pub fn dropped(&self) -> u64 {
        self.shared.dropped.load(Ordering::Relaxed)
    }

    /// Whether the recorder still writes: `false` once the file reached
    /// its size limit, or after [`stop`](Self::stop).
    pub fn is_active(&self) -> bool {
        !self.shared.full.load(Ordering::Relaxed) && self.lock().is_some()
    }

    /// Stops recording: entries queued so far are still written, later
    /// ones are not. Every clone stops.
    pub fn stop(&self) {
        self.lock().take();
    }

    /// `transport` with its exchanges recorded.
    pub fn transport(&self, transport: Arc<dyn Transport>) -> Arc<dyn Transport> {
        Arc::new(RecordingTransport {
            inner: transport,
            recorder: self.clone(),
        })
    }

    /// The tap that records a shard's dispatches and its Reconnect and
    /// Invalid Session frames, for
    /// [`ShardOptions::tap`](rda_gateway::shard::task::ShardOptions::tap).
    pub fn tap(&self) -> Arc<dyn FrameTap> {
        Arc::new(self.clone())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<SyncSender<Item>>> {
        self.shared
            .sender
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Time since the recording started.
    fn elapsed(&self) -> Duration {
        self.shared
            .clock
            .mono()
            .saturating_duration_since(self.shared.started)
    }

    fn send(&self, item: Item) {
        let sender = self.lock().clone();
        let Some(sender) = sender else { return };
        match sender.try_send(item) {
            Ok(()) | Err(TrySendError::Disconnected(_)) => {}
            Err(TrySendError::Full(_)) => {
                self.shared.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

impl FrameTap for Recorder {
    fn dispatch(&self, shard: u32, frame: &Bytes) {
        self.send(Item::Gateway {
            at: self.elapsed(),
            shard,
            frame: frame.clone(),
        });
    }

    fn control(&self, shard: u32, frame: &Bytes) {
        self.dispatch(shard, frame);
    }
}

/// A transport that records each exchange of the transport it wraps.
struct RecordingTransport {
    inner: Arc<dyn Transport>,
    recorder: Recorder,
}

impl Transport for RecordingTransport {
    fn send(
        &self,
        request: http::Request<Bytes>,
    ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>> {
        let recorder = self.recorder.clone();
        let at = recorder.elapsed();
        let method = request.method().clone();
        let path = request.uri().path().to_owned();
        let query = request.uri().query().map(str::to_owned);
        let body = request.body().clone();
        let sent = self.inner.send(request);
        Box::pin(async move {
            let result = sent.await;
            let (status, headers, response, error) = match &result {
                Ok(response) => (
                    Some(response.status().as_u16()),
                    format::kept_headers(response.headers()),
                    response.body().clone(),
                    None,
                ),
                Err(error) => (None, Vec::new(), Bytes::new(), Some(error.kind())),
            };
            recorder.send(Item::Rest {
                at,
                method,
                path,
                query,
                request: body,
                status,
                headers,
                response,
                error,
            });
            result
        })
    }
}

/// The writer thread: writes items until every sender is gone, flushing
/// whenever the queue runs empty so the file is always current.
fn write_all(mut writer: format::Writer, receiver: &Receiver<Item>) {
    while let Ok(item) = receiver.recv() {
        writer.write(item);
        while let Ok(item) = receiver.try_recv() {
            writer.write(item);
        }
        writer.flush();
    }
    writer.flush();
}

/// Creates `path`, failing if it exists, readable by its owner only.
fn create_private(path: &Path) -> io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)
}

/// Deletes the recordings in `dir` last written more than `retention`
/// before `now`.
fn delete_expired(dir: &Path, now: Wall, retention: Duration) -> io::Result<()> {
    let retention = i64::try_from(retention.as_millis()).unwrap_or(i64::MAX);
    let cutoff = now.as_unix_millis().saturating_sub(retention);
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with(PREFIX) || !name.ends_with(SUFFIX) {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|since| i64::try_from(since.as_millis()).ok());
        if modified.is_some_and(|modified| modified < cutoff) {
            match std::fs::remove_file(entry.path()) {
                Ok(()) => tracing::info!(file = %name, "deleted an expired recording"),
                Err(error) => {
                    tracing::warn!(file = %name, %error, "cannot delete an expired recording");
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keep_content_with_a_condition_matches_the_plain_setter() {
        assert!(RecordOptions::new("rec").keep_content_if(true).keep_content);
        assert!(
            !RecordOptions::new("rec")
                .keep_content()
                .keep_content_if(false)
                .keep_content
        );
    }
}
