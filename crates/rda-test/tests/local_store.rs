//! The store-backed features on the file store: per-guild settings and
//! jobs keep working, and keep their data, when the bot's store is a
//! `LocalStore` that is closed and opened again.
#![cfg(all(feature = "gateway", not(target_arch = "wasm32")))]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rda::config::{ConfigSection, GuildConfig};
use rda::jobs::{Job, JobCtx, Jobs};
use rda::store::Store;
use rda::{Error, Result};
use rda_base::time::{Clock, Wall};
use rda_model::id::GuildId;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_store::LocalStore;
use tokio::sync::oneshot;

/// A fresh directory under the system temp directory, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let unique = format!(
            "rda-test-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        )
        .replace(['(', ')'], "");
        let path = std::env::temp_dir().join(unique);
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn file(&self) -> PathBuf {
        self.0.join("bot.rda")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn clock() -> TestClock {
    TestClock::new(Wall::from_unix_millis(1_800_000_000_000))
}

/// A `Store` on the file in `dir`.
fn open(dir: &TempDir, clock: &TestClock) -> Store {
    let clock: Arc<dyn Clock> = Arc::new(clock.clone());
    let runtime = Arc::new(TokioRuntime::new(TaskTracker::new()));
    let backend = LocalStore::open(dir.file(), Arc::clone(&clock), runtime).unwrap();
    Store::new(backend, clock)
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct Greeting {
    text: String,
}

impl ConfigSection for Greeting {
    const NAME: &'static str = "greeting";
}

#[tokio::test(start_paused = true)]
async fn guild_settings_survive_reopening_the_store() {
    let dir = TempDir::new("config");
    let clock = clock();
    let guild = GuildId::new(42).unwrap();
    {
        let store = open(&dir, &clock);
        let mut config = GuildConfig::<Greeting>::load(&store, guild).await.unwrap();
        config
            .update(|greeting| greeting.text = "Willkommen!".to_owned())
            .await
            .unwrap();
        // A second writer from a stale read still lands on top of the first.
        let mut stale = GuildConfig::<Greeting>::load(&store, guild).await.unwrap();
        stale
            .update(|greeting| greeting.text.push_str(" Schön, dass du da bist."))
            .await
            .unwrap();
    }
    let store = open(&dir, &clock);
    let config = GuildConfig::<Greeting>::load(&store, guild).await.unwrap();
    assert_eq!(config.text, "Willkommen! Schön, dass du da bist.");
}

/// How many times `count` ran.
static RUNS: AtomicUsize = AtomicUsize::new(0);

/// Counts its runs; fails the first attempt so a retry is saved too.
#[rda::job(max_attempts = 3, backoff = fixed(secs(1)))]
async fn count(ctx: JobCtx, Job(_note): Job<String>) -> Result {
    RUNS.fetch_add(1, Ordering::SeqCst);
    if ctx.attempt() == 1 {
        return Err(Error::internal("first attempt fails"));
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn jobs_survive_reopening_the_store_and_then_run() {
    let dir = TempDir::new("jobs");
    let clock = clock();
    {
        let store = open(&dir, &clock);
        let jobs = Jobs::new(store).register(count);
        jobs.enqueue(count, "later".to_owned())
            .after(Duration::from_secs(60))
            .await
            .unwrap();
    }
    let store = open(&dir, &clock);
    let jobs = Jobs::new(store.clone()).register(count);
    let (stop, stopped) = oneshot::channel::<()>();
    let worker = tokio::spawn(jobs.worker(test_http()).run(async {
        let _ = stopped.await;
    }));
    // Not due yet: nothing runs.
    clock.sleep(Duration::from_secs(30)).await;
    assert_eq!(RUNS.load(Ordering::SeqCst), 0);
    // Due, fails once, and succeeds on the retry a second later.
    for _ in 0..10 {
        clock.sleep(Duration::from_secs(30)).await;
    }
    assert_eq!(RUNS.load(Ordering::SeqCst), 2);
    stop.send(()).unwrap();
    worker.await.unwrap();
    assert!(
        store.queues().next_due("rda:jobs").await.unwrap().is_none(),
        "the finished job is removed from the file"
    );
}

/// A REST client for jobs that never reach Discord.
fn test_http() -> rda::http::client::Http {
    rda::http::client::Http::new(rda::model::secret::Token::new("token").unwrap())
}
