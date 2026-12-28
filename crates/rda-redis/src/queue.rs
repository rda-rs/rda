//! [`QueueStore`] on Redis.
//!
//! All keys of a queue share the base `<prefix>{q:<queue>}`, so they hash
//! to one Redis Cluster slot and every operation is one script on one
//! node. Job IDs come from one counter for the whole store,
//! `<prefix>{jobs}:ids`, taken with `INCR` before the enqueue script, so
//! an ID names one job across all queues:
//!
//! - `:seq` counter for claim tokens;
//! - `:job:<id>` hash: `a` attempt, `p` priority level, `r` run time,
//!   `c` claim token (0 while waiting), `w` worker, `l` claim lapse, `u`
//!   unique key, `cp` checkpoint, `t` the enqueuer's trace context (a
//!   `traceparent`, absent when there was none, as in jobs saved before
//!   it was kept), `d` payload;
//! - `:err:<id>` list of the newest errors, `attempt|time|message`;
//! - `:due:<level>` sorted set per priority level, scored by the due time
//!   (run time while waiting, claim lapse while claimed), so a lapsed claim
//!   is found by the same range query as a due job;
//! - `:ids` sorted set of all jobs by ID, `:claimed` sorted set of claimed
//!   jobs by claim lapse, `:unique` hash of unique keys to job IDs;
//! - dead jobs keep their hash and error list as `:dead:<id>` and
//!   `:derr:<id>`, indexed by `:dead` (by ID) and `:died` (by death time);
//! - `:quarantine` sorted set (by ID) of jobs whose record cannot be read:
//!   a claim that meets one takes it out of `:ids`, `:due:<level>` and
//!   `:claimed`, so it is never due again, and leaves its hash for
//!   inspection until `remove` deletes it.
//!
//! Sorted set members are zero-padded IDs, so jobs due at the same time
//! sort by ID. Scores are 64-bit floats, so they are held within 2^53 ms
//! (about 285,000 years) of the epoch, where they are exact; the hashes keep
//! every time exactly, as decimal text, and replies read times from there.
//! A claim lapse past `i64::MAX` ms saturates there, as on the other
//! backends.

use std::sync::LazyLock;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::Wall;
use rda_base::trace::TraceContext;
use rda_store::StoreError;
use rda_store::queue::{
    AttemptError, ClaimedJob, DeadJob, Enqueued, JobId, JobInfo, JobPriority, JobState,
    MAX_ERROR_LEN, NewJob, QueueListener, QueueStats, QueueStore, Retry,
};
use redis::{Script, Value};

use crate::{RedisStore, corrupt, millis, reply, script, unavailable};

/// How many jobs one script of [`QueueStore::stats`] looks at.
const STATS_PAGE: usize = 1000;

/// How many dead jobs one script of [`QueueStore::purge_dead`] deletes, so
/// a long dead set does not block Redis for the whole purge.
const PURGE_PAGE: usize = 1000;

/// Helpers shared by the queue scripts. `KEYS[1]` is the queue base.
const COMMON: &str = r"
local b = KEYS[1]
local function pad(id) return string.format('%020d', tonumber(id)) end
local function job(id) return b .. ':job:' .. id end
local function errors(id) return b .. ':err:' .. id end
-- The current record of a claim, or nil when the claim was lost.
local function claimed(id, claim)
  local c = redis.call('HGET', job(id), 'c')
  if c and c ~= '0' and c == claim then return true end
  return nil
end
local function unindex(id, level)
  redis.call('ZREM', b .. ':due:' .. level, pad(id))
  redis.call('ZREM', b .. ':ids', pad(id))
  redis.call('ZREM', b .. ':claimed', pad(id))
end
local function free_unique(id)
  local u = redis.call('HGET', job(id), 'u')
  if u and redis.call('HGET', b .. ':unique', u) == tostring(id) then
    redis.call('HDEL', b .. ':unique', u)
  end
end
local function push_error(id, attempt, at, message)
  redis.call('RPUSH', errors(id), attempt .. '|' .. at .. '|' .. message)
  redis.call('LTRIM', errors(id), -10, -1)
end
-- Lua numbers reach Redis with 14 significant digits, so times always
-- travel as decimal text: `text` formats an integer exactly (below 2^53).
local function text(n) return string.format('%.0f', n) end
-- `t` (the store time, below 2^53 in size) plus `ms` (the decimal text of
-- a non-negative i64) as decimal text, exact at any size and saturating at
-- i64::MAX like the other backends: both are split at 10^8 so every part
-- stays exact in a double.
local function later(t, ms)
  local th = math.floor(t / 1e8)
  local tl = t - th * 1e8
  local mh = tonumber(string.sub(ms, 1, -9)) or 0
  local lo = tl + tonumber(string.sub(ms, -8))
  local hi = th + mh + math.floor(lo / 1e8)
  lo = lo % 1e8
  if hi > 92233720368 or (hi == 92233720368 and lo > 54775807) then
    return '9223372036854775807'
  end
  if hi <= 0 then return text(hi * 1e8 + lo) end
  return text(hi) .. string.format('%08d', lo)
end
-- The sorted set score of the time `at` (decimal text), held within 2^53
-- so the score is exact. Later or earlier times share the bound and are
-- read from the job's record, which keeps them exactly.
local function score(at)
  local n = tonumber(at)
  if n > 9007199254740992 then return '9007199254740992' end
  if n < -9007199254740992 then return '-9007199254740992' end
  return at
end
-- Whether `s` is the decimal text of an i64.
local function int(s)
  if type(s) ~= 'string' then return false end
  local digits = string.match(s, '^%-?(%d+)$')
  if not digits or #digits > 19 then return false end
  if #digits < 19 then return true end
  if string.sub(s, 1, 1) == '-' then return digits <= '9223372036854775808' end
  return digits <= '9223372036854775807'
