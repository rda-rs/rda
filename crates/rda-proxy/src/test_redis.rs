//! The Redis server or Redis Cluster the tests run against, and raw
//! commands to it, for checks and cleanup outside the store.

use redis::{Cmd, FromRedisValue, RedisResult};

/// `RDA_TEST_REDIS_CLUSTER_URLS` (node URLs separated by commas, such as
/// `redis://127.0.0.1:7001,redis://127.0.0.1:7002`) as one URL of a Redis
/// Cluster, else `RDA_TEST_REDIS_URL`; `None` skips the tests.
pub(crate) fn url() -> Option<String> {
    if let Ok(nodes) = std::env::var("RDA_TEST_REDIS_CLUSTER_URLS") {
        let hosts: Vec<&str> = nodes
            .split(',')
            .map(str::trim)
            .map(|node| node.split_once("://").map_or(node, |(_, host)| host))
            .collect();
        return Some(format!("redis+cluster://{}", hosts.join(",")));
    }
    std::env::var("RDA_TEST_REDIS_URL").ok()
}

/// The URL of every server behind `url`.
fn nodes(url: &str) -> Vec<String> {
    match url.strip_prefix("redis+cluster://") {
        Some(hosts) => hosts
            .split(',')
            .map(|host| format!("redis://{host}"))
            .collect(),
        None => vec![url.to_owned()],
    }
}

/// Runs a command about one key on the server that holds the key: the
/// other nodes of a cluster answer `MOVED`.
pub(crate) async fn run<T: FromRedisValue>(url: &str, command: &Cmd) -> T {
    for node in nodes(url) {
        let client = redis::Client::open(node).unwrap();
        let mut connection = client.get_multiplexed_async_connection().await.unwrap();
        let answer: RedisResult<T> = command.query_async(&mut connection).await;
        match answer {
            Err(error) if error.code() == Some("MOVED") => {}
            answer => return answer.unwrap(),
        }
    }
    panic!("no node of {url} holds the key");
}

/// Deletes every key under `prefix`.
pub(crate) async fn cleanup(url: &str, prefix: &str) {
    for node in nodes(url) {
        let client = redis::Client::open(node).unwrap();
        let mut connection = client.get_multiplexed_async_connection().await.unwrap();
        let keys: Vec<String> = redis::cmd("KEYS")
            .arg(format!("{prefix}*"))
            .query_async(&mut connection)
            .await
            .unwrap();
        // One at a time: a cluster refuses keys of two slots in a command.
        for key in keys {
            let _: () = redis::cmd("DEL")
                .arg(key)
                .query_async(&mut connection)
                .await
                .unwrap();
        }
    }
}
