//! Several proxies sharing buckets and global limits through a real Redis
//! server. They run only when `RDA_TEST_REDIS_URL` is set (for example
//! `redis://127.0.0.1:6379/15`) and pass trivially otherwise.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};

use rda_redis::RedisStore;
use tokio::net::TcpStream;
use tokio::task::JoinHandle;

use super::*;
use crate::cluster::Unavailable;

/// A mock Discord with real limits: every path is its own bucket of
/// `limit` requests per `window` (starting at its first request), and the
/// bot may make `global` requests per second. A request past a limit gets
/// a 429, as Discord would answer it.
struct Limited {
    limit: u32,
    window: Duration,
    global: u32,
    buckets: Mutex<HashMap<String, (Mono, u32)>>,
    global_window: Mutex<(Mono, u32)>,
    arrivals: Mutex<Vec<Mono>>,
    too_many: AtomicU32,
    clock: RealClock,
}

impl Limited {
    fn new(limit: u32, window: Duration, global: u32) -> Arc<Self> {
        Arc::new(Self {
            limit,
            window,
            global,
            buckets: Mutex::default(),
            global_window: Mutex::new((Mono::ZERO, 0)),
            arrivals: Mutex::default(),
            too_many: AtomicU32::new(0),
            clock: RealClock::new(),
        })
    }

    fn arrivals(&self) -> Vec<Mono> {
        let mut arrivals = self.arrivals.lock().unwrap().clone();
        arrivals.sort();
        arrivals
    }
}

impl Transport for Limited {
    fn send(
        &self,
        request: Request<Bytes>,
    ) -> BoxFuture<'static, Result<Response<Bytes>, TransportError>> {
        let now = self.clock.mono();
        self.arrivals.lock().unwrap().push(now);
        let global_ok = {
            let mut window = self.global_window.lock().unwrap();
            // The proxies time the window from when they take a slot; a
            // request can reach this server up to the scheduling delay
            // later, so the window closes early by `GLOBAL_JITTER` (the
            // arrival checks below allow the same).
            if window.1 == 0 || now >= window.0 + (Duration::from_secs(1) - GLOBAL_JITTER) {
                *window = (now, 0);
            }
            window.1 += 1;
            window.1 <= self.global
        };
        let (count, reset_after) = {
            let mut buckets = self.buckets.lock().unwrap();
            let entry = buckets
                .entry(request.uri().path().to_owned())
                .or_insert((now, 0));
            if now >= entry.0 + self.window {
                *entry = (now, 0);
            }
            entry.1 += 1;
            (entry.1, (entry.0 + self.window) - now)
        };
        let reset = format!("{:.3}", reset_after.as_secs_f64());
        let mut response = Response::builder()
            .header("x-ratelimit-bucket", "b1")
            .header("x-ratelimit-limit", self.limit.to_string())
            .header(
                "x-ratelimit-remaining",
                self.limit.saturating_sub(count).to_string(),
            )
            .header("x-ratelimit-reset-after", &reset);
        let body = if !global_ok || count > self.limit {
            self.too_many.fetch_add(1, Ordering::SeqCst);
            let scope = if global_ok { "user" } else { "global" };
            response = response
                .status(429)
                .header("x-ratelimit-scope", scope)
                .header("retry-after", "1")
                .header("content-type", "application/json");
            format!("{{\"retry_after\":{reset},\"global\":{}}}", !global_ok)
        } else {
            response = response.status(200);
            "{}".to_owned()
        };
        let response = response.body(Bytes::from(body)).unwrap();
        Box::pin(async move { Ok(response) })
    }
}

