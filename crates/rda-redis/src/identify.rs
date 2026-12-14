//! [`IdentifyQueue`] on Redis, for shards of one bot spread over several
//! processes.

use std::fmt;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::Clock;
use rda_store::identify::{IDENTIFY_INTERVAL, IdentifyError, IdentifyQueue};
use redis::Script;

use crate::{RedisStore, corrupt, millis, reply, script, unavailable};

/// How often a waiter that is not first in line asks again.
const POLL: Duration = Duration::from_millis(500);

/// A waiter that has not asked for this long has given up its place.
const STALE: Duration = Duration::from_secs(5);

/// `KEYS[1]` the bucket base; `ARGV[2]` the waiter's ticket or '' for a
/// new one, `[3]` interval ms, `[4]` stale ms, `[5]` poll ms. Returns
/// `{ticket, wait ms}`: a wait of 0 grants the permit.
static ACQUIRE: LazyLock<Script> = LazyLock::new(|| {
    script(
        r"
local b = KEYS[1]
local t = now()
local line, seen = b .. ':line', b .. ':seen'
local ticket = ARGV[2]
if ticket == '' then ticket = tostring(redis.call('INCR', b .. ':seq')) end
-- Also puts back a waiter that was dropped as stale, at its old place.
redis.call('ZADD', line, 'NX', ticket, ticket)
redis.call('HSET', seen, ticket, t)
while true do
  local head = redis.call('ZRANGE', line, 0, 0)[1]
  if head == ticket then break end
  local last = tonumber(redis.call('HGET', seen, head) or 0)
  if last + tonumber(ARGV[4]) >= t then return {tonumber(ticket), tonumber(ARGV[5])} end
  redis.call('ZREM', line, head)
  redis.call('HDEL', seen, head)
end
local open = tonumber(redis.call('GET', b .. ':open') or 0)
if t < open then return {tonumber(ticket), open - t} end
redis.call('SET', b .. ':open', t + tonumber(ARGV[3]), 'PX', tonumber(ARGV[3]) * 2)
redis.call('ZREM', line, ticket)
redis.call('HDEL', seen, ticket)
return {tonumber(ticket), 0}
",
    )
});

/// An [`IdentifyQueue`] shared through Redis: shards of one bot in several
/// processes identify at most once per bucket every five seconds between
/// them, in the order they asked.
///
/// Every process must use the same `max_concurrency` (from Discord's
/// `GET /gateway/bot`) and a store with the same prefix.
///
/// A waiter asks the server again every half second while others are
/// ahead of it. Dropping the future of [`acquire`](IdentifyQueue::acquire)
/// gives up its place after at most five seconds, when the server notices
/// it stopped asking.
#[derive(Clone)]
pub struct RedisIdentifyQueue {
    store: RedisStore,
    clock: Arc<dyn Clock>,
    buckets: u16,
}

impl RedisIdentifyQueue {
    /// A queue for a bot with `max_concurrency` identify buckets (at least
    /// one), waiting on `clock`.
    pub fn new(store: RedisStore, clock: Arc<dyn Clock>, max_concurrency: u16) -> Self {
        Self {
            store,
            clock,
            buckets: max_concurrency.max(1),
        }
    }

    /// One turn: the waiter's ticket and how long it has to wait (zero
    /// when it may identify now).
    async fn ask(
        &self,
        bucket: u32,
        ticket: Option<u64>,
    ) -> Result<(u64, Duration), IdentifyError> {
        let what = "identify";
        let base = format!("{}{{identify:{bucket}}}", self.store.prefix());
        let reply = ACQUIRE
            .key(base)
            .arg(self.store.now_arg())
            .arg(ticket.map(|ticket| ticket.to_string()).unwrap_or_default())
            .arg(millis(IDENTIFY_INTERVAL))
            .arg(millis(STALE))
            .arg(millis(POLL))
            .invoke_async(&mut self.store.connection())
            .await
            .map_err(|error| IdentifyError::new(unavailable(error).to_string()))?;
        let fields =
            reply::array(reply, what).map_err(|error| IdentifyError::new(error.to_string()))?;
        let parse = |value: &redis::Value| {
            reply::int(value, what)
                .and_then(|n| u64::try_from(n).map_err(|_| corrupt(what)))
                .map_err(|error| IdentifyError::new(error.to_string()))
        };
        let [ticket, wait] = fields.as_slice() else {
            return Err(IdentifyError::new(corrupt(what).to_string()));
        };
        Ok((parse(ticket)?, Duration::from_millis(parse(wait)?)))
    }
}

impl IdentifyQueue for RedisIdentifyQueue {
    fn acquire(&self, shard: u32) -> BoxFuture<'_, Result<(), IdentifyError>> {
        Box::pin(async move {
            // discord: discord-api-docs developers/events/gateway.mdx,
            // "Max Concurrency": rate_limit_key = shard_id % max_concurrency.
            let bucket = shard % u32::from(self.buckets);
            let mut ticket = None;
            loop {
                let (mine, wait) = self.ask(bucket, ticket).await?;
                if wait.is_zero() {
                    return Ok(());
                }
                ticket = Some(mine);
                self.clock.sleep(wait.min(POLL)).await;
            }
        })
    }
}

impl fmt::Debug for RedisIdentifyQueue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedisIdentifyQueue")
            .field("store", &self.store)
            .field("buckets", &self.buckets)
            .finish_non_exhaustive()
    }
}
