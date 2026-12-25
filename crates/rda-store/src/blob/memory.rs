//! [`MemoryBlobs`]: blobs in memory.

use std::collections::BTreeMap;
use std::fmt;
use std::future::ready;
use std::ops::Bound;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Wall};

use super::{BlobInfo, BlobReader, BlobStore, BlobWriter, MAX_READ_LEN, check_name};
use crate::StoreError;

/// The in-process blob backend: every blob is kept in memory and gone when
/// the process ends.
///
/// For tests, and for bots that may lose their blobs on a restart. It
/// behaves like the backends that keep them, so code tested on it runs
/// unchanged on those. It has no size limit of its own: what is stored takes
/// memory until it is deleted.
///
/// Times come from the [`Clock`]. Cloning gives another handle to the same
/// blobs.
///
/// # Examples
///
/// ```
/// # async fn run(clock: std::sync::Arc<dyn rda_base::time::Clock>) -> Result<(), rda_store::StoreError> {
/// use std::sync::Arc;
/// use rda_store::{Blobs, MemoryBlobs};
///
/// let blobs = Blobs::new(Arc::new(MemoryBlobs::new(clock)));
/// let info = blobs.put("notes/1.txt", "Hello").await?;
/// assert_eq!(info.size, 5);
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct MemoryBlobs(Arc<Inner>);

struct Inner {
    clock: Arc<dyn Clock>,
    blobs: Mutex<BTreeMap<Box<str>, Blob>>,
}

#[derive(Clone)]
struct Blob {
    info: BlobInfo,
    /// The contents in pieces of at most [`MAX_READ_LEN`], none empty.
    /// Shared with the readers, which keep them when the blob is replaced.
    pieces: Arc<Vec<Vec<u8>>>,
}

impl MemoryBlobs {
    /// An empty store that takes the time from `clock`.
    // On wasm32 the clock need not be `Send`: everything runs on the one
    // JavaScript thread.
    #[cfg_attr(target_arch = "wasm32", allow(clippy::arc_with_non_send_sync))]
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self(Arc::new(Inner {
            clock,
            blobs: Mutex::default(),
        }))
    }
}

impl Inner {
    fn blobs(&self) -> MutexGuard<'_, BTreeMap<Box<str>, Blob>> {
        // Every change is one call on the map, so a panic elsewhere cannot
        // leave it half-changed and poisoning is ignored.
        self.blobs.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl fmt::Debug for MemoryBlobs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemoryBlobs")
            .field("blobs", &self.0.blobs().len())
            .finish()
    }
}

impl BlobStore for MemoryBlobs {
    fn now(&self) -> BoxFuture<'_, Result<Wall, StoreError>> {
        Box::pin(ready(Ok(self.0.clock.wall())))
    }

    fn create<'a>(
        &'a self,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Box<dyn BlobWriter>, StoreError>> {
        Box::pin(ready(check_name(name).map(|()| {
            Box::new(Writer {
                store: Arc::clone(&self.0),
                name: name.into(),
                size: 0,
                pieces: Vec::new(),
            }) as Box<dyn BlobWriter>
        })))
    }

    fn open<'a>(
        &'a self,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Option<Box<dyn BlobReader>>, StoreError>> {
        Box::pin(ready(check_name(name).map(|()| {
            let blob = self.0.blobs().get(name).cloned()?;
            Some(Box::new(Reader { blob, next: 0 }) as Box<dyn BlobReader>)
        })))
    }

    fn info<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Option<BlobInfo>, StoreError>> {
        Box::pin(ready(check_name(name).map(|()| {
            self.0.blobs().get(name).map(|blob| blob.info.clone())
        })))
    }

    fn list<'a>(
        &'a self,
        prefix: &'a str,
        after: Option<&'a str>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<BlobInfo>, StoreError>> {
        // Names with the prefix are next to each other in the map.
        let start = match after {
            Some(after) if after >= prefix => Bound::Excluded(after),
            _ => Bound::Included(prefix),
        };
        let found = self
            .0
            .blobs()
            .range::<str, _>((start, Bound::Unbounded))
            .take_while(|(name, _)| name.starts_with(prefix))
            .take(limit)
            .map(|(_, blob)| blob.info.clone())
            .collect();
        Box::pin(ready(Ok(found)))
    }

    fn delete<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<bool, StoreError>> {
        Box::pin(ready(
            check_name(name).map(|()| self.0.blobs().remove(name).is_some()),
        ))
    }
}

struct Writer {
    store: Arc<Inner>,
    name: Box<str>,
    size: u64,
    pieces: Vec<Vec<u8>>,
}

impl BlobWriter for Writer {
    fn write(&mut self, bytes: Vec<u8>) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async move {
            self.size += bytes.len() as u64;
            match self.pieces.last_mut() {
                // Many small writes become few pieces.
                Some(last) if last.len() + bytes.len() <= MAX_READ_LEN => {
                    last.extend_from_slice(&bytes);
                }
                _ if bytes.is_empty() => {}
                _ if bytes.len() <= MAX_READ_LEN => self.pieces.push(bytes),
                _ => self
                    .pieces
                    .extend(bytes.chunks(MAX_READ_LEN).map(<[u8]>::to_vec)),
            }
            Ok(())
        })
    }

    fn finish(self: Box<Self>) -> BoxFuture<'static, Result<BlobInfo, StoreError>> {
        Box::pin(async move {
            let mut blobs = self.store.blobs();
            // Read under the lock, so later blobs never have earlier times.
            let written_at = self.store.clock.wall();
            let info = BlobInfo::new(self.name.clone(), self.size, written_at);
            let blob = Blob {
                info: info.clone(),
                pieces: Arc::new(self.pieces),
            };
            blobs.insert(self.name, blob);
            Ok(info)
        })
    }
}

struct Reader {
    blob: Blob,
    /// The index of the piece to return next.
    next: usize,
}

impl BlobReader for Reader {
    fn info(&self) -> &BlobInfo {
        &self.blob.info
    }

    fn read(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, StoreError>> {
        Box::pin(async move {
            let piece = self.blob.pieces.get(self.next).cloned();
            self.next += usize::from(piece.is_some());
            Ok(piece)
        })
    }
}
