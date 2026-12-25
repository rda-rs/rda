//! The keys and records under a prefix, as released versions wrote them.
//!
//! `fixtures/layout-1.txt` holds what RDA 0.1.0 and 0.1.1 leave in Redis
//! after the steps of [`write`]. A bot that is updated finds such data, so
//! this version has to read it; and while an update rolls out, the old
//! version reads what this one writes, so the steps still have to leave
//! exactly the same. A change here needs a new format version with a
//! migration, and a fixture of its own beside this one.
//!
//! The tests run against the server of the other Redis tests (see
//! `common`) and pass trivially without one.

// The tests need unique key prefixes across runs: they read the system
// time directly.
#![allow(clippy::disallowed_methods)]

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use rda_base::time::{Boot, Clock, ClockEpoch, ClockJumps, Mono, Sleep, Wall, secs};
use rda_redis::RedisStore;
use rda_rt::test::TestClock;
use rda_store::queue::{Enqueued, JobPriority, NewJob, QueueStore, Retry};
use rda_store::{Expect, Kv, LeaseStore};

const LAYOUT_1: &str = include_str!("fixtures/layout-1.txt");

const START: i64 = 1_700_000_000_000;

/// A clock whose wall time stands still unless moved, while the runtime
/// keeps real time for the connection's own timeouts.
struct Frozen {
    inner: TestClock,
    wall: AtomicI64,
}

impl Frozen {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: TestClock::new(Wall::from_unix_millis(0)),
            wall: AtomicI64::new(START),
        })
    }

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

fn prefix(test: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("rda-test:{test}:{nanos}:")
}

async fn open(url: &str, prefix: &str, clock: Arc<Frozen>) -> RedisStore {
    RedisStore::builder(url)
        .prefix(prefix)
        .clock(clock)
        .connect()
        .await
        .unwrap()
}

/// Puts one of everything the store keeps into `store`.
async fn write(store: &RedisStore, clock: &Frozen) {
    store
        .put("guild:1", b"settings".to_vec(), None, Expect::Any)
        .await
        .unwrap();
    store
        .put("cooldown", vec![0, 255], Some(secs(86_400)), Expect::Any)
        .await
        .unwrap();
    LeaseStore::acquire(store, "shard:0", "process-a", secs(86_400))
        .await
        .unwrap()
        .unwrap();
    // One job that failed once and waits, one that is claimed and has a
    // checkpoint, and one that died.
    let reminder = NewJob::new(b"reminder".to_vec()).unique("user:7");
    store.enqueue("work", reminder).await.unwrap();
    let job = store.claim("work", "worker-a", 1, secs(60)).await.unwrap();
    clock.advance(secs(1));
    let retry = Retry::at(Wall::from_unix_millis(START + 90_000));
    store
        .fail(&job[0], retry, "timed out | twice")
        .await
        .unwrap();
    store
        .enqueue("work", NewJob::new(b"broken".to_vec()))
        .await
        .unwrap();
    let job = store.claim("work", "worker-a", 1, secs(60)).await.unwrap();
    store
        .bury(&job[0], "no handler", Some("unknown kind"))
        .await
        .unwrap();
    let export = NewJob::new(b"export".to_vec()).priority(JobPriority::High);
    store.enqueue("work", export).await.unwrap();
    let job = store.claim("work", "worker-b", 1, secs(60)).await.unwrap();
    store.checkpoint(&job[0], b"page 3".to_vec()).await.unwrap();
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
        .collect()
}

/// The data under `prefix` as the commands that write it, one for each
/// key: the command, the key without the prefix, and the arguments in hex.
async fn dump(url: &str, prefix: &str) -> String {
    let mut connection = common::raw(url).await;
    let mut keys: Vec<String> = redis::cmd("KEYS")
        .arg(format!("{prefix}*"))
        .query_async(&mut connection)
        .await
        .unwrap();
    keys.sort_unstable();
    let mut out = String::new();
    for key in keys {
        let name = key.strip_prefix(prefix).unwrap();
        let kind: String = redis::cmd("TYPE")
            .arg(&key)
            .query_async(&mut connection)
            .await
            .unwrap();
        let (command, read, rest): (_, _, &[&str]) = match kind.as_str() {
            "string" => ("SET", "GET", &[]),
            "hash" => ("HSET", "HGETALL", &[]),
            "list" => ("RPUSH", "LRANGE", &["0", "-1"]),
            "set" => ("SADD", "SMEMBERS", &[]),
            "zset" => ("ZADD", "ZRANGE", &["0", "-1", "WITHSCORES"]),
            other => panic!("a {other} at {name}"),
        };
        let mut request = redis::cmd(read);
        request.arg(&key).arg(rest);
        let mut parts: Vec<Vec<u8>> = if kind == "string" {
            vec![request.query_async(&mut connection).await.unwrap()]
        } else {
            request.query_async(&mut connection).await.unwrap()
        };
        if kind == "hash" {
            let fields: BTreeMap<_, _> = parts
                .chunks(2)
                .map(|pair| (pair[0].clone(), pair[1].clone()))
                .collect();
            parts = fields.into_iter().flat_map(|(k, v)| [k, v]).collect();
            // Entries also name the write that made them since 0.1.2, for a
            // write sent twice. Older versions neither read nor keep it.
            if name.starts_with("{kv}:k:")
                && let Some(at) = parts.chunks(2).position(|pair| pair[0] == b"w")
            {
                parts.drain(2 * at..2 * at + 2);
            }
            // The release that wrote the prefix first differs, of course.
            if name == "format" {
                *parts.last_mut().unwrap() = b"0.1.0".to_vec();
            }
        } else if kind == "zset" {
            for pair in parts.chunks_mut(2) {
                pair.swap(0, 1);
            }
        }
        out += &format!("{command} {name}");
        for part in parts {
            out += &format!(" {}", hex(&part));
        }
        out += "\n";
    }
    out
}

