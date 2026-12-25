//! [`DirectoryBlobs`]: blobs as files in a directory.

use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::future::ready;
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, UNIX_EPOCH};

use rda_base::rt::{BoxFuture, Runtime};
use rda_base::time::{Clock, Wall};

use super::{BlobInfo, BlobReader, BlobStore, BlobWriter, check_name, disk_name, stopped};
use crate::blocking;
use crate::{StoreError, StoreErrorKind};

/// Where unfinished blobs are written, inside the root. No blob name is
/// written like this on disk.
const PARTIAL: &str = "%partial";

/// How much is written to or read from the disk at once.
const DISK_LEN: usize = 256 * 1024;

/// How often publishing a blob is tried when another process gets in the
/// way: it can remove the directory as empty just before the file arrives,
/// and on Windows two processes cannot replace one file at the same moment.
const PUBLISH_ATTEMPTS: usize = 32;

/// The blob backend on disk: one directory, with one file for each blob.
///
/// Blobs survive restarts and crashes. Reading and writing need little
/// memory, however large a blob is. For a bot whose processes run on several
/// machines, the directory would have to be on a disk that all of them see;
/// see [below](Self#several-processes).
///
/// # Files
///
/// A blob is a plain file at its name inside the directory, so
/// `transcripts/12.html` can be opened, copied and backed up with the usual
/// tools. Characters that some operating system cannot hold in a file name,
/// upper case letters among them, are written as `%` and two hex digits, and
/// some names get a `%` at the end; list and read blobs through the store
/// rather than relying on how a file is called. Files that the store did not
/// name this way are ignored.
///
/// Do not change the files while a bot uses them. On Unix, new files and
/// directories can be read by their owner only.
///
/// # Crash safety
///
/// A blob is written to a file of its own in the directory `%partial` and
/// moved to its name when it is finished, after its contents were flushed to
/// disk. So a crash, or a full disk, never leaves half a blob under a name.
/// Once [`finish`](BlobWriter::finish) returns `Ok`, the blob survives a
/// power loss too (on Windows, the new name may be lost with a power loss in
/// the first moments, as there is no way to flush a directory).
///
/// What a crashed process leaves in `%partial` is deleted by the next
/// [`open`](Self::open).
///
/// # Several processes
///
/// Several stores, in one process or in several, may use the same directory
/// at once; each recognizes the others' unfinished blobs by a file lock.
/// This needs a file system that supports file locks and replaces files
/// atomically: local disks do; test it before you rely on a network drive.
///
/// # Blocking
///
/// File I/O runs on the [`Runtime`]'s blocking thread pool, except that
/// dropping an unfinished writer deletes its file at once. Dropping a future
/// does not cancel the operation: it may still be applied.
///
/// # Listing
///
/// Each page of a list reads the directories that can hold matching names,
/// so listing one folder of many thousand blobs is slower than on a database.
/// Split large sets into folders, for example one for each server.
///
/// # Examples
///
/// ```no_run
/// # use std::sync::Arc;
/// # async fn run(clock: Arc<dyn rda_base::time::Clock>, runtime: Arc<dyn rda_base::rt::Runtime>) -> Result<(), rda_store::StoreError> {
/// use rda_store::{Blobs, DirectoryBlobs};
///
/// let blobs = Blobs::new(Arc::new(DirectoryBlobs::open("data/blobs", clock, runtime)?));
/// blobs.put("transcripts/12.html", "<p>Hello</p>").await?;
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct DirectoryBlobs(Arc<Inner>);

struct Inner {
    /// An absolute path, so a later change of the working directory does not
    /// move the store.
    root: PathBuf,
    clock: Arc<dyn Clock>,
    runtime: Arc<dyn Runtime>,
    slot: Slot,
    /// The number of the next unfinished file.
    next: AtomicU64,
    /// Held while a name changes. Replacing one file from two threads at the
    /// same time can fail on Windows.
    names: Mutex<()>,
}

