//! [`RedisRateLimits`]: Discord's per-route buckets and the global limit of
//! one bot, kept in Redis so that several REST proxies (or other processes
//! sending with the same token) stay within them together.

// discord: discord-api-docs topics/rate-limits.mdx (Header Format: the
// bucket hash is "non-inclusive of top-level resources in the path", so one
// route maps to one hash and the limit applies per hash and major
// parameter; Global Rate Limit: per bot, interaction endpoints exempt)

use std::collections::HashMap;
use std::fmt;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

use rda_http::ratelimit::{RateLimitHeaders, TooMany, TooManyKind};
use rda_http::route::{Major, Method, RouteKey, RouteKind};
use rda_store::StoreError;
use redis::Script;

use crate::{RedisStore, millis, reply, script, unavailable};

/// How long a request on a route whose bucket is unknown keeps the route to
/// itself. Its response normally ends this early; the limit only matters
/// when the process that sent it died before reporting it.
const LEARN: Duration = Duration::from_secs(10);

/// How often a request waiting for another one to learn a route's bucket
/// asks again.
const LEARN_POLL: Duration = Duration::from_millis(25);

/// How long Redis keeps a bucket after its window ended.
const BUCKET_SLACK: Duration = Duration::from_secs(60);

/// How long Redis keeps the learned route → bucket map after its last
/// update. Buckets of routes rarely change, so a day is short enough to
/// forget routes no longer used and long enough to never relearn hot ones.
const ROUTES_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);

/// The longest bucket hash kept; Discord's are much shorter.
const MAX_HASH: usize = 64;

/// `KEYS[1]` the bot's global limit hash, `[2]` its route map, `[3]` the
/// bucket (`KEYS[1]` again when the route has none). `ARGV[2]` the route,
/// `[3]` the bucket hash the caller knows (`''` unknown, `-` none), `[4]`
/// the global limit per second, `[5]` how long a learning request keeps the
/// route in ms, `[6]` the bucket key's slack in ms, `[7]` the route map's
/// lifetime in ms, `[8]` the learning poll in ms.
///
/// Returns `{0, 0}` when the request may go (its slots taken), `{1, ms}` to
/// ask again in `ms`, and `{2, hash}` when the route maps to another bucket
/// than the caller knows: ask again with that one.
static ACQUIRE: LazyLock<Script> = LazyLock::new(|| {
    script(
        r"
local t = now()
local route = ARGV[2]
local known = ARGV[3]
local mapped = redis.call('HGET', KEYS[2], route)
if mapped and mapped ~= known then return {2, mapped} end
local g = redis.call('HMGET', KEYS[1], 'start', 'used', 'closed')
local start = tonumber(g[1]) or 0
local used = tonumber(g[2]) or 0
local closed = tonumber(g[3]) or 0
if t < closed then return {1, closed - t} end
if t >= start + 1000 then
  start = t
  used = 0
end
if used >= tonumber(ARGV[4]) then return {1, start + 1000 - t} end
if known == '' then
  local learning = 'learn:' .. route
  local busy = tonumber(redis.call('HGET', KEYS[2], learning))
  if busy and busy > t then return {1, math.min(busy - t, tonumber(ARGV[8]))} end
  redis.call('HSET', KEYS[2], learning, t + tonumber(ARGV[5]))
  redis.call('PEXPIRE', KEYS[2], tonumber(ARGV[7]))
elseif known ~= '-' then
  local b = redis.call('HMGET', KEYS[3], 'limit', 'remaining', 'reset', 'window')
  local limit = tonumber(b[1])
  if limit then
    local remaining = tonumber(b[2]) or 0
    local reset = tonumber(b[3]) or 0
    if t >= reset then
      remaining = limit
      reset = t + (tonumber(b[4]) or 0)
    end
    if remaining <= 0 then return {1, reset - t} end
    redis.call('HSET', KEYS[3], 'remaining', remaining - 1, 'reset', reset)
    redis.call('PEXPIRE', KEYS[3], reset - t + tonumber(ARGV[6]))
  end
end
redis.call('HSET', KEYS[1], 'start', start, 'used', used + 1)
redis.call('PEXPIRE', KEYS[1], 60000)
return {0, 0}
",
    )
});

