//! Tests against a real Redis server. They run only when
//! `RDA_TEST_REDIS_URL` is set (for example `redis://127.0.0.1:6379/15`)
//! and pass trivially otherwise. Every test writes under its own prefix and
//! deletes its keys at the end.

// The tests compare the server's clock with the local one and need unique
// key prefixes across runs: they read the system time directly.
#![allow(clippy::disallowed_methods)]

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use rda_base::time::{Boot, Clock, ClockEpoch, ClockJumps, Mono, Sleep, Wall, secs};
use rda_redis::RedisStore;
use rda_rt::test::TestClock;
use rda_store::queue::{NewJob, QueueStore};
use rda_store::{Expect, Kv, LeaseStore, conformance};

/// A clock whose wall time stands still unless moved, so store times in
/// the conformance suite are exact while the runtime keeps real time for
/// the connection's own timeouts.
struct Frozen {
    inner: TestClock,
    wall: AtomicI64,
}

impl Frozen {
    fn advance(&self, by: Duration) {
        let by = i64::try_from(by.as_millis()).unwrap();
        self.wall.fetch_add(by, Ordering::SeqCst);
    }
}

impl Clock for Frozen {
    fn mono(&self) -> Mono {
        self.inner.mono()
    }
    fn wall(&self) -> Wall {
        Wall::from_unix_millis(self.wall.load(Ordering::SeqCst))
    }
    fn boot(&self) -> Boot {
        self.inner.boot()
    }
    fn sleep_until(&self, deadline: Mono) -> Sleep {
        self.inner.sleep_until(deadline)
    }
    fn epoch(&self) -> ClockEpoch {
        self.inner.epoch()
    }
    fn subscribe_jumps(&self) -> ClockJumps {
        self.inner.subscribe_jumps()
    }
}

fn url() -> Option<String> {
    std::env::var("RDA_TEST_REDIS_URL").ok()
}

/// A unique prefix per test and run.
fn prefix(test: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("rda-test:{test}:{nanos}:")
}