impl DirectoryBlobs {
    /// Opens the store in the directory `path`, creating it (and missing
    /// parent directories) when it does not exist, and deletes the
    /// unfinished blobs of processes that crashed.
    ///
    /// This blocks for a moment; call it during startup, not from a busy
    /// async task. Blob times come from `clock`, and file I/O runs on
    /// `runtime`.
    ///
    /// # Errors
    ///
    /// [`StoreError`] with
    /// [`Unavailable`](crate::StoreErrorKind::Unavailable) when the directory
    /// cannot be created or written to, or its file system has no file
    /// locks.
    pub fn open(
        path: impl AsRef<Path>,
        clock: Arc<dyn Clock>,
        runtime: Arc<dyn Runtime>,
    ) -> Result<Self, StoreError> {
        let path = path.as_ref();
        let root = std::path::absolute(path).map_err(|error| failed("find", path, error))?;
        let partial = root.join(PARTIAL);
        make_directories(&partial).map_err(|error| failed("create", &partial, error))?;
        let slot = Slot::take(&partial)?;
        Ok(Self(Arc::new(Inner {
            root,
            clock,
            runtime,
            slot,
            next: AtomicU64::new(0),
            names: Mutex::new(()),
        })))
    }

    /// The directory of the store, as an absolute path.
    pub fn path(&self) -> &Path {
        &self.0.root
    }

    /// Checks `name`, then runs `work` with its path on the blocking pool.
    fn run<T, F>(&self, name: &str, work: F) -> BoxFuture<'static, Result<T, StoreError>>
    where
        T: Send + 'static,
        F: FnOnce(&Inner, Box<str>, PathBuf) -> Result<T, StoreError> + Send + 'static,
    {
        if let Err(error) = check_name(name) {
            return Box::pin(ready(Err(error)));
        }
        let inner = Arc::clone(&self.0);
        let name: Box<str> = name.into();
        blocking::run(&self.0.runtime, move || {
            let path = inner.root.join(disk_name::path(&name));
            work(&inner, name, path)
        })
    }
}

impl fmt::Debug for DirectoryBlobs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DirectoryBlobs")
            .field("path", &self.0.root)
            .finish_non_exhaustive()
    }
}

impl BlobStore for DirectoryBlobs {
    fn now(&self) -> BoxFuture<'_, Result<Wall, StoreError>> {
        Box::pin(ready(Ok(self.0.clock.wall())))
    }

    fn create<'a>(
        &'a self,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Box<dyn BlobWriter>, StoreError>> {
        let inner = Arc::clone(&self.0);
        self.run(name, move |_, name, _| {
            Ok(Box::new(Writer {
                partial: Some(Partial::create(Arc::clone(&inner))?),
                inner,
                name,
                buffer: Vec::new(),
            }) as Box<dyn BlobWriter>)
        })
    }

    fn open<'a>(
        &'a self,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Option<Box<dyn BlobReader>>, StoreError>> {
        let runtime = Arc::clone(&self.0.runtime);
        self.run(name, move |_, name, path| {
            let opened = File::open(&path).and_then(|file| {
                let metadata = file.metadata()?;
                Ok((file, metadata))
            });
            Ok(match found(opened, &path)? {
                Some((file, metadata)) if metadata.is_file() => Some(Box::new(Reader {
                    runtime,
                    info: BlobInfo::new(name, metadata.len(), written_at(&metadata)),
                    path,
                    file: Some(file),
                    done: 0,
                })
                    as Box<dyn BlobReader>),
                _ => None,
            })
        })
    }

    fn info<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Option<BlobInfo>, StoreError>> {
        self.run(name, |_, name, path| {
            Ok(found(fs::metadata(&path), &path)?
                .filter(fs::Metadata::is_file)
                .map(|metadata| BlobInfo::new(name, metadata.len(), written_at(&metadata))))
        })
    }

    fn list<'a>(
        &'a self,
        prefix: &'a str,
        after: Option<&'a str>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<BlobInfo>, StoreError>> {
        let inner = Arc::clone(&self.0);
        let mut list = List {
            prefix: prefix.to_owned(),
            after: after.map(str::to_owned),
            limit,
            blobs: Vec::new(),
        };
        blocking::run(&self.0.runtime, move || {
            list.visit(&inner.root, "")?;
            Ok(list.blobs)
        })
    }

    fn delete<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<bool, StoreError>> {
        self.run(name, |inner, _, path| inner.delete(&path))
    }
}

impl Inner {
    fn delete(&self, path: &Path) -> Result<bool, StoreError> {
        let _names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
        if found(fs::remove_file(path), path)?.is_none() {
            return Ok(false);
        }
        let mut directory = path.parent();
        if let Some(directory) = directory {
            flush_directory(directory)?;
        }
        // Remove the directories that are empty now. This fails on the first
        // that is not, and on one that a writer has just filled.
        while let Some(empty) = directory.filter(|directory| *directory != self.root) {
            if fs::remove_dir(empty).is_err() {
                break;
            }
            directory = empty.parent();
        }
        Ok(true)
    }