end
-- Whether `s` is the decimal text of a u32.
local function u32(s)
  return type(s) == 'string' and string.match(s, '^%d+$') ~= nil and #s <= 10
    and tonumber(s) <= 4294967295
end
-- Whether `s` is valid UTF-8.
local function utf8(s)
  if type(s) ~= 'string' then return false end
  if not string.find(s, '[\128-\255]') then return true end
  local i, n = 1, #s
  while i <= n do
    local c = string.byte(s, i)
    local len, lo, hi = 0, 128, 191
    if c < 128 then len = 0
    elseif c >= 194 and c <= 223 then len = 1
    elseif c >= 224 and c <= 239 then
      len = 2
      if c == 224 then lo = 160 elseif c == 237 then hi = 159 end
    elseif c >= 240 and c <= 244 then
      len = 3
      if c == 240 then lo = 144 elseif c == 244 then hi = 143 end
    else return false end
    for k = 1, len do
      local d = string.byte(s, i + k)
      if not d or d < lo or d > hi then return false end
      lo, hi = 128, 191
    end
    i = i + len + 1
  end
  return true
end
-- Whether the job hash `key` and its error list `err` hold a record the
-- store can read: every field it reads, in the form it writes them.
local function readable(key, err)
  local h = redis.call('HMGET', key, 'a', 'p', 'r', 'c', 'w', 'l', 'u', 'd')
  if not (u32(h[1]) and type(h[2]) == 'string' and string.match(h[2], '^[0-3]$')
      and int(h[3]) and int(h[4]) and string.match(h[4], '^%d+$') and int(h[6])
      and type(h[8]) == 'string' and (not h[7] or utf8(h[7]))) then
    return false
  end
  if h[4] ~= '0' and not utf8(h[5]) then return false end
  for _, entry in ipairs(redis.call('LRANGE', err, 0, -1)) do
    local attempt, at = string.match(entry, '^(%d+)|(%-?%d+)|')
    if not (u32(attempt) and int(at) and utf8(entry)) then return false end
  end
  return true
end
-- The exact due time of job `id` (decimal text), or nil when it is gone
-- or unreadable.
local function due_time(id)
  local h = redis.call('HMGET', job(id), 'c', 'r', 'l')
  local due = h[3]
  if h[1] == '0' then due = h[2] end
  if int(due) then return due end
  return nil
end
-- The live job holding a unique key, or nil. An unreadable job never
-- runs, so it does not hold its key: a new job takes it over.
local function holder(u)
  local id = redis.call('HGET', b .. ':unique', u)
  if id and readable(job(id), errors(id)) then return id end
  return nil
end
-- Takes job `id` of priority `level` out of every index: it stays for
-- inspection but is never due again.
local function quarantine(id, level)
  redis.call('ZREM', b .. ':due:' .. level, pad(id))
  redis.call('ZREM', b .. ':claimed', pad(id))
  redis.call('ZREM', b .. ':ids', pad(id))
  redis.call('ZADD', b .. ':quarantine', id, pad(id))
end
";

fn queue_script(body: &str) -> Script {
    script(&format!("{COMMON}{body}"))
}

/// `ARGV[2]` payload, `[3]` run time or '', `[4]` unique key or '', `[5]`
/// level, `[6]` the signal channel, `[7]` the queue's name, `[8]` the new
/// job's ID from the store's counter, `[9]` traceparent or '', `[10]`
/// '1' with a unique key (which may be empty itself), `[11]` '1' to take
/// the place of the job that holds the key. Returns `{0, id}` of the job
/// that has the key already, `{1, id}` of the new job, or `{2, id, old}`
/// when it took the place of `old`.
static ENQUEUE: LazyLock<Script> = LazyLock::new(|| {
    queue_script(
        r"
local old
if ARGV[10] == '1' then
  local id = holder(ARGV[4])
  -- The holder is this job itself when the script is sent again (below).
  if id and id ~= ARGV[8] then
    if ARGV[11] ~= '1' then return {0, tonumber(id)} end
    free_unique(id)
    for level = 0, 3 do unindex(id, level) end
    redis.call('DEL', job(id), errors(id))
    old = id
  end
end
local id = ARGV[8]
if redis.call('EXISTS', job(id)) == 1 or redis.call('EXISTS', b .. ':dead:' .. id) == 1 then
  -- The same script sent again (a cluster client resends a command whose
  -- reply was lost) finds the job it created: the ID is fresh from the
  -- counter for each enqueue, so a job with it and this payload is ours.
  local h = redis.call('HMGET', job(id), 'd', 'p')
  if h[1] == ARGV[2] and h[2] == ARGV[5] then return {1, tonumber(id)} end
  return redis.error_reply('the job ID counter is behind the queue')
end
local run = ARGV[3]
if run == '' then run = text(now()) end
redis.call('HSET', job(id), 'a', 0, 'p', ARGV[5], 'r', run, 'c', 0, 'w', '', 'l', 0, 'd', ARGV[2])
if ARGV[10] == '1' then
  redis.call('HSET', job(id), 'u', ARGV[4])
  redis.call('HSET', b .. ':unique', ARGV[4], id)
end
if ARGV[9] ~= '' then redis.call('HSET', job(id), 't', ARGV[9]) end
redis.call('ZADD', b .. ':due:' .. ARGV[5], score(run), pad(id))
redis.call('ZADD', b .. ':ids', id, pad(id))
redis.call('PUBLISH', ARGV[6], ARGV[7])
if old then return {2, tonumber(id), tonumber(old)} end
return {1, tonumber(id)}
",
    )
});