/// Runs the commands of a [`dump`] under `prefix`.
async fn restore(url: &str, prefix: &str, dump: &str) {
    let mut connection = common::raw(url).await;
    for line in dump.lines() {
        let mut parts = line.split(' ');
        let mut command = redis::cmd(parts.next().unwrap());
        command.arg(format!("{prefix}{}", parts.next().unwrap()));
        for part in parts {
            command.arg(unhex(part));
        }
        let _: redis::Value = command.query_async(&mut connection).await.unwrap();
    }
}

#[tokio::test]
async fn today_writes_the_released_layout() {
    let Some(url) = common::url() else { return };
    let prefix = prefix("layout_write");
    let clock = Frozen::new();
    let store = open(&url, &prefix, clock.clone()).await;
    write(&store, &clock).await;
    let dump = dump(&url, &prefix).await;
    common::delete_prefix(&url, &prefix).await;
    if let Ok(path) = std::env::var("RDA_WRITE_LAYOUT") {
        std::fs::write(path, &dump).unwrap();
    }
    assert_eq!(dump, LAYOUT_1);
}

#[tokio::test]
async fn the_released_layout_is_read() {
    let Some(url) = common::url() else { return };
    let prefix = prefix("layout_read");
    restore(&url, &prefix, LAYOUT_1).await;
    let clock = Frozen::new();
    clock.advance(secs(1));
    let store = open(&url, &prefix, clock.clone()).await;

    let settings = store.get("guild:1").await.unwrap().unwrap();
    assert_eq!(settings.value, b"settings");
    let cooldown = store.get("cooldown").await.unwrap().unwrap();
    assert_eq!(cooldown.value, [0, 255]);
    let lease = LeaseStore::current(&store, "shard:0")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&*lease.owner, "process-a");
    let taken = LeaseStore::acquire(&store, "shard:0", "process-b", secs(10)).await;
    assert!(taken.unwrap().is_none(), "the lease still holds");

    // The key of the waiting job is still taken.
    let again = NewJob::new(b"again".to_vec()).unique("user:7");
    let queued = store.enqueue("work", again).await.unwrap();
    assert!(matches!(queued, Enqueued::Existing(_)), "{queued:?}");
    let none = store.claim("work", "worker-c", 9, secs(60)).await.unwrap();
    assert!(none.is_empty(), "nothing is due yet");
    clock.advance(secs(100));
    let mut jobs = store.claim("work", "worker-c", 9, secs(60)).await.unwrap();
    jobs.sort_by_key(|job| job.id);
    let [reminder, export] = &jobs[..] else {
        panic!("{jobs:?}");
    };
    assert_eq!(
        (&reminder.payload[..], reminder.attempt),
        (&b"reminder"[..], 2)
    );
    assert_eq!(
        reminder.last_error.as_ref().map(|error| &*error.message),
        Some("timed out | twice")
    );
    assert_eq!((&export.payload[..], export.attempt), (&b"export"[..], 2));
    assert_eq!(export.checkpoint.as_deref(), Some(&b"page 3"[..]));
    assert_eq!(export.priority, JobPriority::High);

    let dead = store.dead("work", 10).await.unwrap();
    let [broken] = &dead[..] else {
        panic!("{dead:?}");
    };
    assert_eq!(broken.payload, b"broken");
    assert_eq!(&*broken.reason, "no handler");
    assert_eq!(&*broken.errors[0].message, "unknown kind");
    common::delete_prefix(&url, &prefix).await;
}
