//! [`BlobStore`]: storage for large pieces of data, such as transcripts,
//! recordings, exports and backups.
//!
//! A *blob* is a name and any number of bytes. [`Kv`](crate::Kv) reads and
//! writes a value as a whole, which suits settings and small state; a blob
//! is written and read in pieces, so its size is limited by the storage and
//! not by the memory of the bot.
//!
//! - [`Blobs`] is what most code uses: `put` and `get` for data that fits in
//!   memory, `create` and `open` for data that does not, and helpers to list
//!   and clean up.
//! - [`BlobStore`] is the trait behind it, for backends: [`MemoryBlobs`],
//!   `DirectoryBlobs` (not on wasm32) for a directory on disk, and `S3Blobs`
//!   (feature `blob-s3`, not on wasm32) for a bucket at Amazon S3 or a
//!   service like it.
//!
//! # A blob is there completely or not at all
//!
//! Nothing a [`BlobWriter`] writes can be seen before
//! [`finish`](BlobWriter::finish). A crash, an error or a dropped writer
//! leaves the name as it was: absent, or with its previous contents. When
//! data consists of several blobs, write a small one that lists the others
//! last: whoever finds the list then finds everything in it.
//!
//! # Names
//!
//! A name is a path with `/` between its segments, such as
//! `transcripts/81384788765712384/ticket-12.html`. Every backend accepts
//! the same names, so what works in a test works in production;
//! [`check_name`] has the rules. Names differ when any character differs,
//! upper and lower case included, on every operating system.
//!
//! Prefer IDs to names that users chose: they are unique, they do not
//! change, and they always fit.
//!
//! # Examples
//!
//! ```
//! # async fn run(clock: std::sync::Arc<dyn rda_base::time::Clock>) -> Result<(), rda_store::StoreError> {
//! use std::sync::Arc;
//! use rda_store::{Blobs, MemoryBlobs};
//!
//! let blobs = Blobs::new(Arc::new(MemoryBlobs::new(clock)));
//! blobs.put("transcripts/1/ticket-12.html", "<p>Hello</p>").await?;
//! let saved = blobs.get("transcripts/1/ticket-12.html").await?;
//! assert_eq!(saved.as_deref(), Some(&b"<p>Hello</p>"[..]));
//! # Ok(()) }
//! ```

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_base::time::Wall;

use crate::StoreError;

#[cfg(not(target_arch = "wasm32"))]
mod directory;
#[cfg(not(target_arch = "wasm32"))]
mod disk_name;
mod memory;
#[cfg(all(feature = "blob-s3", not(target_arch = "wasm32")))]
mod s3;

#[cfg(not(target_arch = "wasm32"))]
pub use directory::DirectoryBlobs;
pub use memory::MemoryBlobs;
#[cfg(all(feature = "blob-s3", not(target_arch = "wasm32")))]
pub use s3::{S3Blobs, S3Builder};

/// The most bytes a blob name may have.
pub const MAX_NAME_LEN: usize = 512;

/// The most bytes one segment of a blob name (the part between two `/`) may
/// have.
pub const MAX_SEGMENT_LEN: usize = 80;

/// The most bytes one [`BlobReader::read`] returns, in every backend: 1 MiB.
pub const MAX_READ_LEN: usize = 1024 * 1024;