async fn cleanup(url: &str, prefix: &str) {
    let client = redis::Client::open(url).unwrap();
    let mut connection = client.get_multiplexed_async_connection().await.unwrap();
    let keys: Vec<String> = redis::cmd("KEYS")
        .arg(format!("{prefix}*"))
        .query_async(&mut connection)
        .await
        .unwrap();
    if !keys.is_empty() {
        let _: () = redis::cmd("DEL")
            .arg(keys)
            .query_async(&mut connection)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn passes_the_conformance_suite() {
    let Some(url) = url() else { return };
    let prefix = prefix("conformance");
    let clock = Arc::new(Frozen {
        inner: TestClock::new(Wall::from_unix_millis(0)),
        wall: AtomicI64::new(1_700_000_000_000),
    });
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .clock(clock.clone())
        .connect()
        .await
        .unwrap();
    conformance::all(&store, |by| {
        clock.advance(by);
        std::future::ready(())
    })
    .await;
    cleanup(&url, &prefix).await;
}

#[tokio::test]
async fn uses_the_server_time() {
    let Some(url) = url() else { return };
    let prefix = prefix("server-time");
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    let now = Kv::now(&store).await.unwrap();
    let local = Wall::from_unix_millis(
        i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap(),
    );
    assert!(
        now.as_unix_millis().abs_diff(local.as_unix_millis()) < 60_000,
        "the server clock is far off: {now:?} vs {local:?}"
    );

    store
        .put("k", b"v".to_vec(), Some(secs(60)), Expect::Absent)
        .await
        .unwrap();
    let entry = store.get("k").await.unwrap().unwrap();
    let expires = entry.expires_at.unwrap();
    assert!(expires >= now.saturating_add(secs(60)));

    let lease = LeaseStore::acquire(&store, "l", "a", secs(15))
        .await
        .unwrap()
        .unwrap();
    assert!(lease.expires_at > now);
    LeaseStore::release(&store, &lease).await.unwrap();

    let id = store.enqueue("q", NewJob::new(vec![1])).await.unwrap().id();
    let jobs = store.claim("q", "w", 10, secs(10)).await.unwrap();
    assert_eq!(jobs.iter().map(|j| j.id).collect::<Vec<_>>(), [id]);
    store.complete(&jobs[0]).await.unwrap();
    cleanup(&url, &prefix).await;
}

#[tokio::test]
async fn two_connections_share_leases() {
    let Some(url) = url() else { return };
    let prefix = prefix("shared");
    let connect = || RedisStore::builder(&url).prefix(&prefix).connect();
    let (one, two) = (connect().await.unwrap(), connect().await.unwrap());
    let lease = LeaseStore::acquire(&one, "leader", "one", secs(15))
        .await
        .unwrap();
    assert!(lease.is_some());
    let taken = LeaseStore::acquire(&two, "leader", "two", secs(15)).await;
    assert_eq!(taken.unwrap(), None);
    assert_eq!(two.current("leader").await.unwrap(), lease);
    cleanup(&url, &prefix).await;
}

#[tokio::test]
async fn an_unreachable_server_is_unavailable() {
    // Port 1 is never a Redis server.
    let error = RedisStore::connect("redis://127.0.0.1:1")
        .await
        .unwrap_err();
    assert_eq!(error.kind(), rda_store::StoreErrorKind::Unavailable);
}

#[test]
#[should_panic(expected = "must not contain")]
fn a_prefix_with_braces_is_rejected() {
    let _ = RedisStore::builder("redis://127.0.0.1").prefix("a{b}:");
}

#[tokio::test]
async fn identify_permits_are_paced_per_bucket() {
    use rda_redis::RedisIdentifyQueue;
    use rda_store::identify::IdentifyQueue;

    let Some(url) = url() else { return };
    let prefix = prefix("identify");
    let connect = || RedisStore::builder(&url).prefix(&prefix).connect();
    let clock: Arc<dyn Clock> = Arc::new(TestClock::new(Wall::from_unix_millis(0)));
    // Two processes, two buckets.
    let one = RedisIdentifyQueue::new(connect().await.unwrap(), clock.clone(), 2);
    let two = RedisIdentifyQueue::new(connect().await.unwrap(), clock.clone(), 2);
    let start = tokio::time::Instant::now();
    // Shards 0 and 1 are in different buckets: both go at once.
    one.acquire(0).await.unwrap();
    two.acquire(1).await.unwrap();
    assert!(start.elapsed() < Duration::from_secs(2));
    // Shard 2 shares bucket 0 with shard 0, from the other process.
    two.acquire(2).await.unwrap();
    let waited = start.elapsed();
    assert!(
        waited >= Duration::from_millis(4500) && waited < Duration::from_secs(8),
        "a bucket opens once per five seconds: {waited:?}"
    );
    cleanup(&url, &prefix).await;
}

#[cfg(feature = "ratelimit")]
#[tokio::test]
async fn shared_counters_add_up_over_a_sliding_window() {
    use rda_http::ratelimit::SharedCounters;
    use rda_redis::RedisSharedCounters;

    let Some(url) = url() else { return };
    let prefix = prefix("counters");
    let clock = Arc::new(Frozen {
        inner: TestClock::new(Wall::from_unix_millis(0)),
        // At the start of a ten-second slot.
        wall: AtomicI64::new(1_700_000_000_000),
    });
    let connect = || {
        RedisStore::builder(&url)
            .prefix(&prefix)
            .clock(clock.clone())
            .connect()
    };
    // Two processes behind one address, one behind another.
    let one = RedisSharedCounters::new(connect().await.unwrap(), "egress-a");
    let two = RedisSharedCounters::new(connect().await.unwrap(), "egress-a");
    let other = RedisSharedCounters::new(connect().await.unwrap(), "egress-b");
    assert_eq!(one.add_invalid(0).await.unwrap(), 0, "an empty window");
    assert_eq!(one.add_invalid(3).await.unwrap(), 3);
    clock.advance(Duration::from_secs(300));
    assert_eq!(two.add_invalid(2).await.unwrap(), 5, "both processes count");
    assert_eq!(one.add_invalid(0).await.unwrap(), 5, "zero only reads");
    assert_eq!(other.add_invalid(1).await.unwrap(), 1, "names are separate");
    clock.advance(Duration::from_secs(289));
    assert_eq!(one.add_invalid(0).await.unwrap(), 5, "589 s: still counted");
    clock.advance(Duration::from_secs(11));
    assert_eq!(
        one.add_invalid(0).await.unwrap(),
        2,
        "600 s: the first left"
    );
    clock.advance(Duration::from_secs(300));
    assert_eq!(two.add_invalid(0).await.unwrap(), 0);
    cleanup(&url, &prefix).await;
}

#[cfg(feature = "ratelimit")]
#[tokio::test]
async fn shared_counter_errors_do_not_show_the_password() {
    use rda_http::ratelimit::SharedCounters;
    use rda_redis::RedisSharedCounters;

    let Some(url) = url() else { return };
    let prefix = prefix("counter-errors");
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    // A counter that cannot be read as numbers: the script fails.
    let counters = RedisSharedCounters::new(store, "broken");
    let client = redis::Client::open(url.as_str()).unwrap();
    let mut connection = client.get_multiplexed_async_connection().await.unwrap();
    let _: () = redis::cmd("SET")
        .arg(counters.key())
        .arg("not a hash")
        .query_async(&mut connection)
        .await
        .unwrap();
    let error = counters.add_invalid(1).await.unwrap_err().to_string();
    assert!(error.contains("local count"), "{error}");
    assert!(!error.contains(&url), "{error}");
    cleanup(&url, &prefix).await;

    // An unreachable server with a password in its URL.
    let error = RedisStore::connect("redis://user:hunter2@127.0.0.1:1/0")
        .await
        .unwrap_err()
        .to_string();
    assert!(!error.contains("hunter2"), "{error}");
}

/// A `rediss://` URL uses TLS: against a server that closes the connection
/// the handshake fails with an error instead of a panic, which also shows
/// the crypto provider is selected.
#[cfg(feature = "tls")]
#[tokio::test]
async fn rediss_urls_connect_with_tls() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let closing = tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            drop(socket);
        }
    });
    let error = RedisStore::connect(&format!("rediss://:hunter2@127.0.0.1:{port}"))
        .await
        .unwrap_err();
    assert_eq!(error.kind(), rda_store::StoreErrorKind::Unavailable);
    assert!(!error.to_string().contains("hunter2"), "{error}");
    closing.abort();
}