/// Keys as in [`ACQUIRE`]. `ARGV[2]` the route, `[3]` the bucket hash the
/// response named (`''` no rate limit headers, `-` headers without a
/// bucket), `[4]` the limit, `[5]` remaining, `[6]` reset after (ms), `[7]`
/// the 429's kind (`''`, `global` or `bucket`), `[8]` its retry after (ms),
/// `[9]` whether `KEYS[3]` is a bucket (`1`), `[10]` the bucket key's slack
/// in ms, `[11]` the route map's lifetime in ms.
static COMPLETE: LazyLock<Script> = LazyLock::new(|| {
    script(
        r"
local t = now()
local route = ARGV[2]
local hash = ARGV[3]
redis.call('HDEL', KEYS[2], 'learn:' .. route)
if hash ~= '' then
  redis.call('HSET', KEYS[2], route, hash)
  redis.call('PEXPIRE', KEYS[2], tonumber(ARGV[11]))
end
local slack = tonumber(ARGV[10])
if hash ~= '' and hash ~= '-' then
  local after = tonumber(ARGV[6])
  local b = redis.call('HMGET', KEYS[3], 'remaining', 'reset', 'window')
  local remaining = tonumber(b[1])
  local reset = tonumber(b[2]) or 0
  if remaining == nil or t >= reset then
    -- A new window: the response is the newest information.
    remaining = tonumber(ARGV[5])
    reset = t + after
  else
    -- Responses of one window arrive out of order: keep the most
    -- pessimistic view.
    remaining = math.min(remaining, tonumber(ARGV[5]))
    reset = math.max(reset, t + after)
  end
  local window = math.max(tonumber(b[3]) or 0, after)
  redis.call('HSET', KEYS[3], 'limit', ARGV[4], 'remaining', remaining, 'reset', reset, 'window', window)
  redis.call('PEXPIRE', KEYS[3], math.max(reset - t, 0) + slack)
end
local kind = ARGV[7]
local until_t = t + tonumber(ARGV[8])
if kind == 'global' then
  local closed = tonumber(redis.call('HGET', KEYS[1], 'closed')) or 0
  if until_t > closed then
    redis.call('HSET', KEYS[1], 'closed', until_t)
    redis.call('PEXPIRE', KEYS[1], until_t - t + 60000)
  end
elseif kind == 'bucket' and ARGV[9] == '1' then
  local b = redis.call('HMGET', KEYS[3], 'limit', 'reset', 'window')
  local reset = math.max(tonumber(b[2]) or 0, until_t)
  redis.call('HSET', KEYS[3], 'limit', tonumber(b[1]) or 1, 'remaining', 0, 'reset', reset, 'window', tonumber(b[3]) or 0)
  redis.call('PEXPIRE', KEYS[3], reset - t + slack)
end
return 0
",
    )
});

/// The answer of [`RedisRateLimits::acquire`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SharedGrant {
    /// Send the request now: its slots in the bucket and the global limit
    /// are taken.
    Go,
    /// Do not send yet; ask again after this long. Nothing was taken.
    Wait(Duration),
}

/// The rate limits of one bot, shared through Redis by every process that
/// sends with its token: the per-route buckets and the global limit.
///
/// This is what lets several `rda-proxy rest` instances run side by side
/// (active-active) without exceeding Discord's limits together. Each
/// process asks [`acquire`](Self::acquire) before it sends a request and
/// reports the response with [`complete`](Self::complete); both are one
/// atomic Lua script, so two processes never take the same slot.
///
/// # How the state is kept
///
/// - The **route map** learns which bucket hash each route (method and
///   path template) has from the `X-RateLimit-Bucket` header. While a
///   route's bucket is unknown, only one request on it (across all
///   processes) is in flight; the others wait for its response, as a
///   single client does.
/// - Each **bucket** is kept per hash and major parameter (channel, guild
///   or webhook), with Discord's limit, the remaining requests and when the
///   window resets. Responses of one window may arrive out of order, so the
///   lowest remaining count and the latest reset win. A 429 of the bucket
///   (or a shared resource) closes it until its `Retry-After`.
/// - The **global limit** is a one-second window starting at its first
///   request, like the in-process limiter. A global 429 closes it for every
///   process until its `Retry-After`. Only ordinary bot routes count;
///   interaction, webhook-token and OAuth2 routes are not limited here at
///   all and [`acquire`](Self::acquire) answers [`SharedGrant::Go`] without
///   a round trip.
///
/// Time is the server's (`TIME`), or the store's test clock, so processes
/// with skewed clocks agree on when windows end. All keys of one bot share
/// a hash tag, so the scripts work on Redis Cluster; buckets expire a
/// minute after their window, the route map a day after its last update.
///
/// The limiter does not order requests: the in-process limiter in front of
/// it keeps each process's priorities and per-route order. A process that
/// cannot reach Redis gets a [`StoreError`] and decides itself how to go on
/// (the proxy falls back to a share of the global limit).
///
/// # Examples
///
/// ```no_run
/// # async fn demo() -> Result<(), Box<dyn std::error::Error>> {
/// use rda_http::route::{Method, Route};
/// use rda_redis::{RedisRateLimits, RedisStore, SharedGrant};
///
/// let store = RedisStore::connect("redis://127.0.0.1:6379").await?;
/// let limits = RedisRateLimits::new(store, "bot-1", 50);
/// let route = Route::recognize(Method::Get, "/channels/1/messages").unwrap();
/// match limits.acquire(route.key(), route.kind()).await? {
///     SharedGrant::Go => { /* send, then report the response */ }
///     SharedGrant::Wait(wait) => println!("ask again in {wait:?}"),
///     _ => {}
/// }
/// # Ok(()) }
/// ```
pub struct RedisRateLimits {
    store: RedisStore,
    /// `<prefix>{rl:<bot>}:`, the start of every key of this bot.
    base: Box<str>,
    global_limit: u32,
    /// The route map as far as this process has seen it, so most calls name
    /// the right bucket key at once. Bounded by the number of route
    /// templates.
    routes: Mutex<HashMap<(Method, &'static str), Box<str>>>,
}

impl RedisRateLimits {
    /// The shared limits of the bot `bot` in `store`, allowing
    /// `global_per_second` ordinary requests per second across all
    /// processes.
    ///
    /// `bot` names the bot in keys: every process sending with the same
    /// token must use the same name, and different tokens different names.
    /// Never pass the token itself; a keyed hash of it (as `rda-proxy`
    /// uses) or the application ID are good names.
    ///
    /// # Panics
    ///
    /// Panics when `bot` contains `{` or `}`: the name is part of the keys'
    /// hash tag, which a brace would change.
    pub fn new(store: RedisStore, bot: &str, global_per_second: u32) -> Self {
        assert!(
            !bot.contains(['{', '}']),
            "a bot name for shared rate limits must not contain `{{` or `}}`; got `{bot}`"
        );
        let base = format!("{}{{rl:{bot}}}:", store.prefix()).into_boxed_str();
        Self {
            store,
            base,
            global_limit: global_per_second.max(1),
            routes: Mutex::new(HashMap::new()),
        }
    }