/// Checks that `name` can name a blob. Every backend calls this first, so
/// that all of them accept the same names.
///
/// A name has 1 to [`MAX_NAME_LEN`] bytes: one or more segments separated by
/// `/`, each of 1 to [`MAX_SEGMENT_LEN`] bytes. A segment is not `.` or
/// `..`, and has no backslash and no control character. So a name never
/// starts or ends with `/` and cannot lead out of the store. Everything else
/// is allowed, such as spaces, `:`, letters of any language and names that
/// Windows reserves (`con`): a backend whose storage cannot hold a
/// character stores it in another form.
///
/// # Errors
///
/// [`StoreError`] with [`Invalid`](crate::StoreErrorKind::Invalid), saying
/// which rule the name breaks.
///
/// # Examples
///
/// ```
/// use rda_store::blob::check_name;
///
/// assert!(check_name("backups/2026-12-25.json").is_ok());
/// assert!(check_name("../token.txt").is_err());
/// assert!(check_name("/etc/passwd").is_err());
/// ```
pub fn check_name(name: &str) -> Result<(), StoreError> {
    let refuse = |rule: String| {
        // The name may come from a user and be of any length.
        let shown: String = name.chars().take(100).collect();
        Err(StoreError::invalid(format!(
            "{shown:?} cannot name a blob: {rule}"
        )))
    };
    if name.is_empty() {
        return refuse("a name must not be empty".to_owned());
    }
    if name.len() > MAX_NAME_LEN {
        return refuse(format!(
            "it has {} bytes, and at most {MAX_NAME_LEN} are allowed",
            name.len()
        ));
    }
    if name.contains('\\') {
        return refuse("use `/` between segments, not a backslash".to_owned());
    }
    if name.contains(char::is_control) {
        return refuse("control characters are not allowed".to_owned());
    }
    for segment in name.split('/') {
        if segment.is_empty() {
            return refuse("it must not start or end with `/` or contain `//`".to_owned());
        }
        if segment == "." || segment == ".." {
            return refuse("`.` and `..` are not allowed as segments".to_owned());
        }
        if segment.len() > MAX_SEGMENT_LEN {
            return refuse(format!(
                "the segment {segment:?} has {} bytes, and at most {MAX_SEGMENT_LEN} are \
                 allowed between two `/`",
                segment.len()
            ));
        }
    }
    Ok(())
}

/// What a store knows about a blob without reading it.
///
/// Backends build one with [`BlobInfo::new`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BlobInfo {
    /// The name it was written under.
    pub name: Box<str>,
    /// Its length in bytes.
    pub size: u64,
    /// When it was finished, in store time ([`BlobStore::now`]). Some
    /// storages round this by up to two seconds.
    pub written_at: Wall,
}

impl BlobInfo {
    /// The description of the blob `name` of `size` bytes, finished at
    /// `written_at`. For backends.
    pub fn new(name: impl Into<Box<str>>, size: u64, written_at: Wall) -> Self {
        Self {
            name: name.into(),
            size,
            written_at,
        }
    }
}

/// Storage for named pieces of data of any size, written and read in a
/// stream.
///
/// This trait is for backends, and for code that must work with any of them.
/// To store and load blobs, use [`Blobs`], which wraps one.
///
/// # Contract
///
/// - A blob appears when [`BlobWriter::finish`] succeeds, completely, and
///   never before. It replaces an earlier blob of the same name in one step.
/// - Writers do not disturb each other. When two write the same name, the
///   one that finishes last wins, and its blob has its own bytes only.
/// - A [`BlobReader`] reads the blob it was opened on to the end, also when
///   that is replaced or deleted meanwhile.
/// - Every method that takes a name refuses one that [`check_name`] refuses.
///
/// Every backend passes [`conformance::blobs`](crate::conformance::blobs).
pub trait BlobStore: MaybeSend + MaybeSync + 'static {
    /// The backend's current time, which [`BlobInfo::written_at`] is
    /// measured in.
    ///
    /// # Errors
    ///
    /// [`StoreError`] with [`Unavailable`](crate::StoreErrorKind::Unavailable)
    /// when a networked backend cannot be reached.
    fn now(&self) -> BoxFuture<'_, Result<Wall, StoreError>>;

    /// Starts writing the blob `name`. Nothing is visible under the name
    /// before the writer's [`finish`](BlobWriter::finish).
    ///
    /// # Errors
    ///
    /// [`StoreError`] with [`Invalid`](crate::StoreErrorKind::Invalid) for a
    /// name [`check_name`] refuses, or another kind when the backend fails.
    fn create<'a>(
        &'a self,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Box<dyn BlobWriter>, StoreError>>;

    /// Opens the blob `name` for reading from its start, or returns `None`
    /// when there is none.
    ///
    /// # Errors
    ///
    /// Like [`create`](Self::create).
    fn open<'a>(
        &'a self,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Option<Box<dyn BlobReader>>, StoreError>>;

    /// The size and time of the blob `name`, or `None` when there is none.
    ///
    /// # Errors
    ///
    /// Like [`create`](Self::create).
    fn info<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Option<BlobInfo>, StoreError>>;

    /// One page of the blobs whose names start with `prefix`, sorted by name
    /// (byte by byte), beginning after the name `after`.
    ///
    /// The page has `limit` blobs, or all that are left when they are fewer.
    /// To go on, pass the last name of a page as `after`. `prefix` is plain
    /// text, not a directory: `logs/1` also finds `logs/12`, and an empty
    /// prefix finds every blob. Blobs written or deleted between two pages
    /// may be missed or seen; the others are listed exactly once.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails. A `prefix` or `after` that is
    /// not a valid name is not an error.
    fn list<'a>(
        &'a self,
        prefix: &'a str,
        after: Option<&'a str>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<BlobInfo>, StoreError>>;

    /// Deletes the blob `name`. Returns whether there was one.
    ///
    /// # Errors
    ///
    /// Like [`create`](Self::create).
    fn delete<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<bool, StoreError>>;
}

