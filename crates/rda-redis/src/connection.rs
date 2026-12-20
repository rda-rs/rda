//! The connection a store sends its commands on: to one server, or to a
//! Redis Cluster (feature `cluster`).
//!
//! On a cluster every command goes to the primary that owns its key's
//! slot. Scripts and multi-key commands name keys of one hash tag, so each
//! runs on one node. Pipelines are the exception: the store batches
//! commands on keys of different slots (the streams of several broker
//! partitions, a guild's projection and the channel index) into one round
//! trip, which a cluster connection refuses. [`Connection`] splits such a
//! pipeline into one per slot, sends them at once and puts the replies
//! back in order. Such a pipeline was never atomic, so splitting it
//! changes nothing callers rely on.

use redis::aio::{ConnectionLike, ConnectionManager};
use redis::{Cmd, Pipeline, RedisFuture, Value};

/// A connection to one server or to a cluster. Cheap to clone: clones
/// share the underlying connections, and both kinds reconnect by
/// themselves.
#[derive(Clone)]
pub(crate) enum Connection {
    /// One server (or a primary with replicas behind a proxy).
    Single(ConnectionManager),
    /// A Redis Cluster.
    #[cfg(feature = "cluster")]
    Cluster(redis::cluster_async::ClusterConnection),
}

impl Connection {
    /// Whether this is a cluster connection.
    pub(crate) fn is_cluster(&self) -> bool {
        match self {
            Self::Single(_) => false,
            #[cfg(feature = "cluster")]
            Self::Cluster(_) => true,
        }
    }
}

impl ConnectionLike for Connection {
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
            Self::Cluster(connection) => {
                // A transaction must stay one; the store only sends
                // transactions on keys of one slot.
                if pipeline.is_transaction() || offset != 0 || count != pipeline.len() {
                    return connection.req_packed_commands(pipeline, offset, count);
                }
                Box::pin(cluster::split(connection.clone(), pipeline))
            }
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

#[cfg(feature = "cluster")]
mod cluster {
    use std::future::{Future, poll_fn};
    use std::pin::Pin;
    use std::task::Poll;

    use redis::aio::ConnectionLike;
    use redis::cluster_async::ClusterConnection;
    use redis::cluster_routing::Slot;
    use redis::{Arg, Cmd, ErrorKind, Pipeline, RedisError, RedisResult, Value};

    /// The commands of a pipeline that go to one slot, and where their
    /// replies belong in the whole pipeline's.
    struct Group {
        /// `None` while the group holds only keyless commands, which may go
        /// anywhere.
        slot: Option<Slot>,
        pipeline: Pipeline,
        positions: Vec<usize>,
    }

    /// Sends `pipeline` as one pipeline per slot (of each command's first
    /// key), all at once, and returns the replies in the order of its
    /// commands.
    pub(super) async fn split(
        mut connection: ClusterConnection,
        pipeline: &Pipeline,
    ) -> RedisResult<Vec<Value>> {
        let groups = group(pipeline);
        if groups.len() <= 1 {
            return connection
                .req_packed_commands(pipeline, 0, pipeline.len())
                .await;
        }
        let sends = groups.iter().map(|group| {
            let mut connection = connection.clone();
            let pipeline = &group.pipeline;
            async move {
                connection
                    .req_packed_commands(pipeline, 0, pipeline.len())
                    .await
            }
        });
        let replies = join_all(sends.collect()).await;
        let mut out = vec![Value::Nil; pipeline.len()];
        for (group, reply) in groups.iter().zip(replies) {
            let reply = reply?;
            if reply.len() != group.positions.len() {
                return Err(RedisError::from((
                    ErrorKind::Client,
                    "a cluster node answered a pipeline with the wrong number of replies",
                )));
            }
            for (&position, value) in group.positions.iter().zip(reply) {
                if let Some(slot) = out.get_mut(position) {
                    *slot = value;
                }
            }
        }
        Ok(out)
    }

    /// Groups the commands of `pipeline` by the slot of their first key.
    fn group(pipeline: &Pipeline) -> Vec<Group> {
        let mut groups: Vec<Group> = Vec::new();
        for (position, cmd) in pipeline.cmd_iter().enumerate() {
            let slot = key(cmd).map(Slot::for_key);
            let found = match slot {
                None => (!groups.is_empty()).then_some(0),
                Some(slot) => groups
                    .iter()
                    .position(|group| group.slot == Some(slot))
                    .or_else(|| groups.iter().position(|group| group.slot.is_none())),
            };
            let index = found.unwrap_or_else(|| {
                groups.push(Group {
                    slot,
                    pipeline: Pipeline::new(),
                    positions: Vec::new(),
                });
                groups.len() - 1
            });
            if let Some(group) = groups.get_mut(index) {
                group.slot = group.slot.or(slot);
                group.pipeline.add_command(cmd.clone());
                group.positions.push(position);
            }
        }
        groups
    }

