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
use rda_store::queue::{JobState, NewJob, QueueStore, Retry};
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

mod common;

use common::url;

/// A unique prefix per test and run.
fn prefix(test: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("rda-test:{test}:{nanos}:")
}

async fn cleanup(url: &str, prefix: &str) {
    crate::common::delete_prefix(url, prefix).await;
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
    conformance::dead_checkpoints(&store).await;
    cleanup(&url, &prefix).await;
}

/// One way a job record can be damaged: a field written with a value
/// the store cannot read, or the field deleted (`None`).
enum Damage {
    Field(&'static str, Option<&'static [u8]>),
    /// An entry of the job's error list that is not `attempt|time|text`.
    Error(&'static [u8]),
}

#[tokio::test]
async fn unreadable_job_records_are_quarantined() {
    let Some(url) = url() else { return };
    let damages = [
        Damage::Field("a", Some(b"x")),
        Damage::Field("a", Some(b"-1")),
        Damage::Field("p", Some(b"7")),
        Damage::Field("r", Some(b"1.5e+20")),
        Damage::Field("c", Some(b"")),
        Damage::Field("l", Some(b"99999999999999999999")),
        Damage::Field("u", Some(b"\xff\xfe")),
        Damage::Field("d", None),
        Damage::Error(b"garbage"),
    ];
    for damage in damages {
        let prefix = prefix("corrupt");
        let store = RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        let connection = crate::common::raw(&url).await;
        conformance::corrupt_records(&store, |queue, id| {
            let base = format!("{prefix}{{q:{queue}}}");
            let mut connection = connection.clone();
            let command = match &damage {
                Damage::Field(field, Some(value)) => redis::cmd("HSET")
                    .arg(format!("{base}:job:{id}"))
                    .arg(*field)
                    .arg(*value)
                    .clone(),
                Damage::Field(field, None) => redis::cmd("HDEL")
                    .arg(format!("{base}:job:{id}"))
                    .arg(*field)
                    .clone(),
                Damage::Error(entry) => redis::cmd("RPUSH")
                    .arg(format!("{base}:err:{id}"))
                    .arg(*entry)
                    .clone(),
            };
            async move {
                let _: () = command.query_async(&mut connection).await.unwrap();
            }
        })
        .await;
        cleanup(&url, &prefix).await;
    }
}

#[tokio::test]
async fn jobs_without_a_readable_trace_context_still_run() {
    let Some(url) = url() else { return };
    let prefix = prefix("trace");
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    let mut connection = crate::common::raw(&url).await;
    let base = format!("{prefix}{{q:q}}");
    let trace = rda_base::trace::TraceContext::from_traceparent(
        "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
    );
    // A record as an older version wrote it has no `t` field; a damaged
    // one only loses the link.
    for damaged in [false, true] {
        let id = store
            .enqueue("q", NewJob::new(vec![1]).trace(trace))
            .await
            .unwrap()
            .id();
        let key = format!("{base}:job:{id}");
        let command = if damaged {
            redis::cmd("HSET").arg(key).arg("t").arg("garbage").clone()
        } else {
            redis::cmd("HDEL").arg(key).arg("t").clone()
        };
        let _: () = command.query_async(&mut connection).await.unwrap();
        let claimed = store.claim("q", "w", 1, secs(10)).await.unwrap();
        assert_eq!(claimed.len(), 1, "the job is not quarantined");
        assert_eq!(claimed[0].trace, None);
        store.complete(&claimed[0]).await.unwrap();
    }
    cleanup(&url, &prefix).await;
}

#[tokio::test]
async fn unreadable_records_are_kept_aside_and_dead_ones_skipped() {
    let Some(url) = url() else { return };
    let prefix = prefix("corrupt-dead");
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    let mut connection = crate::common::raw(&url).await;
    let base = format!("{prefix}{{q:q}}");
    let damage = |key: String| redis::cmd("HSET").arg(key).arg("a").arg("x").clone();

    // Text beyond ASCII is readable.
    let job = NewJob::new(vec![0]).unique("Über");
    let id = store.enqueue("q", job).await.unwrap().id();
    let claimed = store.claim("q", "Größe", 1, secs(10)).await.unwrap();
    store
        .fail(
            &claimed[0],
            Retry::at(Wall::from_unix_millis(0)),
            "Fehler: ü",
        )
        .await
        .unwrap();
    let claimed = store.claim("q", "Größe", 1, secs(10)).await.unwrap();
    let listed = store.list("q", 10).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].unique_key.as_deref(), Some("Über"));
    assert_eq!(listed[0].errors[0].message.as_ref(), "Fehler: ü");
    assert!(matches!(&listed[0].state, JobState::Claimed { worker, .. } if &**worker == "Größe"));
    assert_eq!(claimed[0].id, id);
    store.complete(&claimed[0]).await.unwrap();

    // A claim that meets an unreadable job moves it to the quarantine set.
    let bad = store.enqueue("q", NewJob::new(vec![1])).await.unwrap().id();
    let _: () = damage(format!("{base}:job:{bad}"))
        .query_async(&mut connection)
        .await
        .unwrap();
    assert!(
        store
            .claim("q", "w", 10, secs(10))
            .await
            .unwrap()
            .is_empty()
    );
    let quarantined: Vec<String> = redis::cmd("ZRANGE")
        .arg(format!("{base}:quarantine"))
        .arg(0)
        .arg(-1)
        .query_async(&mut connection)
        .await
        .unwrap();
    assert_eq!(quarantined, [format!("{:020}", bad.0)]);
    assert_eq!(
        store
            .stats("q", Kv::now(&store).await.unwrap())
            .await
            .unwrap()
            .scheduled,
        0
    );
    assert!(store.remove("q", bad).await.unwrap());

    // An unreadable dead job is left out of the dead set's listing, cannot
    // be retried, and can be deleted.
    let mut ids = Vec::new();
    for n in 0..2u8 {
        ids.push(store.enqueue("q", NewJob::new(vec![n])).await.unwrap().id());
    }
    for job in store.claim("q", "w", 2, secs(10)).await.unwrap() {
        store.bury(&job, "gave_up", None).await.unwrap();
    }
    let _: () = damage(format!("{base}:dead:{}", ids[0]))
        .query_async(&mut connection)
        .await
        .unwrap();
    let dead = store.dead_after("q", None, 1).await.unwrap();
    assert_eq!(dead.iter().map(|job| job.id).collect::<Vec<_>>(), [ids[1]]);
    let now = Kv::now(&store).await.unwrap();
    assert_eq!(store.stats("q", now).await.unwrap().dead, 1);
    let error = store.retry_dead("q", ids[0], now).await.unwrap_err();
    assert_eq!(error.kind(), rda_store::StoreErrorKind::Corrupt);
    let error = store.forget_dead_checkpoint("q", ids[0]).await.unwrap_err();
    assert_eq!(error.kind(), rda_store::StoreErrorKind::Corrupt);
    assert!(store.delete_dead("q", ids[0]).await.unwrap());
    cleanup(&url, &prefix).await;
}