/// Writes one blob, made by [`Blobs::create`] (or [`BlobStore::create`]).
///
/// Call [`write`](Self::write) for each piece and then
/// [`finish`](Self::finish). Dropping the writer before that throws away
/// what was written.
///
/// After an error, or when the future of a `write` was dropped before it
/// completed, it is not known how much was written. The writer then refuses
/// to go on ([`Invalid`](crate::StoreErrorKind::Invalid)), so a blob with a
/// gap is never published: drop it and start again.
pub trait BlobWriter: MaybeSend {
    /// Appends `bytes`, of any length.
    ///
    /// A backend may collect small pieces before it stores them, so an error
    /// can belong to an earlier write.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails, for example because the disk
    /// is full, or with [`Invalid`](crate::StoreErrorKind::Invalid) after an
    /// earlier write failed or was dropped.
    fn write(&mut self, bytes: Vec<u8>) -> BoxFuture<'_, Result<(), StoreError>>;

    /// Publishes the blob under its name, in place of an earlier one.
    ///
    /// When this returns `Ok`, the blob is as safe as the backend makes it
    /// (on disk, not only in a cache of the operating system). Dropping the
    /// future does not take the call back: the blob may be published then,
    /// or not, but never in part.
    ///
    /// # Errors
    ///
    /// Like [`write`](Self::write). The name has its earlier contents then,
    /// or, when only the last step of making it safe failed, the new ones;
    /// writing the blob again is always right.
    fn finish(self: Box<Self>) -> BoxFuture<'static, Result<BlobInfo, StoreError>>;
}

/// Reads one blob from start to end, made by [`Blobs::open`] (or
/// [`BlobStore::open`]).
pub trait BlobReader: MaybeSend {
    /// The blob being read: its name, size and time.
    fn info(&self) -> &BlobInfo;

    /// The next piece, never empty and at most [`MAX_READ_LEN`] bytes, or
    /// `None` at the end.
    ///
    /// Do not drop the future before it completes (in a `select!`, for
    /// example): the piece may be lost, and the reader then refuses to go on
    /// rather than leave it out.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails, with
    /// [`Corrupt`](crate::StoreErrorKind::Corrupt) when the blob ends before
    /// its size, or with [`Invalid`](crate::StoreErrorKind::Invalid) after an
    /// earlier read failed or was dropped.
    fn read(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, StoreError>>;
}

/// How many blobs a [`BlobList`] asks the backend for at once.
const PAGE_LEN: usize = 1000;

/// Stores and loads blobs in a [`BlobStore`]. Cheap to clone.
///
/// See the [module](self) for what a blob is and how names look.
///
/// # Examples
///
/// Data that fits in memory:
///
/// ```
/// # async fn run(blobs: rda_store::Blobs) -> Result<(), rda_store::StoreError> {
/// blobs.put("backups/roles.json", "[]").await?;
/// if let Some(bytes) = blobs.get("backups/roles.json").await? {
///     println!("{} bytes", bytes.len());
/// }
/// # Ok(()) }
/// ```
///
/// Data of any size, piece by piece:
///
/// ```
/// # async fn run(blobs: rda_store::Blobs) -> Result<(), rda_store::StoreError> {
/// let mut writer = blobs.create("exports/members.csv").await?;
/// for id in 0..100_000 {
///     writer.write(format!("{id}\n").into_bytes()).await?;
/// }
/// let written = writer.finish().await?;
///
/// let mut left = written.size;
/// if let Some(mut reader) = blobs.open("exports/members.csv").await? {
///     while let Some(piece) = reader.read().await? {
///         left -= piece.len() as u64;
///     }
/// }
/// assert_eq!(left, 0);
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct Blobs {
    store: Arc<dyn BlobStore>,
}

impl Blobs {
    /// The blobs in `store`.
    pub fn new(store: Arc<dyn BlobStore>) -> Self {
        Self { store }
    }