    /// Moves a complete file to `path`, replacing what is there.
    fn publish(&self, partial: &Path, path: &Path) -> io::Result<()> {
        let directory = path.parent().unwrap_or(&self.root);
        let _names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
        let mut attempt = 1;
        loop {
            match make_directories(directory).and_then(|()| fs::rename(partial, path)) {
                Err(error)
                    if attempt < PUBLISH_ATTEMPTS
                        && (error.kind() == ErrorKind::NotFound
                            || (cfg!(windows) && error.kind() == ErrorKind::PermissionDenied)) =>
                {
                    attempt += 1;
                    std::thread::yield_now();
                }
                result => return result,
            }
        }
    }

    /// Flushes the directories from the one of `path` up to the root, so the
    /// blob is found again after a power loss.
    fn flush_directories(&self, path: &Path) -> Result<(), StoreError> {
        for directory in path.ancestors().skip(1) {
            flush_directory(directory)?;
            if directory == self.root {
                break;
            }
        }
        Ok(())
    }
}

/// The directory in which one open store writes its unfinished files.
///
/// Slot `n` is the directory `n` beside the file `n.lock`. A store holds the
/// lock on that file for as long as it is open, and the operating system
/// releases it when the process ends in any way. So a slot whose lock is free
/// belongs to nobody, and what is in it was left by a crash. Lock files are
/// never deleted: a new file of the same name could then be locked by one
/// process while another still holds the old one.
struct Slot {
    directory: PathBuf,
    /// Holds the lock; closing the file releases it.
    _lock: File,
}

impl Slot {
    /// Takes the first free slot and empties every other free one.
    fn take(partial: &Path) -> Result<Self, StoreError> {
        let mut taken = None;
        for number in 0_u32.. {
            let path = partial.join(format!("{number}.lock"));
            let lock = match OpenOptions::new()
                .read(true)
                .write(true)
                .create(taken.is_none())
                .truncate(false)
                .open(&path)
            {
                Ok(lock) => lock,
                Err(error) if error.kind() == ErrorKind::NotFound && taken.is_some() => break,
                Err(error) => return Err(failed("open", &path, error)),
            };
            match lock.try_lock() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => continue,
                Err(TryLockError::Error(error)) => return Err(failed("lock", &path, error)),
            }
            let directory = partial.join(number.to_string());
            empty(&directory);
            if taken.is_none() {
                make_directories(&directory)
                    .map_err(|error| failed("create", &directory, error))?;
                taken = Some(Self {
                    directory,
                    _lock: lock,
                });
            }
        }
        taken.ok_or_else(|| {
            StoreError::unavailable(format!(
                "every slot for unfinished blobs in `{}` is in use",
                partial.display()
            ))
        })
    }
}

/// Deletes the files in a directory of unfinished blobs. One that cannot be
/// deleted only takes space, so it is no reason to refuse the store.
fn empty(directory: &Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut deleted = 0_u32;
    for entry in entries.flatten() {
        let path = entry.path();
        match fs::remove_file(&path) {
            Ok(()) => deleted += 1,
            Err(error) => tracing::warn!(
                path = %path.display(),
                %error,
                "cannot delete an unfinished blob of an earlier run"
            ),
        }
    }
    if deleted > 0 {
        tracing::info!(
            deleted,
            directory = %directory.display(),
            "deleted unfinished blobs of an earlier run"
        );
    }
}

/// The file of an unfinished blob. It is deleted when this is dropped before
/// the blob was published.
struct Partial {
    inner: Arc<Inner>,
    path: PathBuf,
    /// `None` once the blob was published or its file was closed.
    file: Option<File>,
    size: u64,
    published: bool,
}

impl Partial {
    fn create(inner: Arc<Inner>) -> Result<Self, StoreError> {
        loop {
            let number = inner.next.fetch_add(1, Ordering::Relaxed);
            let path = inner.slot.directory.join(number.to_string());
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            match options.open(&path) {
                Ok(file) => {
                    return Ok(Self {
                        inner,
                        path,
                        file: Some(file),
                        size: 0,
                        published: false,
                    });
                }
                // A file of an earlier run that could not be deleted.
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(failed("create", &path, error)),
            }
        }
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), StoreError> {
        let Some(file) = &mut self.file else {
            return Err(stopped("write"));
        };
        file.write_all(bytes)
            .map_err(|error| failed("write", &self.path, error))?;
        self.size += bytes.len() as u64;
        Ok(())
    }