#[tokio::test]
async fn stats_count_queues_longer_than_one_page() {
    let Some(url) = url() else { return };
    let prefix = prefix("stats-pages");
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    // More jobs than one counting script looks at, and dead jobs too.
    for n in 0..1003u16 {
        let payload = n.to_le_bytes().to_vec();
        store.enqueue("q", NewJob::new(payload)).await.unwrap();
    }
    for job in store.claim("q", "w", 3, secs(10)).await.unwrap() {
        store.bury(&job, "gave_up", None).await.unwrap();
    }
    let stats = store
        .stats("q", Kv::now(&store).await.unwrap())
        .await
        .unwrap();
    assert_eq!((stats.due, stats.running, stats.dead), (1000, 0, 3));
    cleanup(&url, &prefix).await;
}

#[tokio::test]
async fn a_ttl_of_any_length_reads_back() {
    let Some(url) = url() else { return };
    let prefix = prefix("long-ttl");
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    store
        .put(
            "k",
            b"v".to_vec(),
            Some(std::time::Duration::MAX),
            Expect::Any,
        )
        .await
        .unwrap();
    let entry = store.get("k").await.unwrap().unwrap();
    assert_eq!(entry.value, b"v");
    let lease = LeaseStore::acquire(&store, "l", "a", std::time::Duration::MAX)
        .await
        .unwrap()
        .unwrap();
    LeaseStore::release(&store, &lease).await.unwrap();
    cleanup(&url, &prefix).await;
}

