//! The blob backends: the conformance suite, the `Blobs` helpers, and what a
//! directory on disk must survive.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use rda_base::time::{Wall, secs};
use rda_rt::test::TestClock;
use rda_store::{Blobs, MemoryBlobs, StoreErrorKind, conformance};

fn clock() -> TestClock {
    TestClock::new(Wall::from_unix_millis(1_700_000_000_000))
}

#[tokio::test(start_paused = true)]
async fn memory_passes_the_conformance_suite() {
    let clock = clock();
    let store = MemoryBlobs::new(Arc::new(clock.clone()));
    conformance::blobs(&store, |by| {
        let clock = clock.clone();
        async move { clock.advance(by).await }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn lists_go_through_every_page() {
    let blobs = Blobs::new(Arc::new(MemoryBlobs::new(Arc::new(clock()))));
    for number in 0..2500 {
        blobs.put(&format!("many/{number:04}"), "x").await.unwrap();
    }
    blobs.put("other", "x").await.unwrap();
    let listed = blobs.list("many/").all().await.unwrap();
    assert_eq!(listed.len(), 2500);
    assert!(listed.is_sorted_by(|a, b| a.name < b.name));
    assert_eq!(blobs.list("").all().await.unwrap().len(), 2501);
    assert_eq!(blobs.delete_all("many/").await.unwrap(), 2500);
    assert_eq!(blobs.list("").all().await.unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn old_blobs_are_deleted_by_age() {
    let clock = clock();
    let blobs = Blobs::new(Arc::new(MemoryBlobs::new(Arc::new(clock.clone()))));
    blobs.put("logs/old", "x").await.unwrap();
    blobs.put("keep/old", "x").await.unwrap();
    clock.advance(secs(100)).await;
    blobs.put("logs/new", "x").await.unwrap();
    assert_eq!(
        blobs.delete_older_than("logs/", secs(100)).await.unwrap(),
        0
    );
    clock.advance(secs(1)).await;
    assert_eq!(
        blobs.delete_older_than("logs/", secs(100)).await.unwrap(),
        1
    );
    let left = blobs.list("").all().await.unwrap();
    let left: Vec<&str> = left.iter().map(|blob| &*blob.name).collect();
    assert_eq!(left, ["keep/old", "logs/new"]);
}

#[tokio::test(start_paused = true)]
async fn a_refused_name_says_why() {
    let blobs = Blobs::new(Arc::new(MemoryBlobs::new(Arc::new(clock()))));
    let error = blobs.put("..\\token.txt", "x").await.unwrap_err();
    assert_eq!(error.kind(), StoreErrorKind::Invalid);
    assert!(error.to_string().contains("not a backslash"), "{error}");
    let long = "x".repeat(100_000);
    let error = blobs.get(&long).await.unwrap_err().to_string();
    assert!(error.len() < 400, "the message must stay short: {error}");
}

mod directory {
    use std::path::Path;
    use std::task::{Context, Waker};

    use rda_base::rt::{BlockingWork, BoxFuture, Runtime, TaskHandle};
    use rda_rt::tokio::{TaskTracker, TokioRuntime};
    use rda_store::{BlobStore, DirectoryBlobs};

    use super::*;

    /// A fresh directory under the system temp directory, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let name = format!(
                "rda-store-blobs-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let path = std::env::temp_dir().join(name);
            let _ = std::fs::remove_dir_all(&path);
            Self(path)
        }

        fn root(&self) -> PathBuf {
            self.0.join("nested").join("blobs")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn open_with(path: &Path, clock: &TestClock) -> DirectoryBlobs {
        let runtime = Arc::new(TokioRuntime::new(TaskTracker::new()));
        DirectoryBlobs::open(path, Arc::new(clock.clone()), runtime).unwrap()
    }

    fn open(dir: &TempDir) -> DirectoryBlobs {
        open_with(&dir.root(), &clock())
    }

    /// The files of unfinished blobs.
    fn unfinished(dir: &TempDir) -> usize {
        let mut count = 0;
        for slot in std::fs::read_dir(dir.root().join("%partial")).unwrap() {
            let slot = slot.unwrap().path();
            if slot.is_dir() {
                count += std::fs::read_dir(slot).unwrap().count();
            }
        }
        count
    }

    #[tokio::test(start_paused = true)]
    async fn passes_the_conformance_suite() {
        let dir = TempDir::new();
        let clock = clock();
        let store = open_with(&dir.root(), &clock);
        conformance::blobs(&store, |by| {
            let clock = clock.clone();
            async move { clock.advance(by).await }
        })
        .await;
        assert_eq!(unfinished(&dir), 0);
        // Deleting the last blob of a directory removes the directory.
        let left: Vec<_> = std::fs::read_dir(dir.root())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, ["%partial"]);
    }

    #[tokio::test]
    async fn blobs_survive_reopening_and_are_plain_files() {
        let dir = TempDir::new();
        let blobs = Blobs::new(Arc::new(open(&dir)));
        let written = blobs.put("tickets/12.html", "<p>Hi</p>").await.unwrap();
        drop(blobs);
        let file = dir.root().join("tickets").join("12.html");
        assert_eq!(std::fs::read(file).unwrap(), b"<p>Hi</p>");

        let store = open(&dir);
        assert!(store.path().is_absolute());
        let blobs = Blobs::new(Arc::new(store));
        assert_eq!(blobs.info("tickets/12.html").await.unwrap(), Some(written));
        assert_eq!(
            blobs.get("tickets/12.html").await.unwrap().as_deref(),
            Some(&b"<p>Hi</p>"[..])
        );
    }

    #[tokio::test]
    async fn what_a_crash_left_is_deleted_at_the_next_start() {
        let dir = TempDir::new();
        // Two processes that ended without cleaning up: their files are
        // there, and nobody holds the locks.
        let partial = dir.root().join("%partial");
        for slot in ["0", "1"] {
            std::fs::create_dir_all(partial.join(slot)).unwrap();
            std::fs::write(partial.join(format!("{slot}.lock")), "").unwrap();
            std::fs::write(partial.join(slot).join("0"), "half a bl").unwrap();
        }
        assert_eq!(unfinished(&dir), 2);
        let blobs = Blobs::new(Arc::new(open(&dir)));
        assert_eq!(unfinished(&dir), 0);
        assert!(blobs.list("").all().await.unwrap().is_empty());
        blobs.put("a", "x").await.unwrap();
        assert_eq!(blobs.get("a").await.unwrap().as_deref(), Some(&b"x"[..]));
    }

    #[tokio::test]
    async fn a_second_store_leaves_the_unfinished_blobs_of_the_first() {
        let dir = TempDir::new();
        let first = open(&dir);
        let mut writer = first.create("a.bin").await.unwrap();
        writer.write(vec![7; 1_000_000]).await.unwrap();
        // The writer alone keeps the slot.
        drop(first);
        let second = Blobs::new(Arc::new(open(&dir)));
        assert_eq!(unfinished(&dir), 1);
        second.put("a.bin", "second").await.unwrap();
        writer.write(vec![7; 1_000_000]).await.unwrap();
        writer.finish().await.unwrap();
        assert_eq!(second.get("a.bin").await.unwrap(), Some(vec![7; 2_000_000]));
        assert_eq!(unfinished(&dir), 0);
    }

    #[tokio::test]
    async fn two_stores_write_and_delete_the_same_names() {
        let dir = TempDir::new();
        let stores = [
            Blobs::new(Arc::new(open(&dir))),
            Blobs::new(Arc::new(open(&dir))),
        ];
        let mut tasks = Vec::new();
        for number in 0..8_u8 {
            // Directories vanish under the writer.
            let [writes, deletes] = stores.clone();
            tasks.push(tokio::spawn(async move {
                for round in 0..20 {
                    let name = format!("deep/{number}/{round}/blob");
                    writes.put(&name, vec![number; 100]).await.unwrap();
                    assert!(deletes.delete(&name).await.unwrap());
                }
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        assert!(stores[0].list("").all().await.unwrap().is_empty());

        // Both replace one blob again and again, while it is read.
        let mut tasks = Vec::new();
        for (number, blobs) in (0_u8..).zip(stores.clone()) {
            tasks.push(tokio::spawn(async move {
                for _ in 0..100 {
                    blobs.put("one", vec![number; 5000]).await.unwrap();
                    let read = blobs.get("one").await.unwrap().unwrap();
                    assert_eq!(read.len(), 5000);
                    assert!(read.iter().all(|byte| *byte == read[0]));
                }
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(unfinished(&dir), 0);
    }

    #[tokio::test]
    async fn a_dropped_writer_deletes_its_file() {
        let dir = TempDir::new();
        let store = open(&dir);
        let mut writer = store.create("a").await.unwrap();
        writer.write(vec![1; 1_000_000]).await.unwrap();
        assert_eq!(unfinished(&dir), 1);
        drop(writer);
        assert_eq!(unfinished(&dir), 0);
    }

    #[tokio::test]
    async fn a_dropped_write_is_never_published_with_a_gap() {
        let dir = TempDir::new();
        let store = open(&dir);
        let mut cx = Context::from_waker(Waker::noop());
        let mut writer = loop {
            let mut writer = store.create("a").await.unwrap();
            let mut write = writer.write(vec![1; 1_000_000]);
            // The work is on its way to the blocking pool; the caller gives
            // up. Now and then the pool is done before the first look.
            let is_done = write.as_mut().poll(&mut cx).is_ready();
            drop(write);
            if !is_done {
                break writer;
            }
        };
        let error = writer.write(vec![2]).await.unwrap_err();
        assert_eq!(error.kind(), StoreErrorKind::Invalid);
        let error = writer.finish().await.unwrap_err();
        assert_eq!(error.kind(), StoreErrorKind::Invalid);
        assert_eq!(store.info("a").await.unwrap(), None);
    }

    #[tokio::test]
    async fn files_of_others_are_not_blobs() {
        let dir = TempDir::new();
        let blobs = Blobs::new(Arc::new(open(&dir)));
        blobs.put("mine.txt", "x").await.unwrap();
        std::fs::write(dir.root().join(".DS_Store"), "x").unwrap();
        std::fs::create_dir(dir.root().join("Some Folder")).unwrap();
        std::fs::write(dir.root().join("Some Folder").join("a.txt"), "x").unwrap();
        // A directory where the blob `folder.txt` would be.
        std::fs::create_dir(dir.root().join("folder.txt")).unwrap();
        let listed = blobs.list("").all().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(blobs.get("folder.txt").await.ok().flatten(), None);
        assert_eq!(blobs.info("folder.txt").await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_file_cut_short_is_reported() {
        let dir = TempDir::new();
        let store = open(&dir);
        let blobs = Blobs::new(Arc::new(store));
        blobs.put("a.bin", vec![1; 600_000]).await.unwrap();
        let mut reader = blobs.open("a.bin").await.unwrap().unwrap();
        reader.read().await.unwrap().unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(dir.root().join("a.bin"))
            .unwrap()
            .set_len(10)
            .unwrap();
        let error = reader.read().await.unwrap_err();
        assert_eq!(error.kind(), StoreErrorKind::Corrupt, "{error}");
    }

    #[tokio::test]
    async fn a_file_in_place_of_the_directory_is_an_error() {
        let dir = TempDir::new();
        std::fs::create_dir_all(dir.root().parent().unwrap()).unwrap();
        std::fs::write(dir.root(), "not a directory").unwrap();
        let runtime = Arc::new(TokioRuntime::new(TaskTracker::new()));
        let error = DirectoryBlobs::open(dir.root(), Arc::new(clock()), runtime).unwrap_err();
        assert_eq!(error.kind(), StoreErrorKind::Unavailable, "{error}");
    }

    /// A runtime that never runs anything, like one that has shut down.
    struct Stopped;

    impl Runtime for Stopped {
        fn spawn(&self, _: BoxFuture<'static, ()>) -> TaskHandle {
            unreachable!("the store spawns blocking work only")
        }

        fn spawn_blocking(&self, work: BlockingWork) -> TaskHandle {
            drop(work);
            TokioRuntime::new(TaskTracker::new()).spawn(Box::pin(async {}))
        }
    }

    #[tokio::test]
    async fn work_that_never_runs_is_an_error() {
        let dir = TempDir::new();
        let store = DirectoryBlobs::open(dir.root(), Arc::new(clock()), Arc::new(Stopped)).unwrap();
        let error = store.info("a").await.unwrap_err();
        assert_eq!(error.kind(), StoreErrorKind::Unavailable);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn only_the_owner_can_read_the_files() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = TempDir::new();
        let blobs = Blobs::new(Arc::new(open(&dir)));
        blobs.put("a/b.txt", "x").await.unwrap();
        let mode = |path: PathBuf| std::fs::metadata(path).unwrap().permissions().mode() & 0o077;
        assert_eq!(mode(dir.root().join("a")), 0);
        assert_eq!(mode(dir.root().join("a").join("b.txt")), 0);
    }
}
