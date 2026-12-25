//! [`Kv`] on Redis: one hash per entry (`v` value, `ver` version, `exp`
//! expiry, `w` the ID of the write), versions from one counter, all under
//! the hash tag `{kv}`.
//!
//! The cluster client sends a script again when its reply was lost, which
//! may run it twice. A conditional write would then find its own result
//! instead of what it expected, so each write has an ID by which the second
//! run knows it.

use std::hash::{BuildHasher as _, RandomState};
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
/// expected version, `ARGV[6]` the slack in ms, `ARGV[7]` the ID of the
/// write. Returns the new version, or -1 when the expectation does not
/// hold.
static PUT: LazyLock<Script> = LazyLock::new(|| {
    script(
        r"
local t = now()
local h = redis.call('HMGET', KEYS[1], 'ver', 'exp', 'w')
if h[1] and h[3] == ARGV[7] then return tonumber(h[1]) end
local live = h[1] and (h[2] == '' or tonumber(h[2]) > t)
if ARGV[4] == 'absent' and live then return -1 end
if ARGV[4] == 'version' and not (live and h[1] == ARGV[5]) then return -1 end
local version = redis.call('INCR', KEYS[2])
local exp = ''
if ARGV[3] ~= '' then exp = tostring(t + tonumber(ARGV[3])) end
redis.call('DEL', KEYS[1])
redis.call('HSET', KEYS[1], 'v', ARGV[2], 'ver', version, 'exp', exp, 'w', ARGV[7])
if ARGV[3] ~= '' then
  redis.call('PEXPIRE', KEYS[1], tonumber(ARGV[3]) + tonumber(ARGV[6]))
end
return version
",
    )
});

/// `KEYS[1]` entry, `KEYS[2]` the result of this delete, kept for a second
/// run of it; `ARGV[2]` 'any' | 'absent' | 'version', `ARGV[3]` the
/// expected version, `ARGV[4]` how long to keep the result in ms, or ''
/// when the script is never sent again. Returns 1 when a live entry was
/// deleted, 0 when there was none, -1 when the expectation does not hold.
static DELETE: LazyLock<Script> = LazyLock::new(|| {
    script(
        r"
if ARGV[4] ~= '' then
  local done = redis.call('GET', KEYS[2])
  if done then return tonumber(done) end
end
local h = redis.call('HMGET', KEYS[1], 'ver', 'exp')
local live = h[1] and (h[2] == '' or tonumber(h[2]) > now())
if ARGV[2] == 'absent' and live then return -1 end
if ARGV[2] == 'version' and not (live and h[1] == ARGV[3]) then return -1 end
redis.call('DEL', KEYS[1])
local deleted = live and 1 or 0
if ARGV[4] ~= '' then redis.call('SET', KEYS[2], deleted, 'PX', ARGV[4]) end
return deleted
",
    )
});

/// How long the result of a delete is kept for a second run of its script:
/// longer than the cluster client goes on sending it.
const RESULT_TTL: Duration = Duration::from_secs(60);

/// An ID for one write to `key`, different for each call.
fn write_id(key: &str) -> String {
    format!("{:016x}", RandomState::new().hash_one(key))
}

impl RedisStore {
    fn kv_key(&self, key: &str) -> String {
        format!("{}{{kv}}:k:{key}", self.prefix())
    }

    fn kv_counter(&self) -> String {
        format!("{}{{kv}}:version", self.prefix())
    }

    /// Puts `value` as the write `id`: done once, however often it is
    /// sent.
    async fn put_as(
        &self,
        id: &str,
        key: &str,
        value: Vec<u8>,
        ttl: Option<Duration>,
        expect: Expect,
    ) -> Result<u64, StoreError> {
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
            .arg(id)
            .invoke_async(&mut self.connection())
            .await
            .map_err(unavailable)?;
        u64::try_from(written).map_err(|_| conflict("write", key))
    }

    /// Deletes `key` as the write `id`, whose result is kept for `keep`:
    /// sent again within that time, it answers the same.
    async fn delete_as(
        &self,
        id: &str,
        key: &str,
        expect: Expect,
        keep: Option<Duration>,
    ) -> Result<bool, StoreError> {
        let (kind, version) = expect_args(expect);
        let keep = keep.map(|keep| millis(keep).to_string());
        let deleted: i64 = DELETE
            .key(self.kv_key(key))
            .key(format!("{}{{kv}}:deleted:{id}", self.prefix()))
            .arg(self.now_arg())
            .arg(kind)
            .arg(version)
            .arg(keep.unwrap_or_default())
            .invoke_async(&mut self.connection())
            .await
            .map_err(unavailable)?;
        match deleted {
            -1 => Err(conflict("delete", key)),
            deleted => Ok(deleted == 1),
        }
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
        Box::pin(async move { self.put_as(&write_id(key), key, value, ttl, expect).await })
    }

    fn delete<'a>(
        &'a self,
        key: &'a str,
        expect: Expect,
    ) -> BoxFuture<'a, Result<bool, StoreError>> {
        Box::pin(async move {
            let keep = self.is_cluster().then_some(RESULT_TTL);
            self.delete_as(&write_id(key), key, expect, keep).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_write_that_is_sent_again_answers_the_same() {
        let Some(url) = crate::test_url() else {
            return;
        };
        let prefix = format!("rda-test-{}:", write_id("kv"));
        let store = RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        let put = |id: &'static str, expect| {
            let store = store.clone();
            let ttl = Some(Duration::from_secs(30));
            async move { store.put_as(id, "k", b"value".to_vec(), ttl, expect).await }
        };
        let first = put("a", Expect::Absent).await.unwrap();
        assert_eq!(put("a", Expect::Absent).await.unwrap(), first);
        assert!(put("b", Expect::Absent).await.unwrap_err().is_conflict());
        let second = put("c", Expect::Version(first)).await.unwrap();
        assert!(second > first);
        assert_eq!(put("c", Expect::Version(first)).await.unwrap(), second);
        assert!(
            put("d", Expect::Version(first))
                .await
                .unwrap_err()
                .is_conflict()
        );

        let keep = Some(Duration::from_secs(30));
        let delete = |id: &'static str| {
            let store = store.clone();
            async move {
                store
                    .delete_as(id, "k", Expect::Version(second), keep)
                    .await
            }
        };
        assert!(delete("e").await.unwrap());
        assert!(delete("e").await.unwrap());
        assert!(delete("f").await.unwrap_err().is_conflict());
    }
}