/// Waits for `listener` up to `limit`; whether it was signalled.
async fn signalled(listener: &mut rda_store::queue::QueueListener, limit: Duration) -> bool {
    tokio::time::timeout(limit, listener.notified())
        .await
        .is_ok()
}

#[tokio::test]
async fn workers_hear_of_jobs_from_other_processes() {
    let Some(url) = url() else { return };
    let prefix = prefix("signals");
    let connect = || RedisStore::builder(&url).prefix(&prefix).connect();
    let (worker, other) = (connect().await.unwrap(), connect().await.unwrap());
    let mut listener = worker.listen("mail").unwrap();
    // Woken once when the connection subscribes, for jobs it may have
    // missed.
    assert!(signalled(&mut listener, secs(10)).await);

    other.enqueue("mail", NewJob::new(vec![1])).await.unwrap();
    assert!(signalled(&mut listener, secs(5)).await);
    // Another queue's jobs do not wake this listener, nor does a job that
    // already exists.
    other.enqueue("other", NewJob::new(vec![2])).await.unwrap();
    let unique = || NewJob::new(vec![3]).unique("k");
    other.enqueue("mail", unique()).await.unwrap();
    assert!(signalled(&mut listener, secs(5)).await);
    other.enqueue("mail", unique()).await.unwrap();
    assert!(!signalled(&mut listener, Duration::from_millis(500)).await);

    // The subscribing connection is lost: it reconnects and wakes the
    // listener once, then signals as before.
    let client = redis::Client::open(url.as_str()).unwrap();
    let mut connection = client.get_multiplexed_async_connection().await.unwrap();
    let _: i64 = redis::cmd("CLIENT")
        .arg("KILL")
        .arg("TYPE")
        .arg("pubsub")
        .query_async(&mut connection)
        .await
        .unwrap();
    assert!(
        signalled(&mut listener, secs(10)).await,
        "woken after reconnecting"
    );
    other.enqueue("mail", NewJob::new(vec![4])).await.unwrap();
    assert!(signalled(&mut listener, secs(5)).await);

    drop((listener, worker, other));
    cleanup(&url, &prefix).await;
}