    /// The start of every Redis key of this bot (with the store prefix).
    pub fn key_prefix(&self) -> &str {
        &self.base
    }

    /// Asks whether a request on the route `key` of kind `kind` may go now.
    ///
    /// On [`SharedGrant::Go`] the request's slot in its bucket and in the
    /// global limit are taken; send it and report the response with
    /// [`complete`](Self::complete), also when it failed. On
    /// [`SharedGrant::Wait`] nothing was taken: wait and ask again.
    /// Requests that are not ordinary bot requests (interactions, webhook
    /// tokens, OAuth2) always get [`SharedGrant::Go`] without a round trip.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when Redis cannot be reached or
    /// answers with something unexpected.
    pub async fn acquire(&self, key: RouteKey, kind: RouteKind) -> Result<SharedGrant, StoreError> {
        if kind != RouteKind::Standard {
            return Ok(SharedGrant::Go);
        }
        let route = route_field(key);
        let mut known = self.known(key);
        // The route map can change between the read and the script; a
        // second answer naming yet another bucket is followed once more.
        for _ in 0..3 {
            let bucket = self.bucket_key(known.as_deref(), key.major);
            let reply = ACQUIRE
                .key(self.global_key())
                .key(self.routes_key())
                .key(bucket.unwrap_or_else(|| self.global_key()))
                .arg(self.store.now_arg())
                .arg(&route)
                .arg(known.as_deref().unwrap_or(""))
                .arg(self.global_limit)
                .arg(millis(LEARN))
                .arg(millis(BUCKET_SLACK))
                .arg(millis(ROUTES_LIFETIME))
                .arg(millis(LEARN_POLL))
                .invoke_async(&mut self.store.connection())
                .await
                .map_err(unavailable)?;
            let mut reply = reply::array(reply, "rate limit acquire")?.into_iter();
            let (Some(status), Some(value)) = (reply.next(), reply.next()) else {
                return Err(crate::corrupt("rate limit acquire"));
            };
            match reply::int(&status, "rate limit acquire")? {
                0 => return Ok(SharedGrant::Go),
                1 => {
                    let wait = reply::int(&value, "rate limit acquire")?;
                    let wait = u64::try_from(wait.max(1)).unwrap_or(1);
                    return Ok(SharedGrant::Wait(Duration::from_millis(wait)));
                }
                _ => {
                    let hash = reply::text(value, "rate limit acquire")?;
                    self.remember(key, &hash);
                    known = Some(hash.into_boxed_str());
                }
            }
        }
        // The map kept changing under us: let the caller try again soon.
        Ok(SharedGrant::Wait(LEARN_POLL))
    }

