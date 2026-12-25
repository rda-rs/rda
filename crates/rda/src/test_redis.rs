//! Support for the tests that run against a real Redis server or Redis
//! Cluster: which one, a key prefix of their own and removing what they
//! wrote, so repeated runs do not fill the test database.

/// The scheme of a URL that names the nodes of a cluster.
const CLUSTER: &str = "redis+cluster://";

/// The server under test, in the form `RedisStore::builder` takes:
/// `RDA_TEST_REDIS_CLUSTER_URLS` (node URLs separated by commas; only with
/// the feature `redis-cluster`), else `RDA_TEST_REDIS_URL`; `None` skips
/// the tests.
pub(crate) fn url() -> Option<String> {
    #[cfg(feature = "redis-cluster")]
    if let Ok(nodes) = std::env::var("RDA_TEST_REDIS_CLUSTER_URLS") {
        let hosts: Vec<&str> = nodes
            .split(',')
            .map(str::trim)
            .map(|node| node.split_once("://").map_or(node, |(_, host)| host))
            .collect();
        return Some(format!("{CLUSTER}{}", hosts.join(",")));
    }
    std::env::var("RDA_TEST_REDIS_URL").ok()
}

/// A key prefix for `test` unique to this run, under `rda-test:`.
pub(crate) fn prefix(test: &str) -> String {
    #[allow(clippy::disallowed_methods, reason = "a unique key prefix per run")]
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("rda-test:{test}:{}:{nanos}:", std::process::id())
}

/// Deletes every key under `prefix` on the Redis server at `url`, or on
/// every node of the cluster it names.
///
/// # Panics
///
/// If Redis cannot be reached or refuses a command.
pub(crate) async fn delete_keys(url: &str, prefix: &str) {
    match url.strip_prefix(CLUSTER) {
        Some(hosts) => {
            for host in hosts.split(',') {
                delete_keys_of(&format!("redis://{host}"), prefix).await;
            }
        }
        None => delete_keys_of(url, prefix).await,
    }
}

async fn delete_keys_of(url: &str, prefix: &str) {
    let client = redis::Client::open(url).expect("a valid Redis URL");
    let mut connection = client
        .get_multiplexed_async_connection()
        .await
        .expect("Redis answers");
    let mut cursor = 0_u64;
    loop {
        let (next, keys): (u64, Vec<String>) = redis::cmd("SCAN")
            .arg(cursor)
            .arg("MATCH")
            .arg(format!("{prefix}*"))
            .arg("COUNT")
            .arg(1000)
            .query_async(&mut connection)
            .await
            .expect("SCAN works");
        // One at a time: a cluster refuses keys of two slots in a command.
        for key in keys {
            let _: u64 = redis::cmd("UNLINK")
                .arg(key)
                .query_async(&mut connection)
                .await
                .expect("UNLINK works");
        }
        if next == 0 {
            break;
        }
        cursor = next;
    }
}
