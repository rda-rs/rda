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
//!   unique key, `cp` checkpoint, `d` payload;
//! - `:err:<id>` list of the newest errors, `attempt|time|message`;
//! - `:due:<level>` sorted set per priority level, scored by the due time
//!   (run time while waiting, claim lapse while claimed), so a lapsed claim
//!   is found by the same range query as a due job;
//! - `:ids` sorted set of all jobs by ID, `:claimed` sorted set of claimed
//!   jobs by claim lapse, `:unique` hash of unique keys to job IDs;
//! - dead jobs keep their hash and error list as `:dead:<id>` and
//!   `:derr:<id>`, indexed by `:dead` (by ID) and `:died` (by death time).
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
use rda_store::StoreError;
use rda_store::queue::{
    AttemptError, ClaimedJob, DeadJob, Enqueued, JobId, JobInfo, JobPriority, JobState,
    MAX_ERROR_LEN, NewJob, QueueListener, QueueStats, QueueStore, Retry,
};
use redis::{Script, Value};

use crate::{RedisStore, corrupt, millis, reply, script, unavailable};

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
-- The live job holding a unique key, or nil.
local function holder(u)
  local id = redis.call('HGET', b .. ':unique', u)
  if id and redis.call('EXISTS', job(id)) == 1 then return id end
  return nil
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
-- The exact due time of job `id` (decimal text), or nil when it is gone.
local function due_time(id)
  local h = redis.call('HMGET', job(id), 'c', 'r', 'l')
  if not h[1] then return nil end
  if h[1] == '0' then return h[2] end
  return h[3]
end
";

fn queue_script(body: &str) -> Script {
    script(&format!("{COMMON}{body}"))
}

/// `ARGV[2]` payload, `[3]` run time or '', `[4]` unique key or '', `[5]`
/// level, `[6]` the signal channel, `[7]` the queue's name, `[8]` the new
/// job's ID from the store's counter. Returns `{created, id}`.
static ENQUEUE: LazyLock<Script> = LazyLock::new(|| {
    queue_script(
        r"
if ARGV[4] ~= '' then
  local id = holder(ARGV[4])
  if id then return {0, tonumber(id)} end
end
local id = ARGV[8]
if redis.call('EXISTS', job(id)) == 1 or redis.call('EXISTS', b .. ':dead:' .. id) == 1 then
  return redis.error_reply('the job ID counter is behind the queue')
end
local run = ARGV[3]
if run == '' then run = text(now()) end
redis.call('HSET', job(id), 'a', 0, 'p', ARGV[5], 'r', run, 'c', 0, 'w', '', 'l', 0, 'd', ARGV[2])
if ARGV[4] ~= '' then
  redis.call('HSET', job(id), 'u', ARGV[4])
  redis.call('HSET', b .. ':unique', ARGV[4], id)
end
redis.call('ZADD', b .. ':due:' .. ARGV[5], score(run), pad(id))
redis.call('ZADD', b .. ':ids', id, pad(id))
redis.call('PUBLISH', ARGV[6], ARGV[7])
return {1, tonumber(id)}
",
    )
});

