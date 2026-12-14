//! [`LeaseStore`] on Redis: one hash per lease (`owner`, `fence`, `exp`)
//! and a fence counter that is never deleted, under one hash tag per
//! lease key.

use std::sync::LazyLock;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::Wall;
use rda_store::{Lease, LeaseStore, StoreError};
use redis::{Script, Value};

use crate::{RedisStore, SLACK, corrupt, millis, reply, script, unavailable};

/// `KEYS[1]` lease, `KEYS[2]` fence counter; `ARGV[2]` owner, `ARGV[3]`
/// TTL in ms, `ARGV[4]` slack in ms. Returns nil when another owner holds
/// a live lease, else `{fence, expiry}`.
static ACQUIRE: LazyLock<Script> = LazyLock::new(|| {
    script(
        r"
local t = now()
local h = redis.call('HMGET', KEYS[1], 'owner', 'fence', 'exp')
local exp = t + tonumber(ARGV[3])
local ttl = tonumber(ARGV[3]) + tonumber(ARGV[4])
if h[1] and tonumber(h[3]) > t then
  if h[1] ~= ARGV[2] then return nil end
  redis.call('HSET', KEYS[1], 'exp', exp)
  redis.call('PEXPIRE', KEYS[1], ttl)
  return {tonumber(h[2]), exp}
end
local fence = redis.call('INCR', KEYS[2])
redis.call('HSET', KEYS[1], 'owner', ARGV[2], 'fence', fence, 'exp', exp)
redis.call('PEXPIRE', KEYS[1], ttl)
return {fence, exp}
",
    )
});

/// `KEYS[1]` lease; `ARGV[2]` owner, `ARGV[3]` fence, `ARGV[4]` TTL in
/// ms, `ARGV[5]` slack in ms. Returns the new expiry, or -1 when the lease
/// is no longer this owner's.
static RENEW: LazyLock<Script> = LazyLock::new(|| {
    script(
        r"
local t = now()
local h = redis.call('HMGET', KEYS[1], 'owner', 'fence', 'exp')
if not (h[1] == ARGV[2] and h[2] == ARGV[3] and tonumber(h[3]) > t) then return -1 end
local exp = t + tonumber(ARGV[4])
redis.call('HSET', KEYS[1], 'exp', exp)
redis.call('PEXPIRE', KEYS[1], tonumber(ARGV[4]) + tonumber(ARGV[5]))
return exp
",
    )
});

/// `KEYS[1]` lease; `ARGV[2]` owner, `ARGV[3]` fence. Deletes the lease if
/// it is still this one.
static RELEASE: LazyLock<Script> = LazyLock::new(|| {
    script(
        r"
local h = redis.call('HMGET', KEYS[1], 'owner', 'fence')
if h[1] == ARGV[2] and h[2] == ARGV[3] then redis.call('DEL', KEYS[1]) end
return 0
",
    )
});

/// `KEYS[1]` lease. Returns nil, or `{owner, fence, expiry}` of the live
/// lease.
static CURRENT: LazyLock<Script> = LazyLock::new(|| {
    script(
        r"
local h = redis.call('HMGET', KEYS[1], 'owner', 'fence', 'exp')
if not h[1] or tonumber(h[3]) <= now() then return nil end
return h
",
    )
});

impl RedisStore {
    fn lease_key(&self, key: &str) -> String {
        format!("{}{{lease:{key}}}", self.prefix())
    }

    fn fence_key(&self, key: &str) -> String {
        format!("{}{{lease:{key}}}:fence", self.prefix())
    }
}

/// A `{fence, expiry}` reply as the lease of `key` held by `owner`.
fn lease(key: &str, owner: &str, value: Value) -> Result<Lease, StoreError> {
    let fields = reply::array(value, "lease")?;
    let [fence, expiry] = fields.as_slice() else {
        return Err(corrupt("lease"));
    };
    Ok(Lease {
        key: key.into(),
        owner: owner.into(),
        fence: u64::try_from(reply::int(fence, "lease")?).map_err(|_| corrupt("lease"))?,
        expires_at: Wall::from_unix_millis(reply::int(expiry, "lease")?),
    })
}

impl LeaseStore for RedisStore {
    fn acquire<'a>(
        &'a self,
        key: &'a str,
        owner: &'a str,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<Option<Lease>, StoreError>> {
        Box::pin(async move {
            let value: Value = ACQUIRE
                .key(self.lease_key(key))
                .key(self.fence_key(key))
                .arg(self.now_arg())
                .arg(owner)
                .arg(millis(ttl).max(1))
                .arg(millis(SLACK))
                .invoke_async(&mut self.connection())
                .await
                .map_err(unavailable)?;
            match value {
                Value::Nil => Ok(None),
                value => lease(key, owner, value).map(Some),
            }
        })
    }

    fn renew<'a>(
        &'a self,
        lease: &'a Lease,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<Lease, StoreError>> {
        Box::pin(async move {
            let expiry: i64 = RENEW
                .key(self.lease_key(&lease.key))
                .arg(self.now_arg())
                .arg(&*lease.owner)
                .arg(lease.fence)
                .arg(millis(ttl).max(1))
                .arg(millis(SLACK))
                .invoke_async(&mut self.connection())
                .await
                .map_err(unavailable)?;
            if expiry < 0 {
                return Err(StoreError::conflict(format!(
                    "the lease on `{}` expired or has another owner",
                    lease.key
                )));
            }
            Ok(Lease {
                expires_at: Wall::from_unix_millis(expiry),
                ..lease.clone()
            })
        })
    }

    fn release<'a>(&'a self, lease: &'a Lease) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            let _: i64 = RELEASE
                .key(self.lease_key(&lease.key))
                .arg(self.now_arg())
                .arg(&*lease.owner)
                .arg(lease.fence)
                .invoke_async(&mut self.connection())
                .await
                .map_err(unavailable)?;
            Ok(())
        })
    }

    fn current<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Lease>, StoreError>> {
        Box::pin(async move {
            let value: Value = CURRENT
                .key(self.lease_key(key))
                .arg(self.now_arg())
                .invoke_async(&mut self.connection())
                .await
                .map_err(unavailable)?;
            if value == Value::Nil {
                return Ok(None);
            }
            let mut fields = reply::array(value, "lease")?.into_iter();
            let (Some(owner), Some(fence), Some(expiry)) =
                (fields.next(), fields.next(), fields.next())
            else {
                return Err(corrupt("lease"));
            };
            Ok(Some(Lease {
                key: key.into(),
                owner: reply::text(owner, "lease")?.into(),
                fence: u64::try_from(reply::int(&fence, "lease")?).map_err(|_| corrupt("lease"))?,
                expires_at: Wall::from_unix_millis(reply::int(&expiry, "lease")?),
            }))
        })
    }
}