/// A TCP relay in front of Redis, so a test can cut the proxies off.
struct Relay {
    addr: SocketAddr,
    accept: JoinHandle<()>,
    connections: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl Relay {
    async fn start(listen: &str, target: String) -> Self {
        let listener = TcpListener::bind(listen).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let connections: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::default();
        let accept = tokio::spawn({
            let connections = connections.clone();
            async move {
                while let Ok((mut inbound, _)) = listener.accept().await {
                    let target = target.clone();
                    let task = tokio::spawn(async move {
                        if let Ok(mut outbound) = TcpStream::connect(target).await {
                            let _ =
                                tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                        }
                    });
                    connections.lock().unwrap().push(task);
                }
            }
        });
        Self {
            addr,
            accept,
            connections,
        }
    }

    /// Closes the listener and every relayed connection.
    fn cut(self) {
        self.accept.abort();
        for task in self.connections.lock().unwrap().drain(..) {
            task.abort();
        }
    }
}

/// The test server's URL with its `host:port` replaced by `addr`, and the
/// `host:port` it had.
fn through(url: &str, addr: SocketAddr) -> (String, String) {
    let (scheme, rest) = url.split_once("://").unwrap();
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let (credentials, host) = match authority.rsplit_once('@') {
        Some((credentials, host)) => (format!("{credentials}@"), host),
        None => (String::new(), authority),
    };
    (
        format!("{scheme}://{credentials}{addr}/{path}"),
        host.to_owned(),
    )
}

/// A unique key prefix per test and run.
fn prefix(test: &str) -> String {
    format!(
        "rda-test:cluster:{test}:{}:{}:",
        std::process::id(),
        RealClock::new().wall().as_unix_millis()
    )
}

async fn store(url: &str, prefix: &str) -> RedisStore {
    RedisStore::builder(url)
        .prefix(prefix)
        .connect()
        .await
        .unwrap()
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

/// A proxy of a cluster, forwarding to `discord`.
fn clustered(
    discord: Arc<dyn Transport>,
    global: u32,
    store: &RedisStore,
    unavailable: Unavailable,
) -> Arc<Proxy> {
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (proxy, _tasks) = Proxy::new(
        vec![Token::new(TOKEN).unwrap()],
        Some(ProxySecret::new(SECRET).unwrap()),
        "https://discord.test/api/v10".to_owned(),
        global,
        10_000,
        discord,
        &runtime,
        Arc::new(RealClock::new()),
    );
    Arc::new(proxy.with_cluster(store, unavailable))
}

/// How much later than the proxy's window a request may reach the test
/// server and still count in the next one.
const GLOBAL_JITTER: Duration = Duration::from_millis(200);

const FALLBACK: Unavailable = Unavailable::Local { per_second: 25 };

/// Sends `count` requests to `path`s from `make(index)`, alternating
/// between the two proxies, all at once; returns the statuses.
async fn burst(
    proxies: [&Arc<Proxy>; 2],
    count: usize,
    path: impl Fn(usize) -> String,
) -> Vec<u16> {
    let tasks: Vec<_> = (0..count)
        .map(|index| {
            let proxy = proxies[index % 2].clone();
            let path = path(index);
            tokio::spawn(
                async move { send(&proxy, request("POST", &path)).await.status().as_u16() },
            )
        })
        .collect();
    let mut statuses = Vec::new();
    for task in tasks {
        statuses.push(task.await.unwrap());
    }
    statuses
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_proxies_never_exceed_a_bucket_together() {
    let Ok(url) = std::env::var("RDA_TEST_REDIS_URL") else {
        return;
    };
    let prefix = prefix("bucket");
    // Two requests per 500 ms on the channel's bucket.
    let discord = Limited::new(2, Duration::from_millis(500), 1000);
    let one = clustered(discord.clone(), 50, &store(&url, &prefix).await, FALLBACK);
    let two = clustered(discord.clone(), 50, &store(&url, &prefix).await, FALLBACK);
    let statuses = burst([&one, &two], 10, |_| "/api/v10/channels/1/messages".into()).await;
    assert!(statuses.iter().all(|status| *status == 200), "{statuses:?}");
    assert_eq!(discord.too_many.load(Ordering::SeqCst), 0, "no 429");
    let arrivals = discord.arrivals();
    assert!(
        arrivals[9] - arrivals[0] >= Duration::from_millis(1900),
        "ten requests at two per 500 ms need four further windows: {:?}",
        arrivals[9] - arrivals[0]
    );
    let metrics = one.metrics.render() + &two.metrics.render();
    assert!(
        metrics.contains("rda_proxy_shared_limits_up 1"),
        "{metrics}"
    );
    cleanup(&url, &prefix).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_global_limit_and_global_429s_are_shared() {
    let Ok(url) = std::env::var("RDA_TEST_REDIS_URL") else {
        return;
    };
    let prefix = prefix("global");
    // Two requests per second for the bot; each channel's bucket is large.
    let discord = Limited::new(100, Duration::from_secs(10), 2);
    let one = clustered(discord.clone(), 2, &store(&url, &prefix).await, FALLBACK);
    let two = clustered(discord.clone(), 2, &store(&url, &prefix).await, FALLBACK);
    let statuses = burst([&one, &two], 6, |index| {
        format!("/api/v10/channels/{}/messages", index + 1)
    })
    .await;
    assert!(statuses.iter().all(|status| *status == 200), "{statuses:?}");
    assert_eq!(discord.too_many.load(Ordering::SeqCst), 0, "no 429");
    let arrivals = discord.arrivals();
    for pair in arrivals.windows(3) {
        assert!(
            pair[2] - pair[0] >= Duration::from_secs(1) - GLOBAL_JITTER,
            "at most two requests per second across both proxies: {arrivals:?}"
        );
    }

    // A global 429 one proxy gets holds the other one's next request.
    let prefix_429 = format!("{prefix}429:");
    let discord = Discord::new(|_, index| {
        Ok(match index {
            0 => (
                429,
                vec![
                    ("x-ratelimit-global", "true"),
                    ("x-ratelimit-scope", "global"),
                    ("retry-after", "1"),
                    ("content-type", "application/json"),
                ],
                Duration::ZERO,
            ),
            _ => (200, Vec::new(), Duration::ZERO),
        })
    });
    let one = clustered(
        discord.clone(),
        50,
        &store(&url, &prefix_429).await,
        FALLBACK,
    );
    let two = clustered(
        discord.clone(),
        50,
        &store(&url, &prefix_429).await,
        FALLBACK,
    );
    assert_eq!(
        send(&one, request("GET", "/api/v10/users/@me"))
            .await
            .status(),
        429
    );
    assert_eq!(
        send(&two, request("GET", "/api/v10/channels/9"))
            .await
            .status(),
        200
    );
    let seen = discord.seen();
    assert!(
        seen[1].1 - seen[0].1 >= Duration::from_millis(900),
        "the other proxy waited out the global 429"
    );
    // Each pass of the wait loop counts; a wake-up just before the shared
    // reset under load waits once more, so only "at least one" is fixed.
    let rendered = two.metrics.render();
    let waits: u64 = rendered
        .lines()
        .find_map(|line| line.strip_prefix("rda_proxy_shared_limit_waits_total "))
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0);
    assert!(waits >= 1, "{rendered}");
    cleanup(&url, &prefix).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_redis_proxies_fall_back_to_their_share_or_refuse() {
    let Ok(url) = std::env::var("RDA_TEST_REDIS_URL") else {
        return;
    };
    let prefix = prefix("outage");
    let (_, target) = through(&url, "127.0.0.1:1".parse().unwrap());
    let relay = Relay::start("127.0.0.1:0", target.clone()).await;
    let relayed = through(&url, relay.addr).0;
    let discord = Limited::new(100, Duration::from_secs(10), 1000);
    let shared = store(&relayed, &prefix).await;
    let local = clustered(
        discord.clone(),
        50,
        &shared,
        Unavailable::Local { per_second: 1 },
    );
    let refusing = clustered(discord.clone(), 50, &shared, Unavailable::Refuse);
    let path = |n: u32| format!("/api/v10/channels/{n}/messages");
    assert_eq!(send(&local, request("POST", &path(1))).await.status(), 200);

    let addr = relay.addr;
    relay.cut();
    // The first request finds Redis gone and uses the fallback share of
    // one request per second; the next waits for the share's next window.
    for n in 2..4 {
        assert_eq!(send(&local, request("POST", &path(n))).await.status(), 200);
    }
    let arrivals = discord.arrivals();
    assert!(
        arrivals[2] - arrivals[1] >= Duration::from_millis(900),
        "{arrivals:?}"
    );
    let metrics = local.metrics.render();
    assert!(
        metrics.contains("rda_proxy_shared_limits_up 0"),
        "{metrics}"
    );
    assert!(!metrics.contains("rda_proxy_shared_limit_errors_total 0"));
    let refused = send(&refusing, request("POST", &path(9))).await;
    assert_eq!(
        (refused.status().as_u16(), refusal(&refused)),
        (503, Some("unavailable"))
    );

    // Redis comes back: within a few seconds the proxies use it again.
    let relay = Relay::start(&addr.to_string(), target).await;
    let mut back = false;
    for n in 10..40 {
        let _ = send(&refusing, request("POST", &path(n))).await;
        if refusing
            .metrics
            .render()
            .contains("rda_proxy_shared_limits_up 1")
        {
            back = true;
            break;
        }
        RealClock::new().sleep(Duration::from_millis(500)).await;
    }
    assert!(back, "the shared limits are used again after the outage");
    relay.cut();
    cleanup(&url, &prefix).await;
}