    /// The backend.
    pub fn store(&self) -> &Arc<dyn BlobStore> {
        &self.store
    }

    /// Stores `bytes` as the blob `name`, in place of an earlier one.
    ///
    /// For data you have in memory already; write larger data piece by piece
    /// with [`create`](Self::create).
    ///
    /// # Errors
    ///
    /// [`StoreError`] with [`Invalid`](crate::StoreErrorKind::Invalid) for a
    /// name [`check_name`] refuses, or another kind when the backend fails.
    /// See [`BlobWriter::finish`] for what the name holds then.
    pub async fn put(&self, name: &str, bytes: impl Into<Vec<u8>>) -> Result<BlobInfo, StoreError> {
        let bytes = bytes.into();
        let mut writer = self.store.create(name).await?;
        writer.write(bytes).await?;
        writer.finish().await
    }

    /// The whole blob `name`, or `None` when there is none.
    ///
    /// The blob must fit in memory. When it may be large, look at its
    /// [size](Self::info) first, or read it piece by piece with
    /// [`open`](Self::open).
    ///
    /// # Errors
    ///
    /// [`StoreError`] with [`Invalid`](crate::StoreErrorKind::Invalid) for a
    /// name [`check_name`] refuses, or another kind when the backend fails.
    pub async fn get(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
        let Some(mut reader) = self.store.open(name).await? else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        while let Some(piece) = reader.read().await? {
            if bytes.is_empty() {
                bytes = piece;
            } else {
                bytes.extend_from_slice(&piece);
            }
        }
        Ok(Some(bytes))
    }

    /// Starts writing the blob `name` piece by piece. Nothing can be seen
    /// under the name before [`BlobWriter::finish`].
    ///
    /// # Errors
    ///
    /// [`StoreError`] with [`Invalid`](crate::StoreErrorKind::Invalid) for a
    /// name [`check_name`] refuses, or another kind when the backend fails.
    pub async fn create(&self, name: &str) -> Result<Box<dyn BlobWriter>, StoreError> {
        self.store.create(name).await
    }

    /// Opens the blob `name` to read it piece by piece, or returns `None`
    /// when there is none.
    ///
    /// # Errors
    ///
    /// Like [`create`](Self::create).
    pub async fn open(&self, name: &str) -> Result<Option<Box<dyn BlobReader>>, StoreError> {
        self.store.open(name).await
    }

    /// The size and time of the blob `name`, or `None` when there is none.
    ///
    /// # Errors
    ///
    /// Like [`create`](Self::create).
    pub async fn info(&self, name: &str) -> Result<Option<BlobInfo>, StoreError> {
        self.store.info(name).await
    }

    /// The blobs whose names start with `prefix`, sorted by name (byte by
    /// byte). An empty prefix lists every blob.
    ///
    /// `prefix` is plain text: `tickets/1` also finds `tickets/12.html`. End
    /// it with `/` to stay inside one folder.
    ///
    /// # Examples
    ///
    /// ```
    /// # async fn run(blobs: rda_store::Blobs) -> Result<(), rda_store::StoreError> {
    /// let mut list = blobs.list("transcripts/");
    /// let mut total = 0;
    /// while let Some(blob) = list.next().await? {
    ///     total += blob.size;
    /// }
    /// println!("{total} bytes of transcripts");
    /// # Ok(()) }
    /// ```
    pub fn list(&self, prefix: impl Into<String>) -> BlobList {
        BlobList {
            store: Arc::clone(&self.store),
            prefix: prefix.into(),
            after: None,
            page: Vec::new().into_iter(),
            done: false,
        }
    }

