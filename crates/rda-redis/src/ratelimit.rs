//! [`SharedCounters`] on Redis: the invalid request count of one IP
//! address, shared by every process that sends from it.

// discord: discord-api-docs topics/rate-limits.mdx (Invalid Request Limit:
// 10,000 per 10 minutes per IP address)

use std::fmt;
use std::sync::LazyLock;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_http::ratelimit::{SharedCounters, SharedCountersError};
use redis::Script;

use crate::{RedisStore, SLACK, millis, reply, script, unavailable};

/// The window Discord's invalid request limit uses.
const WINDOW: Duration = Duration::from_secs(600);

/// The window is counted in slots of this length, like the local counter.
const SLOT: Duration = Duration::from_secs(10);

/// `KEYS[1]` the counter hash (field = slot number, value = count);
/// `ARGV[2]` requests to add (0 only reads), `[3]` slot length in ms,
/// `[4]` slots per window, `[5]` key lifetime in ms. Adds to the current
/// slot, drops slots that left the window and returns the sum of the rest.
static ADD: LazyLock<Script> = LazyLock::new(|| {
    script(
        r"
local slot = math.floor(now() / tonumber(ARGV[3]))
local oldest = slot - tonumber(ARGV[4]) + 1
local add = tonumber(ARGV[2])
if add > 0 then
  redis.call('HINCRBY', KEYS[1], slot, add)
  redis.call('PEXPIRE', KEYS[1], tonumber(ARGV[5]))
end
local total = 0
local fields = redis.call('HGETALL', KEYS[1])
for i = 1, #fields, 2 do
  if tonumber(fields[i]) < oldest then
    redis.call('HDEL', KEYS[1], fields[i])
  else
    total = total + tonumber(fields[i + 1])
  end
end
return total
",
    )
});

/// The invalid request counter of one IP address, kept in Redis so that
/// every process sending from that address adds to the same count.
///
/// Discord counts invalid requests (401, 403 and most 429 responses) per
/// IP address over ten minutes and Cloudflare blocks an address that makes
/// too many. Processes behind one address, such as several REST proxies or
/// bot processes sharing a NAT gateway, share one counter by using the same
/// store [prefix](crate::RedisStoreBuilder::prefix) and the same `name`;
/// processes behind different addresses use different names.
///
/// The count is a sliding ten-minute window of ten-second slots, the same
/// window as [`InvalidRequests`](rda_http::ratelimit::InvalidRequests): a
/// request leaves it between 590 and 600 seconds after it was made. Slots
/// are timed by the server's clock (or the store's test clock), so
/// processes with skewed clocks agree. The whole window is one hash, so it
/// works on Redis Cluster; it expires ten minutes after the last invalid
/// request.
///
/// # Examples
///
/// ```no_run
/// # async fn demo() -> Result<(), Box<dyn std::error::Error>> {
/// use rda_http::ratelimit::SharedCounters;
/// use rda_redis::{RedisSharedCounters, RedisStore};
///
/// let store = RedisStore::connect("redis://127.0.0.1:6379").await?;
/// let counters = RedisSharedCounters::new(store, "egress-1");
/// let total = counters.add_invalid(1).await?;
/// println!("{total} invalid requests from this address in ten minutes");
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct RedisSharedCounters {
    store: RedisStore,
    key: Box<str>,
}

impl RedisSharedCounters {
    /// The counter `name` in `store`. Processes that send from the same IP
    /// address use the same name (for example the address itself, or the
    /// name of the NAT gateway); the name only has to be unique among the
    /// counters of one store prefix.
    ///
    /// # Panics
    ///
    /// Panics when `name` contains `{` or `}`: the name is part of the
    /// key's hash tag, which a brace would change.
    pub fn new(store: RedisStore, name: &str) -> Self {
        assert!(
            !name.contains(['{', '}']),
            "a shared counter name must not contain `{{` or `}}`; got `{name}`"
        );
        let key = format!("{}{{invalid:{name}}}", store.prefix()).into_boxed_str();
        Self { store, key }
    }

    /// The counter's Redis key (with the store prefix).
    pub fn key(&self) -> &str {
        &self.key
    }

    async fn add(&self, count: u32) -> Result<u32, SharedCountersError> {
        let slots = WINDOW.as_millis() / SLOT.as_millis();
        let total = ADD
            .key(&*self.key)
            .arg(self.store.now_arg())
            .arg(count)
            .arg(millis(SLOT))
            .arg(u64::try_from(slots).unwrap_or(u64::MAX))
            .arg(millis(WINDOW + SLACK))
            .invoke_async(&mut self.store.connection())
            .await
            .map_err(|error| SharedCountersError::new(unavailable(error)))?;
        let total =
            reply::int(&total, "invalid request count").map_err(SharedCountersError::new)?;
        // Never negative; a count past `u32::MAX` is far past any limit.
        Ok(u32::try_from(total.max(0)).unwrap_or(u32::MAX))
    }
}

impl SharedCounters for RedisSharedCounters {
    fn add_invalid(&self, count: u32) -> BoxFuture<'_, Result<u32, SharedCountersError>> {
        Box::pin(self.add(count))
    }
}

impl fmt::Debug for RedisSharedCounters {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedisSharedCounters")
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}
