//! [`Kv`] on Redis: one hash per entry (`v` value, `ver` version, `exp`
//! expiry), versions from one counter, all under the hash tag `{kv}`.

use std::sync::LazyLock;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::Wall;
use rda_store::{Expect, Kv, KvEntry, StoreError};
use redis::{Script, Value};

use crate::{RedisStore, SLACK, corrupt, millis, reply, script, script_ttl, unavailable};

/// `KEYS[1]` entry. Returns nil, or `{value, version, expiry or ''}`.
static GET: LazyLock<Script> = LazyLock::new(|| {
    script(
        r"
local h = redis.call('HMGET', KEYS[1], 'v', 'ver', 'exp')
if not h[1] then return nil end
if h[3] ~= '' and tonumber(h[3]) <= now() then return nil end
return h
",
    )
});

/// `KEYS[1]` entry, `KEYS[2]` version counter; `ARGV[2]` value, `ARGV[3]`
/// TTL in ms or '', `ARGV[4]` 'any' | 'absent' | 'version', `ARGV[5]` the
/// expected version, `ARGV[6]` the slack in ms. Returns the new version,
/// or -1 when the expectation does not hold.
static PUT: LazyLock<Script> = LazyLock::new(|| {
    script(
        r"
local t = now()
local h = redis.call('HMGET', KEYS[1], 'ver', 'exp')
local live = h[1] and (h[2] == '' or tonumber(h[2]) > t)
if ARGV[4] == 'absent' and live then return -1 end
if ARGV[4] == 'version' and not (live and h[1] == ARGV[5]) then return -1 end
local version = redis.call('INCR', KEYS[2])
local exp = ''
if ARGV[3] ~= '' then exp = tostring(t + tonumber(ARGV[3])) end
redis.call('DEL', KEYS[1])
redis.call('HSET', KEYS[1], 'v', ARGV[2], 'ver', version, 'exp', exp)
if ARGV[3] ~= '' then
  redis.call('PEXPIRE', KEYS[1], tonumber(ARGV[3]) + tonumber(ARGV[6]))
end
return version
",
    )
});

/// `KEYS[1]` entry; `ARGV[2]` 'any' | 'absent' | 'version', `ARGV[3]` the
/// expected version. Returns 1 when a live entry was deleted, 0 when there
/// was none, -1 when the expectation does not hold.
static DELETE: LazyLock<Script> = LazyLock::new(|| {
    script(
        r"
local h = redis.call('HMGET', KEYS[1], 'ver', 'exp')
local live = h[1] and (h[2] == '' or tonumber(h[2]) > now())
if ARGV[2] == 'absent' and live then return -1 end
if ARGV[2] == 'version' and not (live and h[1] == ARGV[3]) then return -1 end
redis.call('DEL', KEYS[1])
if live then return 1 end
return 0
",
    )
});

impl RedisStore {
    fn kv_key(&self, key: &str) -> String {
        format!("{}{{kv}}:k:{key}", self.prefix())
    }

    fn kv_counter(&self) -> String {
        format!("{}{{kv}}:version", self.prefix())
    }
}

/// The script arguments of an [`Expect`]: its kind and version.
fn expect_args(expect: Expect) -> (&'static str, u64) {
    match expect {
        Expect::Any => ("any", 0),
        Expect::Absent => ("absent", 0),
        Expect::Version(version) => ("version", version),
    }
}

fn conflict(what: &str, key: &str) -> StoreError {
    StoreError::conflict(format!(
        "the {what} of `{key}` did not find what it expected"
    ))
}

impl Kv for RedisStore {
    fn now(&self) -> BoxFuture<'_, Result<Wall, StoreError>> {
        Box::pin(RedisStore::now(self))
    }

    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<KvEntry>, StoreError>> {
        Box::pin(async move {
            let value: Value = GET
                .key(self.kv_key(key))
                .arg(self.now_arg())
                .invoke_async(&mut self.connection())
                .await
                .map_err(unavailable)?;
            if value == Value::Nil {
                return Ok(None);
            }
            let mut fields = reply::array(value, "kv get")?.into_iter();
            let (Some(value), Some(version), Some(expiry)) =
                (fields.next(), fields.next(), fields.next())
            else {
                return Err(corrupt("kv get"));
            };
            let version =
                u64::try_from(reply::int(&version, "kv get")?).map_err(|_| corrupt("kv get"))?;
            let expiry = reply::text(expiry, "kv get")?;
            let expires_at = match expiry.as_str() {
                "" => None,
                millis => Some(Wall::from_unix_millis(
                    millis.parse().map_err(|_| corrupt("kv get"))?,
                )),
            };
            Ok(Some(KvEntry::new(
                reply::bytes(value, "kv get")?,
                version,
                expires_at,
            )))
        })
    }

    fn put<'a>(
        &'a self,
        key: &'a str,
        value: Vec<u8>,
        ttl: Option<Duration>,
        expect: Expect,
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            let (kind, version) = expect_args(expect);
            let ttl = ttl
                .map(|ttl| script_ttl(ttl).to_string())
                .unwrap_or_default();
            let written: i64 = PUT
                .key(self.kv_key(key))
                .key(self.kv_counter())
                .arg(self.now_arg())
                .arg(value)
                .arg(ttl)
                .arg(kind)
                .arg(version)
                .arg(millis(SLACK))
                .invoke_async(&mut self.connection())
                .await
                .map_err(unavailable)?;
            u64::try_from(written).map_err(|_| conflict("write", key))
        })
    }

    fn delete<'a>(
        &'a self,
        key: &'a str,
        expect: Expect,
    ) -> BoxFuture<'a, Result<bool, StoreError>> {
        Box::pin(async move {
            let (kind, version) = expect_args(expect);
            let deleted: i64 = DELETE
                .key(self.kv_key(key))
                .arg(self.now_arg())
                .arg(kind)
                .arg(version)
                .invoke_async(&mut self.connection())
                .await
                .map_err(unavailable)?;
            match deleted {
                -1 => Err(conflict("delete", key)),
                deleted => Ok(deleted == 1),
            }
        })
    }
}
