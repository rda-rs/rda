//! The format version of the data under a prefix.
//!
//! Every store records, in the hash `<prefix>format`, the version of the
//! key layout and record encodings it writes (`version`) and the
//! rda-redis release that wrote that layout first (`writer`). A store
//! that opens the prefix checks it before any other call, so a layout
//! change in a later release can never be misread by an older one:
//!
//! - no record yet: the prefix is empty or was written before the record
//!   existed, which is the same layout as version 1, so the store writes
//!   the current version (atomically: of several processes that start
//!   together, one writes it and the others read it);
//! - the current version: nothing to do;
//! - a newer version: the store refuses to open, with an error that names
//!   the release that wrote it;
//! - an older version: [`migrate`] brings the data up to date.

use rda_store::StoreError;
use redis::Value;

use crate::{RedisStore, corrupt, reply, unavailable};

/// The format version this release writes and reads.
pub(crate) const VERSION: i64 = 1;

/// The release recorded as the writer of a format this store creates.
const WRITER: &str = env!("CARGO_PKG_VERSION");

/// Reads the format record, writing the current one when there is none.
/// Returns the version and writer, or the error text `wrongtype` when the
/// key holds something other than a hash.
const CHECK: &str = r"
local kind = redis.call('TYPE', KEYS[1]).ok
if kind == 'none' then
  redis.call('HSET', KEYS[1], 'version', ARGV[1], 'writer', ARGV[2])
  return {ARGV[1], ARGV[2]}
end
if kind ~= 'hash' then return 'wrongtype' end
return redis.call('HMGET', KEYS[1], 'version', 'writer')
";

impl RedisStore {
    /// The key of the format record.
    pub(crate) fn format_key(&self) -> String {
        format!("{}format", self.inner.prefix)
    }

    /// Checks the format of the data under the prefix, writing the current
    /// version on a prefix that has no record yet; see the
    /// [module docs](self).
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Corrupt`) when the data was written in a newer
    /// format, or the record cannot be read; (`Unavailable`) when the
    /// server cannot be reached.
    pub(crate) async fn check_format(&self) -> Result<(), StoreError> {
        let key = self.format_key();
        let reply: Value = redis::Script::new(CHECK)
            .key(&key)
            .arg(VERSION)
            .arg(WRITER)
            .invoke_async(&mut self.connection())
            .await
            .map_err(unavailable)?;
        let mut fields = match reply {
            Value::Array(fields) if fields.len() == 2 => fields.into_iter(),
            _ => {
                return Err(StoreError::corrupt(format!(
                    "redis: the key `{key}` holds something other than RDA's format record; \
                     use another prefix, or delete the key if nothing else uses it"
                )));
            }
        };
        let version = fields.next().unwrap_or(Value::Nil);
        let writer = fields.next().unwrap_or(Value::Nil);
        let version = reply::int(&version, "the format record").map_err(|_| {
            StoreError::corrupt(format!(
                "redis: the format record `{key}` has no readable `version`; restore it or use \
                 another prefix"
            ))
        })?;
        let writer = match writer {
            Value::Nil => "an unknown release".to_owned(),
            writer => format!(
                "rda-redis {}",
                reply::text(writer, "the format record")
                    .map_err(|_| corrupt("the format record"))?
            ),
        };
        if version > VERSION {
            return Err(StoreError::corrupt(format!(
                "redis: the data under the prefix `{prefix}` has format version {version}, \
                 written by {writer}; this release (rda-redis {WRITER}) reads format versions up \
                 to {VERSION}. Upgrade to the release that wrote it or later, or use another \
                 prefix",
                prefix = self.inner.prefix,
            )));
        }
        if version < VERSION {
            return migrate(self, version);
        }
        Ok(())
    }
}

/// Brings the data under the prefix from format `from` to [`VERSION`]
/// and records the new version.
///
/// No older format exists yet. A layout change adds the step from the
/// version it replaces here: a script that rewrites the records and then
/// sets `version` and `writer` in the format record, so a process that
/// stops halfway repeats only the unfinished step.
///
/// # Errors
///
/// [`StoreError`] (`Corrupt`) when there is no step from `from`.
fn migrate(store: &RedisStore, from: i64) -> Result<(), StoreError> {
    Err(StoreError::corrupt(format!(
        "redis: the data under the prefix `{prefix}` has format version {from}, which no \
         release of rda-redis wrote; restore the format record `{key}` or use another prefix",
        prefix = store.inner.prefix,
        key = store.format_key(),
    )))
}