    fn publish(mut self, name: Box<str>) -> Result<BlobInfo, StoreError> {
        let Some(file) = self.file.take() else {
            return Err(stopped("write"));
        };
        let now = self.inner.clock.wall();
        // The time belongs to the store's clock. A file system that cannot
        // set it keeps the time of the last write, which is close.
        let millis = Duration::from_millis(now.as_unix_millis().unsigned_abs());
        let time = if now.as_unix_millis() < 0 {
            UNIX_EPOCH.checked_sub(millis)
        } else {
            UNIX_EPOCH.checked_add(millis)
        };
        if let Some(time) = time {
            let _ = file.set_modified(time);
        }
        file.sync_all()
            .map_err(|error| failed("write", &self.path, error))?;
        drop(file);
        let path = self.inner.root.join(disk_name::path(&name));
        self.inner
            .publish(&self.path, &path)
            .map_err(|error| failed("write", &path, error))?;
        self.published = true;
        self.inner.flush_directories(&path)?;
        Ok(BlobInfo::new(name, self.size, now))
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        // Close it first: some file systems keep an open file.
        drop(self.file.take());
        if !self.published
            && let Err(error) = fs::remove_file(&self.path)
        {
            tracing::warn!(
                path = %self.path.display(),
                %error,
                "cannot delete an unfinished blob; the next start tries again"
            );
        }
    }
}

struct Writer {
    inner: Arc<Inner>,
    name: Box<str>,
    /// `None` while a write runs, and for good after one that failed or whose
    /// future was dropped.
    partial: Option<Partial>,
    /// Small writes, collected until they are worth a trip to the disk.
    buffer: Vec<u8>,
}

impl BlobWriter for Writer {
    fn write(&mut self, bytes: Vec<u8>) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async move {
            if self.partial.is_none() {
                return Err(stopped("write"));
            }
            if self.buffer.len() + bytes.len() < DISK_LEN {
                self.buffer.extend_from_slice(&bytes);
                return Ok(());
            }
            let Some(mut partial) = self.partial.take() else {
                return Err(stopped("write"));
            };
            let mut buffer = std::mem::take(&mut self.buffer);
            let (partial, buffer) = blocking::run(&self.inner.runtime, move || {
                partial.write(&buffer)?;
                partial.write(&bytes)?;
                buffer.clear();
                Ok((partial, buffer))
            })
            .await?;
            self.partial = Some(partial);
            self.buffer = buffer;
            Ok(())
        })
    }

    fn finish(self: Box<Self>) -> BoxFuture<'static, Result<BlobInfo, StoreError>> {
        let Self {
            inner,
            name,
            partial,
            buffer,
        } = *self;
        let Some(mut partial) = partial else {
            return Box::pin(ready(Err(stopped("write"))));
        };
        blocking::run(&inner.runtime, move || {
            partial.write(&buffer)?;
            partial.publish(name)
        })
    }
}

struct Reader {
    runtime: Arc<dyn Runtime>,
    info: BlobInfo,
    path: PathBuf,
    /// `None` while a read runs, and for good after one that failed or whose
    /// future was dropped.
    file: Option<File>,
    /// How many bytes were returned so far.
    done: u64,
}

impl BlobReader for Reader {
    fn info(&self) -> &BlobInfo {
        &self.info
    }