/// `ARGV[2]` worker, `[3]` max, `[4]` visibility ms, `[5]` aging ms per
/// level. Returns `{jobs, quarantined}`: `{id, attempt, level, claim,
/// lapse, due, payload, checkpoint, last error, trace}` per claimed job
/// (the last error as a list of none or one), and the IDs of the
/// unreadable jobs it quarantined on the way.
static CLAIM: LazyLock<Script> = LazyLock::new(|| {
    queue_script(
        r"
local t = now()
local max = tonumber(ARGV[3])
local candidates, quarantined = {}, {}
-- Within a level the index is in claim order, so the first `max` usable
-- entries of each level hold the `max` best overall. Unusable entries
-- (gone or unreadable jobs) leave the index, so the next batch starts
-- after the usable ones found so far.
for level = 0, 3 do
  local key = b .. ':due:' .. level
  local found = 0
  while found < max do
    local want = math.min(max - found, 512)
    local due = redis.call('ZRANGEBYSCORE', key, '-inf', text(t), 'WITHSCORES', 'LIMIT', found, want)
    local skipped = false
    for i = 1, #due, 2 do
      local id = tonumber(due[i])
      if redis.call('EXISTS', job(id)) == 0 then
        redis.call('ZREM', key, due[i])
        skipped = true
      elseif not readable(job(id), errors(id)) then
        quarantine(id, level)
        table.insert(quarantined, id)
        skipped = true
      else
        found = found + 1
        table.insert(candidates, {id, tonumber(due[i + 1]) + level * tonumber(ARGV[5]), level})
      end
    end
    if #due == 0 or (#due < 2 * want and not skipped) then break end
  end
end
table.sort(candidates, function(x, y)
  if x[2] ~= y[2] then return x[2] < y[2] end
  return x[1] < y[1]
end)
local out = {}
for i = 1, math.min(max, #candidates) do
  local c = candidates[i]
  local due = due_time(c[1])
  local claim = redis.call('INCR', b .. ':seq')
  -- The attempt count saturates at u32::MAX, as on the other backends.
  local attempt = tonumber(redis.call('HGET', job(c[1]), 'a'))
  if attempt < 4294967295 then attempt = redis.call('HINCRBY', job(c[1]), 'a', 1) end
  local lapse = later(t, ARGV[4])
  redis.call('HSET', job(c[1]), 'c', claim, 'w', ARGV[2], 'l', lapse)
  redis.call('ZADD', b .. ':due:' .. c[3], score(lapse), pad(c[1]))
  redis.call('ZADD', b .. ':claimed', score(lapse), pad(c[1]))
  local h = redis.call('HMGET', job(c[1]), 'd', 'cp', 't')
  local last = redis.call('LRANGE', errors(c[1]), -1, -1)
  table.insert(out, {c[1], attempt, c[3], claim, lapse, due, h[1], h[2], last, h[3]})
end
return {out, quarantined}
",
    )
});

/// `ARGV[2]` id, `[3]` claim, `[4]` visibility ms. Returns the new lapse,
/// or nil when the claim was lost.
static HEARTBEAT: LazyLock<Script> = LazyLock::new(|| {
    queue_script(
        r"
if not claimed(ARGV[2], ARGV[3]) then return nil end
local lapse = later(now(), ARGV[4])
local level = redis.call('HGET', job(ARGV[2]), 'p')
redis.call('HSET', job(ARGV[2]), 'l', lapse)
redis.call('ZADD', b .. ':due:' .. level, score(lapse), pad(ARGV[2]))
redis.call('ZADD', b .. ':claimed', score(lapse), pad(ARGV[2]))
return lapse
",
    )
});

/// `ARGV[2]` id, `[3]` claim, `[4]` checkpoint. Returns 1, or 0 when the
/// claim was lost.
static CHECKPOINT: LazyLock<Script> = LazyLock::new(|| {
    queue_script(
        r"
if not claimed(ARGV[2], ARGV[3]) then return 0 end
redis.call('HSET', job(ARGV[2]), 'cp', ARGV[4])
return 1
",
    )
});

/// `ARGV[2]` id, `[3]` claim, `[4]` 'complete' | 'release' | 'bury',
/// `[5]` retry time or bury reason, `[6]` '1' to refund the attempt,
/// `[7]` '1' when `[8]` is an error to record, `[9]` the signal channel,
/// `[10]` the queue's name. Returns 1, or 0 when the claim was lost.
///
/// A job put back to run before its claim would have lapsed wakes the
/// waiting workers, as one given up at shutdown otherwise waits for their
/// next poll.
static SETTLE: LazyLock<Script> = LazyLock::new(|| {
    queue_script(
        r"
local id = ARGV[2]
if not claimed(id, ARGV[3]) then return 0 end
local t = text(now())
local h = redis.call('HMGET', job(id), 'a', 'p')
if ARGV[7] == '1' then push_error(id, h[1], t, ARGV[8]) end
if ARGV[4] == 'release' then
  local attempt = tonumber(h[1])
  if ARGV[6] == '1' and attempt > 0 then attempt = attempt - 1 end
  local lapse = tonumber(redis.call('HGET', job(id), 'l') or '0') or 0
  redis.call('HSET', job(id), 'a', attempt, 'r', ARGV[5], 'c', 0, 'w', '', 'l', 0)
  redis.call('ZADD', b .. ':due:' .. h[2], score(ARGV[5]), pad(id))
  redis.call('ZREM', b .. ':claimed', pad(id))
  if tonumber(ARGV[5]) < lapse then redis.call('PUBLISH', ARGV[9], ARGV[10]) end
  return 1
end
free_unique(id)
unindex(id, h[2])
if ARGV[4] == 'complete' then
  redis.call('DEL', job(id), errors(id))
  return 1
end
redis.call('HSET', job(id), 'c', 0, 'w', '', 'l', 0, 'reason', ARGV[5], 'died', t)
redis.call('RENAME', job(id), b .. ':dead:' .. id)
if redis.call('EXISTS', errors(id)) == 1 then
  redis.call('RENAME', errors(id), b .. ':derr:' .. id)
end
redis.call('ZADD', b .. ':dead', id, pad(id))
redis.call('ZADD', b .. ':died', t, pad(id))
return 1
",
    )
});

/// `ARGV[2]` id. Returns 1 when the job was removed. Also removes an
/// unreadable job, whose priority level may be unknown.
static REMOVE: LazyLock<Script> = LazyLock::new(|| {
    queue_script(
        r"
local id = ARGV[2]
if redis.call('EXISTS', job(id)) == 0 then return 0 end
free_unique(id)
for level = 0, 3 do unindex(id, level) end
redis.call('ZREM', b .. ':quarantine', pad(id))
redis.call('DEL', job(id), errors(id))
return 1
",
    )
});

/// `ARGV[2]` unique key. Returns the ID of the live job that holds it, or
/// nil.
static FIND_UNIQUE: LazyLock<Script> = LazyLock::new(|| queue_script("return holder(ARGV[2])"));

/// `ARGV[2]` first ID or '', `[3]` limit. Returns `{id, attempt, level,
/// run time, claim, worker, lapse, unique, payload, errors, checkpoint}`
/// per job, skipping jobs that are gone or unreadable without letting
/// them take a place.
static LIST: LazyLock<Script> = LazyLock::new(|| {
    queue_script(
        r"
local from = '-inf'
if ARGV[2] ~= '' then from = '(' .. ARGV[2] end
local limit = tonumber(ARGV[3])
local out = {}
while #out < limit do
  local want = math.min(limit - #out, 512)
  local ids = redis.call('ZRANGEBYSCORE', b .. ':ids', from, '+inf', 'LIMIT', 0, want)
  for _, id in ipairs(ids) do
    local n = tonumber(id)
    if #out < limit and readable(job(n), errors(n)) then
      local h = redis.call('HMGET', job(n), 'a', 'p', 'r', 'c', 'w', 'l', 'u', 'd', 'cp')
      table.insert(out, {n, h[1], h[2], h[3], h[4], h[5], h[6], h[7], h[8], redis.call('LRANGE', errors(n), 0, -1), h[9]})
    end
  end
  if #ids < want then break end
  from = '(' .. ids[#ids]
end
return out
",
    )
});

/// Returns the earliest due time over all levels, or nil.
static NEXT_DUE: LazyLock<Script> = LazyLock::new(|| {
    queue_script(
        r"
local earliest, at = nil, nil
for level = 0, 3 do
  local first = redis.call('ZRANGE', b .. ':due:' .. level, 0, 0, 'WITHSCORES')
  if first[2] then
    local due = due_time(tonumber(first[1])) or first[2]
    if not earliest or tonumber(due) < earliest then earliest, at = tonumber(due), due end
  end
end
return at
",
    )
});

/// `ARGV[2]` first ID or '', `[3]` limit. Returns `{states, last}`:
/// `states` holds `claimed, time` per readable job of the page (`claimed`
/// 1 with the claim lapse, 0 with the run time), `last` the member to
/// continue after, or '' when the page was the last. Unreadable jobs are
/// skipped like in [`LIST`], so the counts agree with what a listing
/// shows.
static STATS: LazyLock<Script> = LazyLock::new(|| {
    queue_script(
        r"
local from = '-inf'
if ARGV[2] ~= '' then from = '(' .. ARGV[2] end
local limit = tonumber(ARGV[3])
local ids = redis.call('ZRANGEBYSCORE', b .. ':ids', from, '+inf', 'LIMIT', 0, limit)
local out = {}
for _, id in ipairs(ids) do
  local n = tonumber(id)
  if readable(job(n), errors(n)) then
    local h = redis.call('HMGET', job(n), 'c', 'r', 'l')
    if h[1] == '0' then
      table.insert(out, 0)
      table.insert(out, h[2])
    else
      table.insert(out, 1)
      table.insert(out, h[3])
    end
  end
end
local last = ''
if #ids == limit then last = ids[#ids] end
return {out, last}
",
    )
});

/// Whether dead job `id` has a record the store can read.
const READABLE_DEAD: &str = r"
local function readable_dead(id)
  local dead = b .. ':dead:' .. id
  local h = redis.call('HMGET', dead, 'reason', 'died')
  return utf8(h[1]) and int(h[2]) and readable(dead, b .. ':derr:' .. id)
end
";

/// `ARGV[2]` first ID or '', `[3]` limit. Returns `{id, attempt, level,
/// unique, checkpoint, payload, reason, death time, errors}` per job,
/// skipping unreadable ones like [`LIST`].
static DEAD: LazyLock<Script> =
    LazyLock::new(|| queue_script(&[READABLE_DEAD, DEAD_BODY].concat()));

const DEAD_BODY: &str = r"
local from = '-inf'
if ARGV[2] ~= '' then from = '(' .. ARGV[2] end
local limit = tonumber(ARGV[3])
local out = {}
while #out < limit do
  local want = math.min(limit - #out, 512)
  local ids = redis.call('ZRANGEBYSCORE', b .. ':dead', from, '+inf', 'LIMIT', 0, want)
  for _, id in ipairs(ids) do
    local n = tonumber(id)
    if #out < limit and readable_dead(n) then
      local h = redis.call('HMGET', b .. ':dead:' .. n, 'a', 'p', 'u', 'cp', 'd', 'reason', 'died')
      table.insert(out, {n, h[1], h[2], h[3], h[4], h[5], h[6], h[7], redis.call('LRANGE', b .. ':derr:' .. n, 0, -1)})
    end
  end
  if #ids < want then break end
  from = '(' .. ids[#ids]
end
return out
";

/// `ARGV[2]` first ID or '', `[3]` limit. Returns `{readable, last}`:
/// how many dead jobs of the page can be read, and the member to continue
/// after, or '' when the page was the last.
static DEAD_STATS: LazyLock<Script> =
    LazyLock::new(|| queue_script(&[READABLE_DEAD, DEAD_STATS_BODY].concat()));

const DEAD_STATS_BODY: &str = r"
local from = '-inf'
if ARGV[2] ~= '' then from = '(' .. ARGV[2] end
local limit = tonumber(ARGV[3])
local ids = redis.call('ZRANGEBYSCORE', b .. ':dead', from, '+inf', 'LIMIT', 0, limit)
local count = 0
for _, id in ipairs(ids) do
  if readable_dead(tonumber(id)) then count = count + 1 end
end
local last = ''
if #ids == limit then last = ids[#ids] end
return {count, last}
";

/// `ARGV[2]` id, `[3]` run time, `[4]` the signal channel, `[5]` the
/// queue's name. Returns nil when there is no such dead job, `{2, id}`
/// when its record cannot be read, else `{created, id}`.
static RETRY_DEAD: LazyLock<Script> =
    LazyLock::new(|| queue_script(&[READABLE_DEAD, RETRY_DEAD_BODY].concat()));

const RETRY_DEAD_BODY: &str = r"
local id = ARGV[2]
local dead = b .. ':dead:' .. id
if redis.call('EXISTS', dead) == 0 then return nil end
if not readable_dead(id) then return {2, tonumber(id)} end
local h = redis.call('HMGET', dead, 'p', 'u')
if h[2] then
  local other = holder(h[2])
  if other then return {0, tonumber(other)} end
  redis.call('HSET', b .. ':unique', h[2], id)
end
redis.call('HDEL', dead, 'reason', 'died')
redis.call('HSET', dead, 'a', 0, 'r', ARGV[3])
redis.call('RENAME', dead, job(id))
if redis.call('EXISTS', b .. ':derr:' .. id) == 1 then
  redis.call('RENAME', b .. ':derr:' .. id, errors(id))
end
redis.call('ZREM', b .. ':dead', pad(id))
redis.call('ZREM', b .. ':died', pad(id))
redis.call('ZADD', b .. ':due:' .. h[1], score(ARGV[3]), pad(id))
redis.call('ZADD', b .. ':ids', id, pad(id))
redis.call('PUBLISH', ARGV[4], ARGV[5])
return {1, tonumber(id)}
";

/// `ARGV[2]` an ID. Removes the checkpoint of that dead job. Returns nil when
/// there is no such dead job, 0 when its record cannot be read, else 1.
static FORGET_DEAD_CHECKPOINT: LazyLock<Script> =
    LazyLock::new(|| queue_script(&[READABLE_DEAD, FORGET_DEAD_CHECKPOINT_BODY].concat()));

const FORGET_DEAD_CHECKPOINT_BODY: &str = r"
local dead = b .. ':dead:' .. ARGV[2]
if redis.call('EXISTS', dead) == 0 then return nil end
if not readable_dead(ARGV[2]) then return 0 end
redis.call('HDEL', dead, 'cp')
return 1
";

/// `ARGV[2]` 'id' with `[3]` an ID, or 'before' with `[3]` a time and
/// `[4]` the most to delete. Deletes those dead jobs and returns how many
/// there were.
static DELETE_DEAD: LazyLock<Script> = LazyLock::new(|| {
    queue_script(
        r"
local ids
if ARGV[2] == 'id' then
  ids = redis.call('ZRANGEBYSCORE', b .. ':dead', ARGV[3], ARGV[3])
else
  ids = redis.call('ZRANGEBYSCORE', b .. ':died', '-inf', '(' .. ARGV[3], 'LIMIT', 0, ARGV[4])
end
for _, id in ipairs(ids) do
  local n = tonumber(id)
  redis.call('DEL', b .. ':dead:' .. n, b .. ':derr:' .. n)
  redis.call('ZREM', b .. ':dead', id)
  redis.call('ZREM', b .. ':died', id)
end
return #ids
",
    )
});

impl RedisStore {
    /// A new job ID from the store-wide counter.
    async fn next_job_id(&self) -> Result<i64, StoreError> {
        redis::cmd("INCR")
            .arg(format!("{}{{jobs}}:ids", self.prefix()))
            .query_async(&mut self.connection())
            .await
            .map_err(unavailable)
    }

    /// The base of every key of `queue`.
    fn queue_base(&self, queue: &str) -> String {
        format!("{}{{q:{queue}}}", self.prefix())
    }

    async fn run(
        &self,
        script: &Script,
        queue: &str,
        args: Vec<Vec<u8>>,
    ) -> Result<Value, StoreError> {
        let mut invocation = script.key(self.queue_base(queue));
        invocation.arg(self.now_arg());
        for arg in args {
            invocation.arg(arg);
        }
        invocation
            .invoke_async(&mut self.connection())
            .await
            .map_err(unavailable)
    }

    /// Ends the claim of `job`: `action` is 'complete', 'release' or
    /// 'bury'.
    async fn settle(
        &self,
        job: &ClaimedJob,
        action: &str,
        detail: String,
        refund: bool,
        error: Option<&str>,
    ) -> Result<(), StoreError> {
        let args = vec![
            arg(job.id.0),
            arg(job.claim),
            action.into(),
            detail.into_bytes(),
            arg(u8::from(refund)),
            arg(u8::from(error.is_some())),
            cut(error.unwrap_or_default()).into(),
            self.signal_channel().into_bytes(),
            job.queue.as_bytes().to_vec(),
        ];
        let settled = self.run(&SETTLE, &job.queue, args).await?;
        match reply::int(&settled, "settle")? {
            1 => Ok(()),
            _ => Err(lost(job)),
        }
    }
}

fn arg(value: impl ToString) -> Vec<u8> {
    value.to_string().into_bytes()
}

/// An error message cut to [`MAX_ERROR_LEN`] bytes at a character
/// boundary.
fn cut(message: &str) -> &str {
    let mut end = message.len().min(MAX_ERROR_LEN);
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    &message[..end]
}

fn lost(job: &ClaimedJob) -> StoreError {
    StoreError::conflict(format!(
        "the claim on job {} in queue `{}` was lost (claimed again, released, completed or \
         removed); stop working on it",
        job.id, job.queue
    ))
}

/// A page size as a script argument.
fn limit(limit: usize) -> Vec<u8> {
    arg(limit.min(i64::MAX as usize))
}

fn after_arg(after: Option<JobId>) -> Vec<u8> {
    after.map(|id| arg(id.0)).unwrap_or_default()
}

fn wall(value: &Value, what: &str) -> Result<Wall, StoreError> {
    reply::int(value, what).map(Wall::from_unix_millis)
}

fn number<T: TryFrom<i64>>(value: &Value, what: &str) -> Result<T, StoreError> {
    T::try_from(reply::int(value, what)?).map_err(|_| corrupt(what))
}

fn priority(value: &Value, what: &str) -> Result<JobPriority, StoreError> {
    JobPriority::from_level(number(value, what)?).ok_or_else(|| corrupt(what))
}

fn optional_text(value: Value, what: &str) -> Result<Option<Box<str>>, StoreError> {
    match value {
        Value::Nil => Ok(None),
        value => reply::text(value, what).map(|text| Some(text.into())),
    }
}

fn enqueued(value: Value) -> Result<Enqueued, StoreError> {
    let fields = reply::array(value, "enqueue")?;
    let [outcome, id, old @ ..] = fields.as_slice() else {
        return Err(corrupt("enqueue"));
    };
    let id = JobId(number(id, "enqueue")?);
    Ok(match (reply::int(outcome, "enqueue")?, old) {
        (0, []) => Enqueued::Existing(id),
        (1, []) => Enqueued::Created(id),
        (2, [old]) => Enqueued::replaced(id, JobId(number(old, "enqueue")?)),
        _ => return Err(corrupt("enqueue")),
    })
}

/// The errors of an `attempt|time|message` list.
fn attempt_errors(value: Value) -> Result<Vec<AttemptError>, StoreError> {
    let what = "job errors";
    reply::array(value, what)?
        .into_iter()
        .map(|entry| {
            let entry = reply::text(entry, what)?;
            let mut parts = entry.splitn(3, '|');
            let (Some(attempt), Some(at), Some(message)) =
                (parts.next(), parts.next(), parts.next())
            else {
                return Err(corrupt(what));
            };
            Ok(AttemptError::new(
                attempt.parse().map_err(|_| corrupt(what))?,
                Wall::from_unix_millis(at.parse().map_err(|_| corrupt(what))?),
                message,
            ))
        })
        .collect()
}

/// The fields of one entry of a script's array reply.
fn fields<const N: usize>(value: Value, what: &str) -> Result<[Value; N], StoreError> {
    reply::array(value, what)?
        .try_into()
        .map_err(|_| corrupt(what))
}

/// One entry of the reply of [`LIST`].
fn job_info(value: Value) -> Result<JobInfo, StoreError> {
    let what = "list";
    let [
        id,
        attempt,
        level,
        run_at,
        claim,
        worker,
        lapse,
        unique,
        payload,
        errors,
        checkpoint,
    ] = fields(value, what)?;
    let state = if reply::int(&claim, what)? == 0 {
        JobState::waiting(wall(&run_at, what)?)
    } else {
        JobState::claimed(reply::text(worker, what)?, wall(&lapse, what)?)
    };
    Ok(JobInfo::new(
        JobId(number(&id, what)?),
        state,
        reply::bytes(payload, what)?,
    )
    .attempt(number(&attempt, what)?)
    .unique_key(optional_text(unique, what)?)
    .priority(priority(&level, what)?)
    .errors(attempt_errors(errors)?)
    .checkpoint(reply::optional_bytes(checkpoint, what)?))
}

/// The error for a dead job whose record cannot be read.
fn unreadable_dead(queue: &str, id: JobId) -> StoreError {
    StoreError::corrupt(format!(
        "redis: dead job {id} of queue `{queue}` cannot be read (a damaged store, or data from \
         an incompatible version); delete it with `QueueStore::delete_dead`"
    ))
}

/// One entry of the reply of [`DEAD`].
fn dead_job(value: Value) -> Result<DeadJob, StoreError> {
    let what = "dead";
    let [
        id,
        attempt,
        level,
        unique,
        checkpoint,
        payload,
        reason,
        died,
        errors,
    ] = fields(value, what)?;
    Ok(DeadJob::new(
        JobId(number(&id, what)?),
        reply::bytes(payload, what)?,
        reply::text(reason, what)?,
        wall(&died, what)?,
    )
    .checkpoint(reply::optional_bytes(checkpoint, what)?)
    .attempt(number(&attempt, what)?)
    .unique_key(optional_text(unique, what)?)
    .priority(priority(&level, what)?)
    .errors(attempt_errors(errors)?))
}

/// The saved trace context of a claimed job: `None` when the job has
/// none, or when it does not parse (it only links traces, so it never
/// makes a job unreadable).
fn trace_context(value: Value) -> Option<TraceContext> {
    match value {
        Value::BulkString(bytes) => std::str::from_utf8(&bytes)
            .ok()
            .and_then(TraceContext::from_traceparent),
        _ => None,
    }
}

impl RedisStore {
    /// Adds `job` to `queue`; with `replace` in place of the job that holds
    /// its unique key.
    async fn add(&self, queue: &str, job: NewJob, replace: bool) -> Result<Enqueued, StoreError> {
        let has_key = u8::from(job.unique_key.is_some());
        let args = vec![
            job.payload,
            job.run_at
                .map(|at| arg(at.as_unix_millis()))
                .unwrap_or_default(),
            job.unique_key
                .map(|key| key.as_bytes().to_vec())
                .unwrap_or_default(),
            arg(job.priority.level()),
            self.signal_channel().into_bytes(),
            queue.as_bytes().to_vec(),
            arg(self.next_job_id().await?),
            job.trace
                .map(|trace| trace.traceparent().into_bytes())
                .unwrap_or_default(),
            arg(has_key),
            arg(u8::from(replace)),
        ];
        enqueued(self.run(&ENQUEUE, queue, args).await?)
    }
}

impl QueueStore for RedisStore {
    fn listen(&self, queue: &str) -> Option<QueueListener> {
        self.queue_listener(queue)
    }

    fn enqueue<'a>(
        &'a self,
        queue: &'a str,
        job: NewJob,
    ) -> BoxFuture<'a, Result<Enqueued, StoreError>> {
        Box::pin(self.add(queue, job, false))
    }

    fn find_unique<'a>(
        &'a self,
        queue: &'a str,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<JobId>, StoreError>> {
        Box::pin(async move {
            match self.run(&FIND_UNIQUE, queue, vec![key.into()]).await? {
                Value::Nil => Ok(None),
                id => Ok(Some(JobId(number(&id, "find_unique")?))),
            }
        })
    }

    fn replace<'a>(
        &'a self,
        queue: &'a str,
        job: NewJob,
    ) -> BoxFuture<'a, Result<Enqueued, StoreError>> {
        Box::pin(self.add(queue, job, true))
    }

    fn claim<'a>(
        &'a self,
        queue: &'a str,
        worker: &'a str,
        max: usize,
        visibility: Duration,
    ) -> BoxFuture<'a, Result<Vec<ClaimedJob>, StoreError>> {
        Box::pin(async move {
            if max == 0 {
                return Ok(Vec::new());
            }
            let args = vec![
                worker.into(),
                limit(max),
                arg(millis(visibility)),
                arg(millis(JobPriority::AGING)),
            ];
            let what = "claim";
            let [jobs, quarantined] = fields(self.run(&CLAIM, queue, args).await?, what)?;
            for id in reply::array(quarantined, what)? {
                tracing::warn!(
                    queue,
                    job = %JobId(number(&id, what)?),
                    "a stored job cannot be read (a damaged store, or data from an incompatible \
                     version); it was quarantined and never runs. Inspect it in the store or \
                     delete it with `QueueStore::remove`"
                );
            }
            reply::array(jobs, what)?
                .into_iter()
                .map(|job| {
                    let [
                        id,
                        attempt,
                        level,
                        claim,
                        lapse,
                        due,
                        payload,
                        checkpoint,
                        last,
                        trace,
                    ] = fields(job, what)?;
                    Ok(ClaimedJob::new(
                        JobId(number(&id, what)?),
                        queue,
                        reply::bytes(payload, what)?,
                        number(&claim, what)?,
                        wall(&lapse, what)?,
                        wall(&due, what)?,
                    )
                    .attempt(number(&attempt, what)?)
                    .priority(priority(&level, what)?)
                    .checkpoint(reply::optional_bytes(checkpoint, what)?)
                    .last_error(attempt_errors(last)?.pop())
                    .trace(trace_context(trace)))
                })
                .collect()
        })
    }

    fn heartbeat<'a>(
        &'a self,
        job: &'a ClaimedJob,
        visibility: Duration,
    ) -> BoxFuture<'a, Result<Wall, StoreError>> {
        Box::pin(async move {
            let args = vec![arg(job.id.0), arg(job.claim), arg(millis(visibility))];
            match self.run(&HEARTBEAT, &job.queue, args).await? {
                Value::Nil => Err(lost(job)),
                lapse => wall(&lapse, "heartbeat"),
            }
        })
    }

    fn checkpoint<'a>(
        &'a self,
        job: &'a ClaimedJob,
        data: Vec<u8>,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            let args = vec![arg(job.id.0), arg(job.claim), data];
            match reply::int(
                &self.run(&CHECKPOINT, &job.queue, args).await?,
                "checkpoint",
            )? {
                1 => Ok(()),
                _ => Err(lost(job)),
            }
        })
    }

    fn complete<'a>(&'a self, job: &'a ClaimedJob) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(self.settle(job, "complete", String::new(), false, None))
    }

    fn release<'a>(
        &'a self,
        job: &'a ClaimedJob,
        retry: Retry,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        let at = retry.at.as_unix_millis().to_string();
        Box::pin(self.settle(job, "release", at, retry.refund_attempt, None))
    }

    fn fail<'a>(
        &'a self,
        job: &'a ClaimedJob,
        retry: Retry,
        error: &'a str,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        let at = retry.at.as_unix_millis().to_string();
        Box::pin(self.settle(job, "release", at, retry.refund_attempt, Some(error)))
    }

    fn bury<'a>(
        &'a self,
        job: &'a ClaimedJob,
        reason: &'a str,
        error: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(self.settle(job, "bury", reason.into(), false, error))
    }

    fn remove<'a>(&'a self, queue: &'a str, id: JobId) -> BoxFuture<'a, Result<bool, StoreError>> {
        Box::pin(async move {
            let removed = self.run(&REMOVE, queue, vec![arg(id.0)]).await?;
            Ok(reply::int(&removed, "remove")? == 1)
        })
    }

    fn list<'a>(
        &'a self,
        queue: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<JobInfo>, StoreError>> {
        self.list_after(queue, None, limit)
    }

    fn list_after<'a>(
        &'a self,
        queue: &'a str,
        after: Option<JobId>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<JobInfo>, StoreError>> {
        Box::pin(async move {
            let args = vec![after_arg(after), self::limit(limit)];
            // The script leaves out records it cannot read; one that still
            // does not map is skipped too rather than failing the listing.
            Ok(reply::array(self.run(&LIST, queue, args).await?, "list")?
                .into_iter()
                .filter_map(|job| job_info(job).ok())
                .collect())
        })
    }

    fn next_due<'a>(&'a self, queue: &'a str) -> BoxFuture<'a, Result<Option<Wall>, StoreError>> {
        Box::pin(async move {
            match self.run(&NEXT_DUE, queue, Vec::new()).await? {
                Value::Nil => Ok(None),
                due => wall(&due, "next_due").map(Some),
            }
        })
    }

    fn dead<'a>(
        &'a self,
        queue: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<DeadJob>, StoreError>> {
        self.dead_after(queue, None, limit)
    }

    fn dead_after<'a>(
        &'a self,
        queue: &'a str,
        after: Option<JobId>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<DeadJob>, StoreError>> {
        Box::pin(async move {
            let args = vec![after_arg(after), self::limit(limit)];
            // Skips unreadable records like `list_after`.
            Ok(reply::array(self.run(&DEAD, queue, args).await?, "dead")?
                .into_iter()
                .filter_map(|job| dead_job(job).ok())
                .collect())
        })
    }

    fn retry_dead<'a>(
        &'a self,
        queue: &'a str,
        id: JobId,
        at: Wall,
    ) -> BoxFuture<'a, Result<Option<Enqueued>, StoreError>> {
        Box::pin(async move {
            let args = vec![
                arg(id.0),
                arg(at.as_unix_millis()),
                self.signal_channel().into_bytes(),
                queue.as_bytes().to_vec(),
            ];
            match self.run(&RETRY_DEAD, queue, args).await? {
                Value::Nil => Ok(None),
                Value::Array(fields) if fields.first() == Some(&Value::Int(2)) => {
                    Err(unreadable_dead(queue, id))
                }
                value => enqueued(value).map(Some),
            }
        })
    }

    fn forget_dead_checkpoint<'a>(
        &'a self,
        queue: &'a str,
        id: JobId,
    ) -> BoxFuture<'a, Result<bool, StoreError>> {
        Box::pin(async move {
            let found = self
                .run(&FORGET_DEAD_CHECKPOINT, queue, vec![arg(id.0)])
                .await?;
            match found {
                Value::Nil => Ok(false),
                Value::Int(0) => Err(unreadable_dead(queue, id)),
                _ => Ok(true),
            }
        })
    }

    fn delete_dead<'a>(
        &'a self,
        queue: &'a str,
        id: JobId,
    ) -> BoxFuture<'a, Result<bool, StoreError>> {
        Box::pin(async move {
            let args = vec![b"id".to_vec(), arg(id.0)];
            let deleted = self.run(&DELETE_DEAD, queue, args).await?;
            Ok(reply::int(&deleted, "delete_dead")? > 0)
        })
    }

    fn purge_dead<'a>(
        &'a self,
        queue: &'a str,
        before: Wall,
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        // Deletes in pages of `PURGE_PAGE` jobs, one script each, so a
        // dead set of a million jobs does not stall every client of the
        // server (leases, rate limits, the broker) for seconds.
        Box::pin(async move {
            let mut total = 0;
            loop {
                let args = vec![
                    b"before".to_vec(),
                    arg(before.as_unix_millis()),
                    limit(PURGE_PAGE),
                ];
                let purged: u64 =
                    number(&self.run(&DELETE_DEAD, queue, args).await?, "purge_dead")?;
                total += purged;
                if purged < PURGE_PAGE as u64 {
                    return Ok(total);
                }
            }
        })
    }

    fn stats<'a>(
        &'a self,
        queue: &'a str,
        now: Wall,
    ) -> BoxFuture<'a, Result<QueueStats, StoreError>> {
        // Counts in pages of `STATS_PAGE` jobs, one script each, so a long
        // queue does not block Redis for the whole count. Records that
        // cannot be read are skipped, as by `list` and `dead`. The pages
        // are not one snapshot: a job that moves while the count runs may
        // be counted in its old or its new state.
        Box::pin(async move {
            let what = "stats";
            let mut stats = QueueStats::default();
            let mut after = Vec::new();
            loop {
                let args = vec![after, limit(STATS_PAGE)];
                let [states, last] = fields(self.run(&STATS, queue, args).await?, what)?;
                let states = reply::array(states, what)?;
                for pair in states.chunks(2) {
                    let [claimed, time] = pair else {
                        return Err(corrupt(what));
                    };
                    let time = wall(time, what)?;
                    let state = if reply::int(claimed, what)? == 0 {
                        JobState::waiting(time)
                    } else {
                        JobState::claimed("", time)
                    };
                    stats.add(&state, now);
                }
                after = reply::bytes(last, what)?;
                if after.is_empty() {
                    break;
                }
            }
            loop {
                let args = vec![after, limit(STATS_PAGE)];
                let [count, last] = fields(self.run(&DEAD_STATS, queue, args).await?, what)?;
                stats.dead = stats.dead.saturating_add(number(&count, what)?);
                after = reply::bytes(last, what)?;
                if after.is_empty() {
                    break;
                }
            }
            Ok(stats)
        })
    }
}