/// `ARGV[2]` worker, `[3]` max, `[4]` visibility ms, `[5]` aging ms per
/// level. Returns `{id, attempt, level, claim, lapse, due, payload,
/// checkpoint}` per job.
static CLAIM: LazyLock<Script> = LazyLock::new(|| {
    queue_script(
        r"
local t = now()
local max = tonumber(ARGV[3])
local candidates = {}
for level = 0, 3 do
  local due = redis.call('ZRANGEBYSCORE', b .. ':due:' .. level, '-inf', text(t), 'WITHSCORES', 'LIMIT', 0, ARGV[3])
  for i = 1, #due, 2 do
    local at = tonumber(due[i + 1])
    table.insert(candidates, {tonumber(due[i]), at + level * tonumber(ARGV[5]), level})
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
  if not due then
    redis.call('ZREM', b .. ':due:' .. c[3], pad(c[1]))
  else
    local claim = redis.call('INCR', b .. ':seq')
    local attempt = redis.call('HINCRBY', job(c[1]), 'a', 1)
    local lapse = later(t, ARGV[4])
    redis.call('HSET', job(c[1]), 'c', claim, 'w', ARGV[2], 'l', lapse)
    redis.call('ZADD', b .. ':due:' .. c[3], score(lapse), pad(c[1]))
    redis.call('ZADD', b .. ':claimed', score(lapse), pad(c[1]))
    local h = redis.call('HMGET', job(c[1]), 'd', 'cp')
    table.insert(out, {c[1], attempt, c[3], claim, lapse, due, h[1], h[2]})
  end
end
return out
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
/// `[7]` '1' when `[8]` is an error to record. Returns 1, or 0 when the
/// claim was lost.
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
  redis.call('HSET', job(id), 'a', attempt, 'r', ARGV[5], 'c', 0, 'w', '', 'l', 0)
  redis.call('ZADD', b .. ':due:' .. h[2], score(ARGV[5]), pad(id))
  redis.call('ZREM', b .. ':claimed', pad(id))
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

/// `ARGV[2]` id. Returns 1 when the job was removed.
static REMOVE: LazyLock<Script> = LazyLock::new(|| {
    queue_script(
        r"
local id = ARGV[2]
local level = redis.call('HGET', job(id), 'p')
if not level then return 0 end
free_unique(id)
unindex(id, level)
redis.call('DEL', job(id), errors(id))
return 1
",
    )
});

/// `ARGV[2]` first ID or '', `[3]` limit. Returns `{id, attempt, level,
/// run time, claim, worker, lapse, unique, payload, errors, checkpoint}`
/// per job.
static LIST: LazyLock<Script> = LazyLock::new(|| {
    queue_script(
        r"
local from = '-inf'
if ARGV[2] ~= '' then from = '(' .. ARGV[2] end
local ids = redis.call('ZRANGEBYSCORE', b .. ':ids', from, '+inf', 'LIMIT', 0, ARGV[3])
local out = {}
for _, id in ipairs(ids) do
  local n = tonumber(id)
  local h = redis.call('HMGET', job(n), 'a', 'p', 'r', 'c', 'w', 'l', 'u', 'd', 'cp')
  if h[1] then
    table.insert(out, {n, h[1], h[2], h[3], h[4], h[5], h[6], h[7], h[8], redis.call('LRANGE', errors(n), 0, -1), h[9]})
  end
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

/// `ARGV[2]` the time to count at. Returns `{scheduled, due, running,
/// dead, oldest due or nil}`.
static STATS: LazyLock<Script> = LazyLock::new(|| {
    queue_script(
        r"
local t = score(ARGV[2])
local total = redis.call('ZCARD', b .. ':ids')
local running = redis.call('ZCOUNT', b .. ':claimed', '(' .. t, '+inf')
local due, oldest, at = 0, nil, nil
for level = 0, 3 do
  due = due + redis.call('ZCOUNT', b .. ':due:' .. level, '-inf', t)
  local first = redis.call('ZRANGEBYSCORE', b .. ':due:' .. level, '-inf', t, 'WITHSCORES', 'LIMIT', 0, 1)
  if first[2] then
    local found = due_time(tonumber(first[1])) or first[2]
    if not oldest or tonumber(found) < oldest then oldest, at = tonumber(found), found end
  end
end
return {total - due - running, due, running, redis.call('ZCARD', b .. ':dead'), at}
",
    )
});

/// `ARGV[2]` first ID or '', `[3]` limit. Returns `{id, attempt, level,
/// unique, checkpoint, payload, reason, death time, errors}` per job.
static DEAD: LazyLock<Script> = LazyLock::new(|| {
    queue_script(
        r"
local from = '-inf'
if ARGV[2] ~= '' then from = '(' .. ARGV[2] end
local ids = redis.call('ZRANGEBYSCORE', b .. ':dead', from, '+inf', 'LIMIT', 0, ARGV[3])
local out = {}
for _, id in ipairs(ids) do
  local n = tonumber(id)
  local h = redis.call('HMGET', b .. ':dead:' .. n, 'a', 'p', 'u', 'cp', 'd', 'reason', 'died')
  if h[1] then
    table.insert(out, {n, h[1], h[2], h[3], h[4], h[5], h[6], h[7], redis.call('LRANGE', b .. ':derr:' .. n, 0, -1)})
  end
end
return out
",
    )
});

/// `ARGV[2]` id, `[3]` run time, `[4]` the signal channel, `[5]` the
/// queue's name. Returns nil when there is no such dead job, else
/// `{created, id}`.
static RETRY_DEAD: LazyLock<Script> = LazyLock::new(|| {
    queue_script(
        r"
local id = ARGV[2]
local dead = b .. ':dead:' .. id
local h = redis.call('HMGET', dead, 'p', 'u')
if not h[1] then return nil end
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
",
    )
});

/// `ARGV[2]` 'id' with `[3]` an ID, or 'before' with `[3]` a time.
/// Deletes those dead jobs and returns how many there were.
static DELETE_DEAD: LazyLock<Script> = LazyLock::new(|| {
    queue_script(
        r"
local ids
if ARGV[2] == 'id' then
  ids = redis.call('ZRANGEBYSCORE', b .. ':dead', ARGV[3], ARGV[3])
else
  ids = redis.call('ZRANGEBYSCORE', b .. ':died', '-inf', '(' .. ARGV[3])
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
    let [created, id] = fields.as_slice() else {
        return Err(corrupt("enqueue"));
    };
    let id = JobId(number(id, "enqueue")?);
    Ok(match reply::int(created, "enqueue")? {
        1 => Enqueued::Created(id),
        _ => Enqueued::Existing(id),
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

impl QueueStore for RedisStore {
    fn listen(&self, queue: &str) -> Option<QueueListener> {
        self.queue_listener(queue)
    }

    fn enqueue<'a>(
        &'a self,
        queue: &'a str,
        job: NewJob,
    ) -> BoxFuture<'a, Result<Enqueued, StoreError>> {
        Box::pin(async move {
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
            ];
            enqueued(self.run(&ENQUEUE, queue, args).await?)
        })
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
            reply::array(self.run(&CLAIM, queue, args).await?, what)?
                .into_iter()
                .map(|job| {
                    let [id, attempt, level, claim, lapse, due, payload, checkpoint] =
                        fields(job, what)?;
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
                    .checkpoint(reply::optional_bytes(checkpoint, what)?))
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
            let what = "list";
            let args = vec![after_arg(after), self::limit(limit)];
            reply::array(self.run(&LIST, queue, args).await?, what)?
                .into_iter()
                .map(|job| {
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
                    ] = fields(job, what)?;
                    let state = if reply::int(&claim, what)? == 0 {
                        JobState::Waiting {
                            run_at: wall(&run_at, what)?,
                        }
                    } else {
                        JobState::Claimed {
                            worker: reply::text(worker, what)?.into(),
                            locked_until: wall(&lapse, what)?,
                        }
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
                })
                .collect()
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
            let what = "dead";
            let args = vec![after_arg(after), self::limit(limit)];
            reply::array(self.run(&DEAD, queue, args).await?, what)?
                .into_iter()
                .map(|job| {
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
                    ] = fields(job, what)?;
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
                })
                .collect()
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
                value => enqueued(value).map(Some),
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
        Box::pin(async move {
            let args = vec![b"before".to_vec(), arg(before.as_unix_millis())];
            let purged = self.run(&DELETE_DEAD, queue, args).await?;
            number(&purged, "purge_dead")
        })
    }

    fn stats<'a>(
        &'a self,
        queue: &'a str,
        now: Wall,
    ) -> BoxFuture<'a, Result<QueueStats, StoreError>> {
        Box::pin(async move {
            let what = "stats";
            let reply = self
                .run(&STATS, queue, vec![arg(now.as_unix_millis())])
                .await?;
            let mut values = reply::array(reply, what)?.into_iter();
            let mut count = || -> Result<u64, StoreError> {
                number(&values.next().ok_or_else(|| corrupt(what))?, what)
            };
            let mut stats = QueueStats::default();
            stats.scheduled = count()?;
            stats.due = count()?;
            stats.running = count()?;
            stats.dead = count()?;
            stats.oldest_due = match values.next() {
                None | Some(Value::Nil) => None,
                Some(oldest) => Some(wall(&oldest, what)?),
            };
            Ok(stats)
        })
    }
}