    /// Reports the response to a request that [`acquire`](Self::acquire)
    /// let go: its rate limit headers (`None` when it had none, such as a
    /// network error or a 5xx) and, for a 429, its classification.
    ///
    /// Learns the route's bucket, updates the bucket's remaining requests
    /// and reset, closes the bucket or the global limit after a 429, and
    /// lets the next request on a route that was being learned go.
    /// Non-standard routes are not tracked and return at once.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when Redis cannot be reached.
    pub async fn complete(
        &self,
        key: RouteKey,
        kind: RouteKind,
        headers: Option<&RateLimitHeaders>,
        too_many: Option<TooMany>,
    ) -> Result<(), StoreError> {
        if kind != RouteKind::Standard {
            return Ok(());
        }
        let hash = headers.map(|headers| usable_hash(headers.bucket.as_deref()));
        if let Some(hash) = &hash {
            self.remember(key, hash);
        }
        // A 429 without headers closes the bucket the route is known to have.
        let bucket_hash = hash.as_deref().map(Box::from).or_else(|| self.known(key));
        let bucket = self.bucket_key(bucket_hash.as_deref(), key.major);
        let (kind_arg, retry) = match too_many {
            Some(TooMany {
                kind: TooManyKind::Global,
                retry_after,
                ..
            }) => ("global", retry_after),
            Some(TooMany {
                kind: TooManyKind::Bucket | TooManyKind::Shared,
                retry_after,
                ..
            }) => ("bucket", retry_after),
            _ => ("", Duration::ZERO),
        };
        let _: redis::Value = COMPLETE
            .key(self.global_key())
            .key(self.routes_key())
            .key(bucket.clone().unwrap_or_else(|| self.global_key()))
            .arg(self.store.now_arg())
            .arg(route_field(key))
            .arg(hash.as_deref().unwrap_or(""))
            .arg(headers.map_or(0, |headers| headers.limit))
            .arg(headers.map_or(0, |headers| headers.remaining))
            .arg(headers.map_or(0, |headers| millis(headers.reset_after)))
            .arg(kind_arg)
            .arg(millis(retry))
            .arg(if bucket.is_some() { "1" } else { "0" })
            .arg(millis(BUCKET_SLACK))
            .arg(millis(ROUTES_LIFETIME))
            .invoke_async(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        Ok(())
    }

    fn global_key(&self) -> String {
        format!("{}global", self.base)
    }

    fn routes_key(&self) -> String {
        format!("{}routes", self.base)
    }

    /// The key of the bucket `hash` for `major`; `None` when the route has
    /// no bucket, its bucket is unknown, or the major parameter is not one
    /// processes agree on.
    fn bucket_key(&self, hash: Option<&str>, major: Major) -> Option<String> {
        let hash = hash.filter(|hash| !hash.is_empty() && *hash != "-")?;
        let major = match major {
            Major::None => "-".to_owned(),
            Major::Channel(id) => format!("c{id}"),
            Major::Guild(id) => format!("g{id}"),
            // Bot-authorized webhook routes carry no token hash; one with a
            // token (a per-process hash) is never a standard route anyway.
            Major::Webhook(id, 0) => format!("w{id}"),
            _ => return None,
        };
        Some(format!("{}b:{hash}:{major}", self.base))
    }

    /// The bucket hash this process last saw for the route.
    fn known(&self, key: RouteKey) -> Option<Box<str>> {
        self.routes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(key.method, key.template))
            .cloned()
    }

    fn remember(&self, key: RouteKey, hash: &str) {
        self.routes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((key.method, key.template), hash.into());
    }
}

impl fmt::Debug for RedisRateLimits {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedisRateLimits")
            .field("keys", &self.base)
            .field("global_limit", &self.global_limit)
            .finish_non_exhaustive()
    }
}

/// The route map's field of a route: method and path template.
fn route_field(key: RouteKey) -> String {
    format!("{} {}", key.method, key.template)
}

/// The bucket hash as stored: `-` for a response without one, and also for
/// a hash that could not be part of a key (a brace would change the key's
/// hash tag; an absurdly long one is not Discord's).
fn usable_hash(hash: Option<&str>) -> String {
    match hash {
        Some(hash)
            if !hash.is_empty()
                && hash.len() <= MAX_HASH
                && !hash.contains(['{', '}', ' '])
                && hash != "-" =>
        {
            hash.to_owned()
        }
        _ => "-".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_hashes_that_fit_a_key_are_kept() {
        assert_eq!(usable_hash(Some("abcd1234")), "abcd1234");
        assert_eq!(usable_hash(None), "-");
        assert_eq!(usable_hash(Some("")), "-");
        assert_eq!(usable_hash(Some("a{b}")), "-");
        assert_eq!(usable_hash(Some(&"x".repeat(65))), "-");
    }

    #[test]
    fn route_fields_name_method_and_template() {
        let key = RouteKey::new(
            Method::Post,
            "/channels/{channel_id}/messages",
            Major::Channel(1),
        );
        assert_eq!(route_field(key), "POST /channels/{channel_id}/messages");
    }
}