#[tokio::test]
async fn purging_a_long_dead_set_deletes_every_job() {
    let Some(url) = url() else { return };
    let prefix = prefix("purge");
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    for _ in 0..2500 {
        store.enqueue("q", NewJob::new(vec![1])).await.unwrap();
    }
    loop {
        let jobs = store.claim("q", "w", 500, secs(10)).await.unwrap();
        if jobs.is_empty() {
            break;
        }
        for job in jobs {
            store.bury(&job, "gave_up", None).await.unwrap();
        }
    }
    let later = Kv::now(&store).await.unwrap().saturating_add(secs(1));
    assert_eq!(store.purge_dead("q", later).await.unwrap(), 2500);
    let stats = store.stats("q", later).await.unwrap();
    assert_eq!(stats.dead, 0);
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

/// A plain connection of the test's own.
async fn raw(url: &str) -> crate::common::Raw {
    crate::common::raw(url).await
}

/// The `version` and `writer` fields of the prefix's format record.
async fn format_record(url: &str, prefix: &str) -> (Option<String>, Option<String>) {
    redis::cmd("HMGET")
        .arg(format!("{prefix}format"))
        .arg("version")
        .arg("writer")
        .query_async(&mut raw(url).await)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_new_prefix_gets_the_current_format_version() {
    let Some(url) = url() else { return };
    let prefix = prefix("format_new");
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    let (version, writer) = format_record(&url, &prefix).await;
    assert_eq!(version.as_deref(), Some("1"));
    assert_eq!(writer.as_deref(), Some(env!("CARGO_PKG_VERSION")));
    // Opening it again reads the record and leaves it as it is.
    drop(store);
    RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    assert_eq!(format_record(&url, &prefix).await.0.as_deref(), Some("1"));
    cleanup(&url, &prefix).await;
}

#[tokio::test]
async fn data_without_a_format_record_is_kept_and_gets_one() {
    let Some(url) = url() else { return };
    let prefix = prefix("format_old");
    let connect = || RedisStore::builder(&url).prefix(&prefix).connect();
    let store = connect().await.unwrap();
    store
        .put("guild:1", b"settings".to_vec(), None, Expect::Any)
        .await
        .unwrap();
    // Data written before the format record existed.
    let _: () = redis::cmd("DEL")
        .arg(format!("{prefix}format"))
        .query_async(&mut raw(&url).await)
        .await
        .unwrap();
    drop(store);
    let store = connect().await.unwrap();
    assert_eq!(format_record(&url, &prefix).await.0.as_deref(), Some("1"));
    let entry = store.get("guild:1").await.unwrap().unwrap();
    assert_eq!(entry.value, b"settings");
    cleanup(&url, &prefix).await;
}

#[tokio::test]
async fn a_newer_format_is_refused() {
    let Some(url) = url() else { return };
    let prefix = prefix("format_newer");
    let _: () = redis::cmd("HSET")
        .arg(format!("{prefix}format"))
        .arg("version")
        .arg(2)
        .arg("writer")
        .arg("9.9.0")
        .query_async(&mut raw(&url).await)
        .await
        .unwrap();
    let error = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap_err();
    assert_eq!(error.kind(), rda_store::StoreErrorKind::Corrupt);
    let message = error.to_string();
    assert!(message.contains("format version 2"), "{message}");
    assert!(message.contains("written by rda-redis 9.9.0"), "{message}");
    assert!(message.contains("Upgrade"), "{message}");
    // The record is left for the release that wrote it.
    assert_eq!(format_record(&url, &prefix).await.0.as_deref(), Some("2"));
    cleanup(&url, &prefix).await;
}

#[tokio::test]
async fn a_foreign_format_key_is_refused() {
    let Some(url) = url() else { return };
    let prefix = prefix("format_foreign");
    let _: () = redis::cmd("SET")
        .arg(format!("{prefix}format"))
        .arg("json")
        .query_async(&mut raw(&url).await)
        .await
        .unwrap();
    let error = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap_err();
    assert_eq!(error.kind(), rda_store::StoreErrorKind::Corrupt);
    assert!(error.to_string().contains("another prefix"), "{error}");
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
    use rda_store::identify::{IdentifyQueue, IdentifyRequest};

    let Some(url) = url() else { return };
    let prefix = prefix("identify");
    let connect = || RedisStore::builder(&url).prefix(&prefix).connect();
    // Two processes, two buckets.
    let one = RedisIdentifyQueue::new(connect().await.unwrap());
    let two = RedisIdentifyQueue::new(connect().await.unwrap());
    let start = tokio::time::Instant::now();
    // Shards 0 and 1 are in different buckets: both go at once.
    one.acquire(IdentifyRequest::new(0, 2)).await.unwrap();
    two.acquire(IdentifyRequest::new(1, 2)).await.unwrap();
    assert!(start.elapsed() < Duration::from_secs(2));
    // Shard 2 shares bucket 0 with shard 0, from the other process.
    two.acquire(IdentifyRequest::new(2, 2)).await.unwrap();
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
    let mut connection = crate::common::raw(&url).await;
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
#[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
#[tokio::test]
async fn rediss_urls_connect_with_tls() {
    // Built with both TLS backends, one has to be chosen first.
    let _ = rda_rt::tls::TlsBackend::install_default();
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
    let mut connection = crate::common::raw(&url).await;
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

#[cfg(feature = "ratelimit")]
mod shared_rate_limits {
    //! `RedisRateLimits`: two "processes" (two connections with one prefix)
    //! share buckets and the global limit. The store clock stands still
    //! unless moved, so every wait is exact.

    use super::*;
    use rda_http::ratelimit::{RateLimitHeaders, TooMany, TooManyKind};
    use rda_http::route::{Major, Method, RouteKey, RouteKind};
    use rda_redis::{RedisRateLimits, SharedGrant};

    const MESSAGES: RouteKey = RouteKey::new(
        Method::Post,
        "/channels/{channel_id}/messages",
        Major::Channel(1),
    );

    fn headers(bucket: &str, limit: u32, remaining: u32, reset_after_ms: u64) -> RateLimitHeaders {
        let pairs = [
            ("x-ratelimit-bucket", bucket.to_owned()),
            ("x-ratelimit-limit", limit.to_string()),
            ("x-ratelimit-remaining", remaining.to_string()),
            (
                "x-ratelimit-reset-after",
                format!("{:.3}", reset_after_ms as f64 / 1000.0),
            ),
        ];
        RateLimitHeaders::parse(|name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.as_str())
        })
        .unwrap()
    }

    struct Setup {
        url: String,
        prefix: String,
        clock: Arc<Frozen>,
        one: RedisRateLimits,
        two: RedisRateLimits,
    }

    async fn setup(test: &str, global: u32) -> Option<Setup> {
        let url = url()?;
        let prefix = prefix(test);
        let clock = Arc::new(Frozen {
            inner: TestClock::new(Wall::from_unix_millis(0)),
            wall: AtomicI64::new(1_700_000_000_000),
        });
        let connect = || async {
            let store = RedisStore::builder(&url)
                .prefix(&prefix)
                .clock(clock.clone())
                .connect()
                .await
                .unwrap();
            RedisRateLimits::new(store, "bot", global)
        };
        let (one, two) = (connect().await, connect().await);
        Some(Setup {
            url,
            prefix,
            clock,
            one,
            two,
        })
    }

    async fn go(limits: &RedisRateLimits, key: RouteKey) -> SharedGrant {
        limits.acquire(key, RouteKind::Standard).await.unwrap()
    }

    #[tokio::test]
    async fn a_route_is_learned_by_one_request_and_its_bucket_shared() {
        let Some(s) = setup("rl-bucket", 50).await else {
            return;
        };
        assert_eq!(go(&s.one, MESSAGES).await, SharedGrant::Go);
        // The other process waits for the first response.
        let SharedGrant::Wait(wait) = go(&s.two, MESSAGES).await else {
            panic!("a second request on an unknown route must wait");
        };
        assert!(wait <= Duration::from_millis(25), "{wait:?}");
        s.one
            .complete(
                MESSAGES,
                RouteKind::Standard,
                Some(&headers("abc", 5, 4, 2000)),
                None,
            )
            .await
            .unwrap();
        // Four left in the window, taken by both processes together.
        let mut granted = 0;
        for limits in [&s.two, &s.one, &s.two, &s.one] {
            if go(limits, MESSAGES).await == SharedGrant::Go {
                granted += 1;
            }
        }
        assert_eq!(granted, 4);
        assert_eq!(
            go(&s.two, MESSAGES).await,
            SharedGrant::Wait(Duration::from_millis(2000))
        );
        // Another channel is another bucket of the same hash.
        let other = RouteKey::new(MESSAGES.method, MESSAGES.template, Major::Channel(2));
        assert_eq!(go(&s.one, other).await, SharedGrant::Go);
        s.clock.advance(Duration::from_millis(2000));
        assert_eq!(go(&s.one, MESSAGES).await, SharedGrant::Go, "refilled");
        cleanup(&s.url, &s.prefix).await;
    }

    #[tokio::test]
    async fn concurrent_requests_never_take_more_than_the_bucket_holds() {
        let Some(s) = setup("rl-race", 1000).await else {
            return;
        };
        assert_eq!(go(&s.one, MESSAGES).await, SharedGrant::Go);
        s.one
            .complete(
                MESSAGES,
                RouteKind::Standard,
                Some(&headers("abc", 10, 7, 5000)),
                None,
            )
            .await
            .unwrap();
        let (one, two) = (Arc::new(s.one), Arc::new(s.two));
        let mut tasks = Vec::new();
        for index in 0..40 {
            let limits = if index % 2 == 0 {
                one.clone()
            } else {
                two.clone()
            };
            tasks.push(tokio::spawn(async move { go(&limits, MESSAGES).await }));
        }
        let mut granted = 0;
        for task in tasks {
            if task.await.unwrap() == SharedGrant::Go {
                granted += 1;
            }
        }
        assert_eq!(granted, 7, "exactly the remaining requests went");
        cleanup(&s.url, &s.prefix).await;
    }

    #[tokio::test]
    async fn the_global_limit_and_its_429s_are_shared() {
        let Some(s) = setup("rl-global", 3).await else {
            return;
        };
        let me = RouteKey::new(Method::Get, "/users/@me", Major::None);
        assert_eq!(go(&s.one, me).await, SharedGrant::Go);
        s.one
            .complete(
                me,
                RouteKind::Standard,
                Some(&headers("me", 100, 99, 1000)),
                None,
            )
            .await
            .unwrap();
        assert_eq!(go(&s.two, me).await, SharedGrant::Go);
        assert_eq!(go(&s.one, me).await, SharedGrant::Go);
        assert_eq!(
            go(&s.two, me).await,
            SharedGrant::Wait(Duration::from_secs(1)),
            "three per second across both"
        );
        // Interactions are not limited here at all.
        let callback = RouteKey::new(
            Method::Post,
            "/interactions/{interaction_id}/{interaction_token}/callback",
            Major::None,
        );
        assert_eq!(
            s.two
                .acquire(callback, RouteKind::Interaction)
                .await
                .unwrap(),
            SharedGrant::Go
        );
        s.clock.advance(Duration::from_secs(1));
        // A global 429 seen by one closes the limit for the other.
        let global = TooMany::new(TooManyKind::Global, Duration::from_secs(3));
        s.one
            .complete(me, RouteKind::Standard, None, Some(global))
            .await
            .unwrap();
        assert_eq!(
            go(&s.two, me).await,
            SharedGrant::Wait(Duration::from_secs(3))
        );
        s.clock.advance(Duration::from_secs(3));
        assert_eq!(go(&s.two, me).await, SharedGrant::Go);
        cleanup(&s.url, &s.prefix).await;
    }

    #[tokio::test]
    async fn a_bucket_429_closes_the_bucket_for_every_process() {
        let Some(s) = setup("rl-429", 50).await else {
            return;
        };
        assert_eq!(go(&s.one, MESSAGES).await, SharedGrant::Go);
        s.one
            .complete(
                MESSAGES,
                RouteKind::Standard,
                Some(&headers("abc", 5, 4, 1000)),
                None,
            )
            .await
            .unwrap();
        assert_eq!(go(&s.two, MESSAGES).await, SharedGrant::Go);
        let bucket = TooMany::new(TooManyKind::Bucket, Duration::from_secs(4));
        s.two
            .complete(
                MESSAGES,
                RouteKind::Standard,
                Some(&headers("abc", 5, 0, 1000)),
                Some(bucket),
            )
            .await
            .unwrap();
        assert_eq!(
            go(&s.one, MESSAGES).await,
            SharedGrant::Wait(Duration::from_secs(4))
        );
        // A response without headers (a network error) only ends learning.
        let other = RouteKey::new(Method::Get, "/guilds/{guild_id}", Major::Guild(7));
        assert_eq!(go(&s.one, other).await, SharedGrant::Go);
        s.one
            .complete(other, RouteKind::Standard, None, None)
            .await
            .unwrap();
        assert_eq!(go(&s.two, other).await, SharedGrant::Go, "learning again");
        cleanup(&s.url, &s.prefix).await;
    }
}

#[cfg(feature = "projection")]
mod projection {
    //! `RedisCacheProjection`: written from gateway events, read back as
    //! model types, ordered by position, bounded and self-cleaning.

    use super::*;
    use rda_cache::{EventPosition, ExternalStore};
    use rda_model::gateway::{DispatchEvent, EventKind};
    use rda_model::id::{ChannelId, GuildId, RoleId, UserId};
    use rda_model::timestamp::Timestamp;
    use rda_redis::RedisCacheProjection;

    const FIXTURE: &str = include_str!("../../rda-model/tests/fixtures/guild_create.json");
    const GUILD: u64 = 197_038_439_483_310_086;
    const TEXT: u64 = 41_771_983_423_143_937;
    const VOICE: u64 = 41_771_983_423_143_938;
    const THREAD: u64 = 41_771_983_423_143_939;
    const MEMBER: u64 = 80_351_110_224_678_912;

    fn event(kind: EventKind, json: &str) -> DispatchEvent {
        DispatchEvent::from_json(kind, &mut json.as_bytes().to_vec()).unwrap()
    }

    /// The fixture's `GUILD_CREATE` with the @everyone role.
    fn guild_create() -> DispatchEvent {
        let everyone = format!(
            r#"{{"id":"{GUILD}","name":"@everyone","color":0,"colors":{{"primary_color":0,"secondary_color":null,"tertiary_color":null}},"hoist":false,"position":0,"permissions":"3072","managed":false,"mentionable":false,"flags":0}}"#
        );
        let json = FIXTURE.replacen(
            "\n  \"roles\": [],",
            &format!("\n  \"roles\": [{everyone}],"),
            1,
        );
        assert_ne!(json, FIXTURE, "the fixture's roles line moved");
        event(EventKind::GuildCreate, &json)
    }

    fn at(seq: u64) -> EventPosition {
        EventPosition::new(1_700_000_000_000, seq)
    }

    fn guild() -> GuildId {
        GuildId::new(GUILD).unwrap()
    }

    fn channel(id: u64) -> ChannelId {
        ChannelId::new(id).unwrap()
    }

    fn user_json(id: u64) -> String {
        format!(
            r#"{{"id":"{id}","username":"u{id}","discriminator":"0","global_name":null,"avatar":null}}"#
        )
    }

    fn member_add(user: u64) -> DispatchEvent {
        event(
            EventKind::GuildMemberAdd,
            &format!(
                r#"{{"guild_id":"{GUILD}","roles":[],"user":{},"nick":null,"avatar":null,"premium_since":null,"joined_at":"2026-01-02T03:04:05.678+00:00","pending":false,"deaf":false,"mute":false,"flags":0}}"#,
                user_json(user)
            ),
        )
    }

    fn text_channel(id: u64) -> String {
        format!(
            r#"{{"id":"{id}","guild_id":"{GUILD}","name":"c{id}","type":0,"position":1,"permission_overwrites":[],"flags":0}}"#
        )
    }

    async fn apply(projection: &RedisCacheProjection, events: &[(DispatchEvent, EventPosition)]) {
        let events: Vec<_> = events.iter().map(|(event, at)| (event, *at)).collect();
        projection.apply(&events).await.unwrap();
    }

    #[tokio::test]
    async fn guilds_channels_roles_and_members_are_projected_in_order() {
        let Some(url) = url() else { return };
        let prefix = prefix("projection");
        let store = RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        let projection = RedisCacheProjection::new(store.clone())
            .members_per_guild(2)
            .ttl(Duration::MAX);
        apply(&projection, &[(guild_create(), at(1))]).await;
        // A reader in another process, through the trait.
        let reader: Box<dyn ExternalStore> = Box::new(RedisCacheProjection::new(store.clone()));
        let projected = reader.guild(guild()).await.unwrap().unwrap();
        assert_eq!(projected.id, guild());
        assert!(
            !projected.roles.is_empty(),
            "roles come from their own hash"
        );
        let text = reader.channel(channel(TEXT)).await.unwrap().unwrap();
        assert_eq!((text.name.as_ref(), text.guild_id), ("general", guild()));
        assert!(
            reader.channel(channel(THREAD)).await.unwrap().is_none(),
            "no threads"
        );
        let member = reader
            .member(guild(), UserId::new(MEMBER).unwrap())
            .await
            .unwrap();
        assert!(member.is_some());
        assert_eq!(projection.position(guild()).await.unwrap(), Some(at(1)));

        let role = r#"{"id":"5","name":"mods","color":0,"colors":{"primary_color":0,"secondary_color":null,"tertiary_color":null},"hoist":false,"position":1,"permissions":"8","managed":false,"mentionable":false,"flags":0}"#;
        apply(
            &projection,
            &[
                (event(EventKind::ChannelDelete, &text_channel(TEXT)), at(2)),
                (
                    event(
                        EventKind::GuildRoleCreate,
                        &format!(r#"{{"guild_id":"{GUILD}","role":{role}}}"#),
                    ),
                    at(3),
                ),
                // Older than the guild's position: ignored.
                (event(EventKind::ChannelCreate, &text_channel(77)), at(2)),
                // Over the member limit of two: skipped.
                (member_add(6), at(4)),
                (member_add(7), at(5)),
            ],
        )
        .await;
        assert!(reader.channel(channel(TEXT)).await.unwrap().is_none());
        assert!(
            reader.channel(channel(77)).await.unwrap().is_none(),
            "older event"
        );
        let role = RoleId::new(5).unwrap();
        assert!(reader.role(guild(), role).await.unwrap().is_some());
        let roles = reader.guild(guild()).await.unwrap().unwrap().roles;
        assert!(roles.iter().any(|kept| kept.id == role));
        let kept = |id| reader.member(guild(), UserId::new(id).unwrap());
        assert!(kept(6).await.unwrap().is_some());
        assert!(kept(7).await.unwrap().is_none(), "the limit is two members");

        // An update without `joined_at` keeps the stored one.
        let update = format!(
            r#"{{"guild_id":"{GUILD}","roles":["5"],"user":{},"nick":"n","avatar":null,"premium_since":null,"pending":false,"deaf":false,"mute":false,"flags":0}}"#,
            user_json(6)
        );
        apply(
            &projection,
            &[(event(EventKind::GuildMemberUpdate, &update), at(6))],
        )
        .await;
        let member = kept(6).await.unwrap().unwrap();
        assert_eq!(member.nick.as_deref(), Some("n"));
        assert_eq!(member.roles, [role]);
        assert!(member.joined_at.is_some(), "join time kept");

        // One that leaves out `deaf`, `mute`, `pending` and `flags` keeps
        // the stored ones.
        let deafened = update.replace(r#""deaf":false"#, r#""deaf":true"#);
        let deafened = deafened.replace(r#""flags":0"#, r#""flags":2"#);
        let renamed = format!(
            r#"{{"guild_id":"{GUILD}","roles":["5"],"user":{},"nick":"m","avatar":null}}"#,
            user_json(6)
        );
        for (json, seq) in [(&deafened, 7), (&renamed, 8)] {
            apply(
                &projection,
                &[(event(EventKind::GuildMemberUpdate, json), at(seq))],
            )
            .await;
        }
        let member = kept(6).await.unwrap().unwrap();
        assert_eq!(member.nick.as_deref(), Some("m"));
        assert!(member.deaf, "still deafened");
        assert_eq!(member.flags.bits(), 2, "flags kept");

        // The bot leaves: everything goes, the index too.
        let gone = format!(r#"{{"id":"{GUILD}"}}"#);
        apply(
            &projection,
            &[(event(EventKind::GuildDelete, &gone), at(9))],
        )
        .await;
        assert!(reader.guild(guild()).await.unwrap().is_none());
        assert!(reader.channel(channel(VOICE)).await.unwrap().is_none());
        let mut connection = crate::common::raw(&url).await;
        let indexed: i64 = redis::cmd("HLEN")
            .arg(format!("{prefix}proj:channels"))
            .query_async(&mut connection)
            .await
            .unwrap();
        assert_eq!(indexed, 0);
        cleanup(&url, &prefix).await;
    }

    fn thread_json(id: u64, parent: u64, archived: bool) -> String {
        format!(
            r#"{{"id":"{id}","guild_id":"{GUILD}","type":11,"name":"t{id}","parent_id":"{parent}","owner_id":"{MEMBER}","message_count":0,"member_count":1,"flags":0,"rate_limit_per_user":0,"last_message_id":null,"total_message_sent":0,"thread_metadata":{{"archived":{archived},"auto_archive_duration":1440,"archive_timestamp":"2026-01-02T03:04:05.678+00:00","locked":false}}}}"#
        )
    }

    fn thread_create(id: u64, parent: u64) -> DispatchEvent {
        // As sent when the bot is added to a thread: with its thread member.
        let thread = thread_json(id, parent, false);
        let member = format!(
            r#","member":{{"id":"{id}","user_id":"{MEMBER}","join_timestamp":"2026-01-02T03:04:05.678+00:00","flags":0}},"newly_created":true}}"#
        );
        let json = format!("{}{member}", &thread[..thread.len() - 1]);
        event(EventKind::ThreadCreate, &json)
    }

    fn thread_update(id: u64, parent: u64, archived: bool) -> DispatchEvent {
        event(EventKind::ThreadUpdate, &thread_json(id, parent, archived))
    }

    fn thread_list_sync(parents: Option<&[u64]>, threads: &[u64]) -> DispatchEvent {
        let parents = parents.map_or(String::new(), |parents| {
            let ids: Vec<String> = parents.iter().map(|id| format!(r#""{id}""#)).collect();
            format!(r#""channel_ids":[{}],"#, ids.join(","))
        });
        let threads: Vec<String> = threads
            .iter()
            .map(|id| thread_json(*id, TEXT, false))
            .collect();
        event(
            EventKind::ThreadListSync,
            &format!(
                r#"{{"guild_id":"{GUILD}",{parents}"threads":[{}],"members":[]}}"#,
                threads.join(",")
            ),
        )
    }

    async fn index_len(url: &str, key: &str) -> i64 {
        let mut connection = crate::common::raw(url).await;
        redis::cmd("HLEN")
            .arg(key)
            .query_async(&mut connection)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn pins_change_the_kept_channel_or_thread() {
        let Some(url) = url() else { return };
        let prefix = prefix("projection-pins");
        let store = RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        let projection = RedisCacheProjection::new(store);
        apply(&projection, &[(guild_create(), at(1))]).await;
        let name = projection
            .channel(channel(TEXT))
            .await
            .unwrap()
            .unwrap()
            .name;

        let pins = |id: u64, last: Option<&str>| {
            let last = last.map_or("null".to_owned(), |at| format!("\"{at}\""));
            let json = format!(
                r#"{{"guild_id":"{GUILD}","channel_id":"{id}","last_pin_timestamp":{last}}}"#
            );
            event(EventKind::ChannelPinsUpdate, &json)
        };
        const PINNED: &str = "2026-01-02T03:04:05.678+00:00";
        let events = [
            (pins(TEXT, Some(PINNED)), at(2)),
            (pins(THREAD, Some(PINNED)), at(3)),
            // A channel the projection does not have stays unknown.
            (pins(77, Some(PINNED)), at(4)),
        ];
        apply(&projection, &events).await;
        let pinned = Some(PINNED.parse::<Timestamp>().unwrap());
        let text = projection.channel(channel(TEXT)).await.unwrap().unwrap();
        assert_eq!((text.last_pin_timestamp, text.name), (pinned, name));
        let thread = projection.thread(channel(THREAD)).await.unwrap().unwrap();
        assert_eq!(thread.last_pin_timestamp, pinned);
        assert!(projection.channel(channel(77)).await.unwrap().is_none());
        assert!(projection.thread(channel(77)).await.unwrap().is_none());

        // The last pin is gone.
        apply(&projection, &[(pins(TEXT, None), at(5))]).await;
        let text = projection.channel(channel(TEXT)).await.unwrap().unwrap();
        assert_eq!(text.last_pin_timestamp, None);
        cleanup(&url, &prefix).await;
    }

    #[tokio::test]
    async fn threads_follow_their_events_and_list_syncs() {
        let Some(url) = url() else { return };
        let prefix = prefix("projection-threads");
        let store = RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        let projection = RedisCacheProjection::new(store.clone());
        let reader: Box<dyn ExternalStore> = Box::new(RedisCacheProjection::new(store.clone()));
        let has = async |id: u64| reader.thread(channel(id)).await.unwrap().is_some();
        // A parent channel that is not the fixture's text channel.
        const OTHER: u64 = 50;
        apply(&projection, &[(guild_create(), at(1))]).await;
        let listed = reader.thread(channel(THREAD)).await.unwrap().unwrap();
        assert_eq!(listed.parent_id, Some(channel(TEXT)));
        assert!(
            reader.channel(channel(THREAD)).await.unwrap().is_none(),
            "threads are not channels"
        );

        apply(
            &projection,
            &[
                (thread_create(100, TEXT), at(2)),
                (thread_create(101, OTHER), at(3)),
                (thread_create(102, TEXT), at(4)),
                (thread_update(102, TEXT, true), at(5)),
                (
                    event(
                        EventKind::ThreadMembersUpdate,
                        &format!(
                            r#"{{"id":"100","guild_id":"{GUILD}","member_count":7,"removed_member_ids":["6"]}}"#
                        ),
                    ),
                    at(6),
                ),
            ],
        )
        .await;
        let created = reader.thread(channel(100)).await.unwrap().unwrap();
        assert_eq!(created.member_count, 7, "from THREAD_MEMBERS_UPDATE");
        assert!(
            created.member.is_none(),
            "the bot's thread member is not kept"
        );
        let archived = reader.thread(channel(102)).await.unwrap().unwrap();
        assert!(archived.thread_metadata.archived);

        // The text channel's active threads are replaced; its archived
        // thread and the other channel's thread stay.
        apply(
            &projection,
            &[
                (thread_list_sync(Some(&[TEXT]), &[103]), at(7)),
                // Older than the guild's position: ignored.
                (thread_create(104, OTHER), at(6)),
            ],
        )
        .await;
        assert!(!has(THREAD).await && !has(100).await, "replaced");
        assert!(has(101).await && has(102).await && has(103).await);
        assert!(!has(104).await, "older event");
        let index = format!("{prefix}proj:threads");
        assert_eq!(index_len(&url, &index).await, 3);

        // A deleted thread goes, and so do the threads of a deleted channel.
        apply(
            &projection,
            &[
                (
                    event(
                        EventKind::ThreadDelete,
                        &format!(
                            r#"{{"id":"101","guild_id":"{GUILD}","parent_id":"{OTHER}","type":11}}"#
                        ),
                    ),
                    at(8),
                ),
                (event(EventKind::ChannelDelete, &text_channel(TEXT)), at(9)),
            ],
        )
        .await;
        assert!(!has(101).await && !has(102).await && !has(103).await);
        assert_eq!(index_len(&url, &index).await, 0);

        // Without channel IDs the whole guild's active threads are synced.
        apply(
            &projection,
            &[
                (thread_create(105, OTHER), at(10)),
                (thread_update(106, OTHER, true), at(11)),
                (thread_list_sync(None, &[107]), at(12)),
            ],
        )
        .await;
        assert!(!has(105).await, "active, replaced");
        assert!(has(106).await && has(107).await);

        // The bot leaves: the threads and their index go.
        let gone = format!(r#"{{"id":"{GUILD}"}}"#);
        apply(
            &projection,
            &[(event(EventKind::GuildDelete, &gone), at(13))],
        )
        .await;
        assert!(!has(107).await);
        assert_eq!(index_len(&url, &index).await, 0);
        cleanup(&url, &prefix).await;
    }

    fn emoji_json(id: u64) -> String {
        format!(
            r#"{{"id":"{id}","name":"e{id}","roles":[],"require_colons":true,"managed":false,"animated":false,"available":true}}"#
        )
    }

    fn emojis_update(ids: &[u64]) -> DispatchEvent {
        let emojis: Vec<String> = ids.iter().map(|id| emoji_json(*id)).collect();
        event(
            EventKind::GuildEmojisUpdate,
            &format!(
                r#"{{"guild_id":"{GUILD}","emojis":[{}]}}"#,
                emojis.join(",")
            ),
        )
    }

    fn stickers_update(ids: &[u64]) -> DispatchEvent {
        let stickers: Vec<String> = ids
            .iter()
            .map(|id| {
                format!(
                    r#"{{"id":"{id}","name":"s{id}","tags":"wave","type":2,"format_type":1,"description":null,"available":true,"guild_id":"{GUILD}"}}"#
                )
            })
            .collect();
        event(
            EventKind::GuildStickersUpdate,
            &format!(
                r#"{{"guild_id":"{GUILD}","stickers":[{}]}}"#,
                stickers.join(",")
            ),
        )
    }

    #[tokio::test]
    async fn emojis_and_stickers_are_replaced_by_their_update_events() {
        use rda_model::id::{EmojiId, StickerId};

        let Some(url) = url() else { return };
        let prefix = prefix("projection-emojis");
        let store = RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        let projection = RedisCacheProjection::new(store.clone());
        let reader: Box<dyn ExternalStore> = Box::new(RedisCacheProjection::new(store.clone()));
        let emoji = async |id: u64| {
            reader
                .emoji(guild(), EmojiId::new(id).unwrap())
                .await
                .unwrap()
        };
        let sticker = async |id: u64| {
            reader
                .sticker(guild(), StickerId::new(id).unwrap())
                .await
                .unwrap()
        };
        apply(
            &projection,
            &[
                (guild_create(), at(1)),
                (emojis_update(&[10, 11]), at(2)),
                (stickers_update(&[20]), at(3)),
            ],
        )
        .await;
        assert_eq!(emoji(10).await.unwrap().name.as_ref(), "e10");
        assert_eq!(sticker(20).await.unwrap().tags.as_ref(), "wave");
        let projected = reader.guild(guild()).await.unwrap().unwrap();
        assert_eq!(projected.emojis.len(), 2, "emojis come from their own hash");
        assert_eq!(projected.stickers.map(|stickers| stickers.len()), Some(1));

        // The whole list is replaced; an older event is ignored.
        apply(
            &projection,
            &[
                (emojis_update(&[11]), at(4)),
                (stickers_update(&[]), at(5)),
                (emojis_update(&[12]), at(3)),
            ],
        )
        .await;
        assert!(emoji(10).await.is_none() && emoji(12).await.is_none());
        assert!(emoji(11).await.is_some());
        assert!(sticker(20).await.is_none());

        // `GUILD_UPDATE` carries the emoji list too.
        let json = FIXTURE.replacen(
            "\n  \"emojis\": [],",
            &format!("\n  \"emojis\": [{}],", emoji_json(13)),
            1,
        );
        assert_ne!(json, FIXTURE, "the fixture's emojis line moved");
        apply(
            &projection,
            &[(event(EventKind::GuildUpdate, &json), at(6))],
        )
        .await;
        assert!(emoji(11).await.is_none());
        let projected = reader.guild(guild()).await.unwrap().unwrap();
        let ids: Vec<u64> = projected
            .emojis
            .iter()
            .map(|emoji| emoji.id.get())
            .collect();
        assert_eq!(ids, [13]);

        // A `GUILD_UPDATE` without the optional `stickers` keeps them.
        let json = FIXTURE.replacen("\n  \"stickers\": [],", "", 1);
        assert!(
            !json.contains("\"stickers\""),
            "the fixture's stickers line moved"
        );
        apply(
            &projection,
            &[
                (stickers_update(&[21]), at(7)),
                (event(EventKind::GuildUpdate, &json), at(8)),
            ],
        )
        .await;
        assert!(sticker(21).await.is_some(), "kept");
        cleanup(&url, &prefix).await;
    }

    fn voice_state_update(user: u64, channel: Option<u64>) -> DispatchEvent {
        let channel = channel.map_or("null".to_owned(), |id| format!(r#""{id}""#));
        event(
            EventKind::VoiceStateUpdate,
            &format!(
                r#"{{"guild_id":"{GUILD}","channel_id":{channel},"user_id":"{user}","session_id":"s","deaf":false,"mute":false,"self_deaf":false,"self_mute":false,"self_video":false,"suppress":false,"request_to_speak_timestamp":null,"member":{{"user":{},"roles":[],"joined_at":"2026-01-02T03:04:05.678+00:00","deaf":false,"mute":false,"flags":0}}}}"#,
                user_json(user)
            ),
        )
    }

    #[tokio::test]
    async fn voice_states_are_kept_only_when_asked_for() {
        let Some(url) = url() else { return };
        let prefix = prefix("projection-voice");
        let store = RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        let user = |id| UserId::new(id).unwrap();

        // Off by default.
        let projection = RedisCacheProjection::new(store.clone());
        apply(
            &projection,
            &[
                (guild_create(), at(1)),
                (voice_state_update(6, Some(VOICE)), at(2)),
            ],
        )
        .await;
        let reader: Box<dyn ExternalStore> = Box::new(RedisCacheProjection::new(store.clone()));
        assert!(
            reader
                .voice_state(guild(), user(MEMBER))
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            reader
                .voice_state(guild(), user(6))
                .await
                .unwrap()
                .is_none()
        );

        let projection = RedisCacheProjection::new(store.clone()).voice_states(true);
        apply(&projection, &[(guild_create(), at(3))]).await;
        let listed = reader
            .voice_state(guild(), user(MEMBER))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(listed.channel_id, Some(channel(VOICE)));
        assert!(listed.self_mute);
        apply(
            &projection,
            &[
                (voice_state_update(6, Some(VOICE)), at(4)),
                (voice_state_update(MEMBER, None), at(5)),
                // Older than the guild's position: ignored.
                (voice_state_update(7, Some(VOICE)), at(4)),
            ],
        )
        .await;
        let joined = reader.voice_state(guild(), user(6)).await.unwrap().unwrap();
        assert_eq!(joined.guild_id, Some(guild()));
        assert!(joined.member.is_none(), "members are kept with the members");
        assert!(
            reader
                .voice_state(guild(), user(MEMBER))
                .await
                .unwrap()
                .is_none(),
            "left voice"
        );
        assert!(
            reader
                .voice_state(guild(), user(7))
                .await
                .unwrap()
                .is_none()
        );
        cleanup(&url, &prefix).await;
    }

    #[tokio::test]
    async fn a_guild_whose_write_failed_is_removed_and_entries_expire() {
        let Some(url) = url() else { return };
        let prefix = prefix("projection-dirty");
        let store = RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        let projection = RedisCacheProjection::new(store.clone()).ttl(Duration::from_secs(120));
        apply(&projection, &[(guild_create(), at(1))]).await;
        let mut connection = crate::common::raw(&url).await;
        let meta = format!("{prefix}proj:{{g{GUILD}}}:meta");
        let ttl: i64 = redis::cmd("PTTL")
            .arg(&meta)
            .query_async(&mut connection)
            .await
            .unwrap();
        assert!((110_000..=120_000).contains(&ttl), "{ttl}");
        // Break the guild's record so the next write fails.
        let _: () = redis::cmd("SET")
            .arg(&meta)
            .arg("not a hash")
            .query_async(&mut connection)
            .await
            .unwrap();
        let update = event(EventKind::ChannelUpdate, &text_channel(TEXT));
        let events = [(&update, at(2))];
        assert!(projection.apply(&events).await.is_err());
        // The next call deletes the guild before anything else.
        projection.apply(&[]).await.unwrap();
        assert!(projection.guild(guild()).await.unwrap().is_none());
        assert!(projection.channel(channel(VOICE)).await.unwrap().is_none());
        cleanup(&url, &prefix).await;
    }

    #[tokio::test]
    async fn guilds_that_missed_events_during_an_outage_are_removed_too() {
        const OTHER: u64 = 77;
        let Some(url) = url() else { return };
        let prefix = prefix("projection-outage");
        let store = RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        let projection = RedisCacheProjection::new(store.clone());
        let of_other = |json: &str| json.replace(&GUILD.to_string(), &OTHER.to_string());
        let other = GuildId::new(OTHER).unwrap();
        let create = event(EventKind::GuildCreate, &of_other(FIXTURE));
        apply(&projection, &[(create, at(1)), (guild_create(), at(2))]).await;
        // A record of the first guild that neither a write nor the removal
        // can use: both fail, as they do while Redis is out of reach.
        let mut connection = crate::common::raw(&url).await;
        let broken = format!("{prefix}proj:{{g{GUILD}}}:channels");
        let _: () = redis::cmd("SET")
            .arg(&broken)
            .arg("not a hash")
            .query_async(&mut connection)
            .await
            .unwrap();
        let first = event(EventKind::ChannelUpdate, &text_channel(TEXT));
        assert!(projection.apply(&[(&first, at(3))]).await.is_err());
        // The removal comes first, so this event of the other guild is lost.
        let second = event(EventKind::ChannelUpdate, &of_other(&text_channel(TEXT)));
        assert!(projection.apply(&[(&second, at(4))]).await.is_err());
        assert!(projection.guild(other).await.unwrap().is_some());

        let _: () = redis::cmd("DEL")
            .arg(&broken)
            .query_async(&mut connection)
            .await
            .unwrap();
        projection.apply(&[]).await.unwrap();
        assert!(projection.guild(guild()).await.unwrap().is_none());
        assert!(
            projection.guild(other).await.unwrap().is_none(),
            "it missed an event"
        );
        cleanup(&url, &prefix).await;
    }

    #[tokio::test]
    async fn a_member_update_replaces_an_unreadable_member() {
        let Some(url) = url() else { return };
        let prefix = prefix("projection-unreadable");
        let store = RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        let projection = RedisCacheProjection::new(store.clone()).members_per_guild(2);
        apply(
            &projection,
            &[(guild_create(), at(1)), (member_add(6), at(2))],
        )
        .await;
        let mut connection = crate::common::raw(&url).await;
        let _: () = redis::cmd("HSET")
            .arg(format!("{prefix}proj:{{g{GUILD}}}:members"))
            .arg(6)
            .arg("not JSON")
            .query_async(&mut connection)
            .await
            .unwrap();
        let user = UserId::new(6).unwrap();
        assert!(projection.member(guild(), user).await.is_err());
        // One that leaves out what the stored member had.
        let update = format!(
            r#"{{"guild_id":"{GUILD}","roles":["5"],"user":{},"nick":"m","avatar":null}}"#,
            user_json(6)
        );
        apply(
            &projection,
            &[(event(EventKind::GuildMemberUpdate, &update), at(3))],
        )
        .await;
        let member = projection.member(guild(), user).await.unwrap().unwrap();
        assert_eq!(member.nick.as_deref(), Some("m"));
        cleanup(&url, &prefix).await;
    }
}

#[tokio::test]
async fn processes_agree_on_shard_generations() {
    use rda_store::generation::{GenerationRecord, GenerationStore};
    let Some(url) = url() else { return };
    let prefix = prefix("generation");
    let connect = || RedisStore::builder(&url).prefix(&prefix).connect();
    let one = GenerationStore::new(Arc::new(connect().await.unwrap()));
    let two = GenerationStore::new(Arc::new(connect().await.unwrap()));
    let seen = one.load(4).await.unwrap();
    let (first, second) = tokio::join!(
        one.request(&seen, 8, secs(300)),
        two.request(&seen, 12, secs(300)),
    );
    let (first, second) = (first.unwrap(), second.unwrap());
    assert!(first.changed ^ second.changed, "exactly one request wins");
    let total = two.load(4).await.unwrap().next.unwrap().total;
    let slices: Vec<_> = (0..total)
        .step_by(2)
        .map(|start| {
            let store = if start % 4 == 0 {
                one.clone()
            } else {
                two.clone()
            };
            tokio::spawn(async move { store.mark_ready(1, start, start + 2).await })
        })
        .collect();
    for slice in slices {
        slice.await.unwrap().unwrap();
    }
    assert_eq!(one.load(4).await.unwrap(), GenerationRecord::new(1, total));
    cleanup(&url, &prefix).await;
}

/// A plain URL that names a cluster node fails at connect instead of
/// failing call by call with redirections later.
#[tokio::test]
async fn a_plain_url_to_a_cluster_node_is_refused() {
    let Ok(nodes) = std::env::var("RDA_TEST_REDIS_CLUSTER_URLS") else {
        return;
    };
    let node = nodes.split(',').next().unwrap().trim();
    let error = RedisStore::builder(node)
        .prefix(&prefix("plain-node"))
        .connect()
        .await
        .unwrap_err();
    assert!(error.to_string().contains("redis+cluster://"), "{error}");
}

/// The store knows which kind of connection it has.
#[tokio::test]
async fn the_store_tells_whether_it_runs_on_a_cluster() {
    let Some(url) = url() else { return };
    let prefix = prefix("is-cluster");
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    assert_eq!(store.is_cluster(), url.starts_with("redis+cluster://"));
    cleanup(&url, &prefix).await;
}