    /// Deletes the blob `name`. Returns whether there was one.
    ///
    /// # Errors
    ///
    /// Like [`create`](Self::create).
    pub async fn delete(&self, name: &str) -> Result<bool, StoreError> {
        self.store.delete(name).await
    }

    /// Deletes every blob whose name starts with `prefix` and returns how
    /// many there were, for example all of a server the bot has left. An
    /// empty prefix deletes everything.
    ///
    /// `prefix` is plain text, as in [`list`](Self::list): end it with `/`,
    /// or `transcripts/1` also deletes the blobs of `transcripts/12`.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails; some blobs may be deleted
    /// already then.
    pub async fn delete_all(&self, prefix: &str) -> Result<u64, StoreError> {
        self.delete_where(prefix, |_| true).await
    }

    /// Deletes the blobs whose names start with `prefix` and that were
    /// written more than `age` ago, and returns how many there were. Call it
    /// from a daily task to keep data for a limited time.
    ///
    /// `prefix` is plain text, as in [`list`](Self::list). A blob that is
    /// written again while this runs may be deleted, so do not use it on
    /// names that are replaced all the time.
    ///
    /// # Errors
    ///
    /// Like [`delete_all`](Self::delete_all).
    pub async fn delete_older_than(&self, prefix: &str, age: Duration) -> Result<u64, StoreError> {
        let oldest = self.store.now().await?.saturating_sub(age);
        self.delete_where(prefix, |blob| blob.written_at < oldest)
            .await
    }

    async fn delete_where(
        &self,
        prefix: &str,
        wanted: impl Fn(&BlobInfo) -> bool,
    ) -> Result<u64, StoreError> {
        let mut list = self.list(prefix);
        let mut deleted = 0;
        while let Some(blob) = list.next().await? {
            if wanted(&blob) && self.store.delete(&blob.name).await? {
                deleted += 1;
            }
        }
        Ok(deleted)
    }
}

impl fmt::Debug for Blobs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Blobs").finish_non_exhaustive()
    }
}

/// The blobs found by [`Blobs::list`], fetched page by page as they are
/// asked for.
///
/// Blobs written or deleted while the list is read may be missed or seen;
/// the others are listed exactly once.
pub struct BlobList {
    store: Arc<dyn BlobStore>,
    prefix: String,
    /// The last name of the pages fetched so far.
    after: Option<Box<str>>,
    page: std::vec::IntoIter<BlobInfo>,
    /// Whether `page` is the last one.
    done: bool,
}

impl BlobList {
    /// The next blob, or `None` at the end.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails. The list can be asked again
    /// then and goes on where it was.
    pub async fn next(&mut self) -> Result<Option<BlobInfo>, StoreError> {
        loop {
            if let Some(blob) = self.page.next() {
                return Ok(Some(blob));
            }
            if self.done {
                return Ok(None);
            }
            let page = self
                .store
                .list(&self.prefix, self.after.as_deref(), PAGE_LEN)
                .await?;
            self.done = page.len() < PAGE_LEN;
            if let Some(last) = page.last() {
                self.after = Some(last.name.clone());
            }
            self.page = page.into_iter();
        }
    }

    /// All blobs that are left, in one list.
    ///
    /// # Errors
    ///
    /// Like [`next`](Self::next).
    pub async fn all(mut self) -> Result<Vec<BlobInfo>, StoreError> {
        let mut blobs = Vec::new();
        while let Some(blob) = self.next().await? {
            blobs.push(blob);
        }
        Ok(blobs)
    }
}

impl fmt::Debug for BlobList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BlobList")
            .field("prefix", &self.prefix)
            .field("done", &self.done)
            .finish_non_exhaustive()
    }
}

/// The error of a writer or reader that cannot go on.
#[cfg(not(target_arch = "wasm32"))]
fn stopped(what: &str) -> StoreError {
    StoreError::invalid(format!(
        "an earlier {what} of this blob failed or was dropped before it completed, so it cannot \
         go on; start again from the beginning"
    ))
}
