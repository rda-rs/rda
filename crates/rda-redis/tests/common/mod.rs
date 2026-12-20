//! What the Redis test files share: the server to test against and a raw
//! connection to it, for checks and cleanup outside the store.
//!
//! `RDA_TEST_REDIS_CLUSTER_URLS` (node URLs separated by commas, such as
//! `redis://127.0.0.1:7000,redis://127.0.0.1:7001`) runs the tests against
//! a Redis Cluster and needs the feature `cluster`; otherwise
//! `RDA_TEST_REDIS_URL` names one server. Without either the tests pass
//! trivially.

#![allow(dead_code)]

use redis::aio::{ConnectionLike, MultiplexedConnection};
use redis::{Cmd, Pipeline, RedisFuture, Value};

/// The URL of the server or cluster under test, in the form
/// `RedisStore::builder` takes.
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

/// A raw connection to the server or cluster at `url`.
#[derive(Clone)]
pub(crate) enum Raw {
    Single(MultiplexedConnection),
    #[cfg(feature = "cluster")]
    Cluster(redis::cluster_async::ClusterConnection),
}

pub(crate) async fn raw(url: &str) -> Raw {
    if let Some(hosts) = url.strip_prefix("redis+cluster://") {
        #[cfg(feature = "cluster")]
        {
            let nodes: Vec<String> = hosts
                .split(',')
                .map(|host| format!("redis://{host}"))
                .collect();
            let client = redis::cluster::ClusterClient::new(nodes).unwrap();
            return Raw::Cluster(client.get_async_connection().await.unwrap());
        }
        #[cfg(not(feature = "cluster"))]
        panic!("testing against a Redis Cluster ({hosts}) needs the feature `cluster`");
    }
    let client = redis::Client::open(url).unwrap();
    Raw::Single(client.get_multiplexed_async_connection().await.unwrap())
}

impl ConnectionLike for Raw {
    fn req_packed_command<'a>(&'a mut self, cmd: &'a Cmd) -> RedisFuture<'a, Value> {
        match self {
            Self::Single(connection) => connection.req_packed_command(cmd),
            #[cfg(feature = "cluster")]
            Self::Cluster(connection) => connection.req_packed_command(cmd),
        }
    }

    fn req_packed_commands<'a>(
        &'a mut self,
        pipeline: &'a Pipeline,
        offset: usize,
        count: usize,
    ) -> RedisFuture<'a, Vec<Value>> {
        match self {
            Self::Single(connection) => connection.req_packed_commands(pipeline, offset, count),
            #[cfg(feature = "cluster")]
            Self::Cluster(connection) => connection.req_packed_commands(pipeline, offset, count),
        }
    }

    fn get_db(&self) -> i64 {
        match self {
            Self::Single(connection) => connection.get_db(),
            #[cfg(feature = "cluster")]
            Self::Cluster(_) => 0,
        }
    }
}

/// Deletes every key under `prefix` (on every primary of a cluster).
pub(crate) async fn delete_prefix(url: &str, prefix: &str) {
    let mut connection = raw(url).await;
    let keys: Vec<String> = redis::cmd("KEYS")
        .arg(format!("{prefix}*"))
        .query_async(&mut connection)
        .await
        .unwrap();
    // One key at a time: the keys of a cluster lie in many slots.
    for key in keys {
        let _: () = redis::cmd("DEL")
            .arg(key)
            .query_async(&mut connection)
            .await
            .unwrap();
    }
}