    fn read(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, StoreError>> {
        Box::pin(async move {
            let left = self.info.size.saturating_sub(self.done);
            if left == 0 {
                return Ok(None);
            }
            let file = self.file.take().ok_or_else(|| stopped("read"))?;
            let len = usize::try_from(left).map_or(DISK_LEN, |left| left.min(DISK_LEN));
            let path = self.path.clone();
            let (file, bytes) = blocking::run(&self.runtime, move || {
                let mut bytes = Vec::with_capacity(len);
                (&file)
                    .take(len as u64)
                    .read_to_end(&mut bytes)
                    .map_err(|error| failed("read", &path, error))?;
                Ok((file, bytes))
            })
            .await?;
            if bytes.is_empty() {
                return Err(StoreError::corrupt(format!(
                    "the blob {:?} ends after {} of its {} bytes; its file was changed while it \
                     was read",
                    self.info.name, self.done, self.info.size
                )));
            }
            self.file = Some(file);
            self.done += bytes.len() as u64;
            Ok(Some(bytes))
        })
    }
}

/// Collects one page of blobs by walking the directories in the order of the
/// names.
struct List {
    prefix: String,
    after: Option<String>,
    limit: usize,
    blobs: Vec<BlobInfo>,
}

impl List {
    /// Adds the blobs in `directory`, whose names start with `base`.
    fn visit(&mut self, directory: &Path, base: &str) -> Result<(), StoreError> {
        if self.blobs.len() >= self.limit {
            return Ok(());
        }
        // Deleted since its parent was read: nothing in it any more.
        let Some(entries) = found(fs::read_dir(directory), directory)? else {
            return Ok(());
        };
        let mut children = Vec::new();
        for entry in entries {
            let Some(entry) = found(entry, directory)? else {
                continue;
            };
            let Some(kind) = found(entry.file_type(), directory)? else {
                continue;
            };
            let is_directory = kind.is_dir();
            if !is_directory && !kind.is_file() {
                continue;
            }
            let file_name = entry.file_name();
            let Some(segment) = file_name
                .to_str()
                .and_then(|name| disk_name::decode(name, is_directory))
            else {
                continue;
            };
            // With its `/`, a directory sorts where its blobs belong among
            // the files beside it.
            let name = format!("{base}{segment}{}", if is_directory { "/" } else { "" });
            let wanted = if is_directory {
                self.may_contain(&name)
            } else {
                self.wants(&name)
            };
            if wanted {
                children.push((name, is_directory, entry.path()));
            }
        }
        children.sort_unstable();
        for (name, is_directory, path) in children {
            if self.blobs.len() >= self.limit {
                break;
            }
            if is_directory {
                self.visit(&path, &name)?;
            } else if let Some(metadata) = found(fs::metadata(&path), &path)? {
                self.blobs
                    .push(BlobInfo::new(name, metadata.len(), written_at(&metadata)));
            }
        }
        Ok(())
    }

    fn wants(&self, name: &str) -> bool {
        name.starts_with(&self.prefix)
            && self.after.as_deref().is_none_or(|after| name > after)
            && check_name(name).is_ok()
    }

    /// Whether a blob whose name starts with `directory` (which ends with
    /// `/`) can be on this page.
    fn may_contain(&self, directory: &str) -> bool {
        (directory.starts_with(&self.prefix) || self.prefix.starts_with(directory))
            && self
                .after
                .as_deref()
                .is_none_or(|after| after < directory || after.starts_with(directory))
            // No valid name is longer, however deep the directories go.
            && directory.len() < super::MAX_NAME_LEN
    }
}

/// The time a file was finished.
fn written_at(metadata: &fs::Metadata) -> Wall {
    let millis = |duration: Duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX);
    let since_epoch = metadata.modified().map(|time| {
        time.duration_since(UNIX_EPOCH)
            .map_or_else(|before| -millis(before.duration()), millis)
    });
    // Every file system RDA runs on has modification times.
    Wall::from_unix_millis(since_epoch.unwrap_or(0))
}

fn make_directories(path: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(path)
}

/// Makes the names in `directory` survive a power loss.
#[cfg(unix)]
fn flush_directory(directory: &Path) -> Result<(), StoreError> {
    match File::open(directory).and_then(|directory| directory.sync_all()) {
        // Some file systems cannot flush a directory, and one that was
        // deleted meanwhile has nothing to flush.
        Err(error)
            if !matches!(
                error.kind(),
                ErrorKind::InvalidInput | ErrorKind::Unsupported | ErrorKind::NotFound
            ) =>
        {
            Err(failed("flush", directory, error))
        }
        _ => Ok(()),
    }
}

/// Windows has no way to flush a directory; NTFS keeps its names in a
/// journal, so they are consistent after a crash.
#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn flush_directory(_directory: &Path) -> Result<(), StoreError> {
    Ok(())
}

/// Turns "there is no such file" into `None`.
fn found<T>(result: io::Result<T>, path: &Path) -> Result<Option<T>, StoreError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(None)
        }
        Err(error) => Err(failed("read", path, error)),
    }
}

/// The error of a file operation, with the operating system's as its source.
fn failed(what: &str, path: &Path, error: io::Error) -> StoreError {
    let kind = match error.kind() {
        ErrorKind::FileTooLarge => StoreErrorKind::TooLarge,
        _ => StoreErrorKind::Unavailable,
    };
    StoreError::new(
        kind,
        format!(
            "cannot {what} `{}` in the blob directory: {error}",
            path.display()
        ),
    )
    .with_source(error)
}