    /// The first key of `cmd`, for the commands the store pipelines: the
    /// first stream of a stream read, the first key of a script, the key
    /// after the subcommand of `XGROUP` and `XINFO`, else the first
    /// argument. `None` for commands without arguments.
    fn key(cmd: &Cmd) -> Option<&[u8]> {
        let args: Vec<&[u8]> = cmd
            .args_iter()
            .filter_map(|arg| match arg {
                Arg::Simple(arg) => Some(arg),
                _ => None,
            })
            .collect();
        let name = args.first()?.to_ascii_uppercase();
        let at = match name.as_slice() {
            b"XREAD" | b"XREADGROUP" => {
                args.iter()
                    .position(|arg| arg.eq_ignore_ascii_case(b"STREAMS"))?
                    + 1
            }
            b"EVAL" | b"EVALSHA" | b"EVAL_RO" | b"EVALSHA_RO" | b"FCALL" | b"FCALL_RO" => {
                let keys = std::str::from_utf8(args.get(2)?).ok()?;
                if keys.parse::<u64>().ok()? == 0 {
                    return None;
                }
                3
            }
            b"XGROUP" | b"XINFO" => 2,
            _ => 1,
        };
        args.get(at).copied()
    }

    /// Runs `futures` concurrently and returns their outputs in order.
    async fn join_all<F: Future>(futures: Vec<F>) -> Vec<F::Output> {
        let mut futures: Vec<Pin<Box<F>>> = futures.into_iter().map(Box::pin).collect();
        let mut outputs: Vec<Option<F::Output>> = futures.iter().map(|_| None).collect();
        poll_fn(|cx| {
            let mut done = true;
            for (future, output) in futures.iter_mut().zip(outputs.iter_mut()) {
                if output.is_none() {
                    match future.as_mut().poll(cx) {
                        Poll::Ready(value) => *output = Some(value),
                        Poll::Pending => done = false,
                    }
                }
            }
            if done { Poll::Ready(()) } else { Poll::Pending }
        })
        .await;
        outputs.into_iter().flatten().collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn commands_are_grouped_by_the_slot_of_their_first_key() {
            let mut pipeline = redis::pipe();
            pipeline
                .cmd("XADD")
                .arg("rda:{broker:0}:events")
                .cmd("TIME")
                .cmd("XADD")
                .arg("rda:{broker:1}:events")
                .cmd("SET")
                .arg("rda:{broker:0}:seen:x");
            let groups = group(&pipeline);
            assert_eq!(groups.len(), 2);
            assert_eq!(groups[0].positions, [0, 1, 3]);
            assert_eq!(groups[1].positions, [2]);
        }

        #[test]
        fn stream_reads_and_scripts_are_grouped_by_their_keys() {
            let mut pipeline = redis::pipe();
            for stream in ["{broker:0}:events", "{broker:1}:events"] {
                pipeline
                    .cmd("XREADGROUP")
                    .arg("GROUP")
                    .arg("bot")
                    .arg("a")
                    .arg("COUNT")
                    .arg(10)
                    .arg("STREAMS")
                    .arg(stream)
                    .arg(">");
            }
            pipeline
                .cmd("EVALSHA")
                .arg("sha")
                .arg(1)
                .arg("{broker:1}:x");
            pipeline.cmd("XINFO").arg("GROUPS").arg("{broker:0}:events");
            let groups = group(&pipeline);
            assert_eq!(groups.len(), 2);
            assert_eq!(groups[0].positions, [0, 3]);
            assert_eq!(groups[1].positions, [1, 2]);
        }

        #[test]
        fn keyless_commands_first_join_the_next_keyed_group() {
            let mut pipeline = redis::pipe();
            pipeline
                .cmd("TIME")
                .cmd("GET")
                .arg("a{x}")
                .cmd("GET")
                .arg("b{x}");
            let groups = group(&pipeline);
            assert_eq!(groups.len(), 1);
            assert_eq!(groups[0].slot, Some(Slot::for_key("x")));
        }
    }
}
