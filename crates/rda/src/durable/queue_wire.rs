//! The messages between a Worker and the job queue Durable Object: one
//! [`QueueStore`](rda_store::QueueStore) call per request, in a compact
//! binary form both sides of one deployment share.
//!
//! Only the calls a Worker makes go over the wire: adding jobs and
//! managing them. Claims, heartbeats and results stay inside the Durable
//! Object, which runs the jobs itself.

use rda_base::time::Wall;
use rda_store::queue::{
    AttemptError, DeadJob, Enqueued, JobId, JobInfo, JobPriority, JobState, NewJob, QueueStats,
};
use rda_store::{QueueStore, StoreError, StoreErrorKind};

/// The first byte of every message, so a Worker and a Durable Object of
/// different builds refuse each other's messages instead of misreading
/// them.
const FORMAT: u8 = 2;

/// A queue call from the Worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Call {
    Enqueue(String, NewJob),
    Remove(String, JobId),
    List(String, Option<JobId>, u32),
    Dead(String, Option<JobId>, u32),
    RetryDead(String, JobId, Wall),
    DeleteDead(String, JobId),
    PurgeDead(String, Wall),
    Stats(String, Wall),
    NextDue(String),
    ForgetDeadCheckpoint(String, JobId),
    Replace(String, NewJob),
    FindUnique(String, String),
}

/// The answer to a [`Call`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Reply {
    Enqueued(Enqueued),
    Flag(bool),
    Jobs(Vec<JobInfo>),
    Dead(Vec<DeadJob>),
    Retried(Option<Enqueued>),
    Count(u64),
    Stats(QueueStats),
    Due(Option<Wall>),
    Found(Option<JobId>),
}

impl Call {
    /// The queue the call is about.
    pub(crate) fn queue(&self) -> &str {
        match self {
            Self::Enqueue(queue, _)
            | Self::Remove(queue, _)
            | Self::List(queue, ..)
            | Self::Dead(queue, ..)
            | Self::RetryDead(queue, ..)
            | Self::DeleteDead(queue, _)
            | Self::PurgeDead(queue, _)
            | Self::Stats(queue, _)
            | Self::NextDue(queue)
            | Self::ForgetDeadCheckpoint(queue, _)
            | Self::Replace(queue, _)
            | Self::FindUnique(queue, _) => queue,
        }
    }

    /// Whether the call can put a job on the queue, which may then be due
    /// sooner than every other.
    pub(crate) fn adds_job(&self) -> bool {
        matches!(
            self,
            Self::Enqueue(..) | Self::Replace(..) | Self::RetryDead(..)
        )
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut out = Out::default();
        out.u8(FORMAT);
        match self {
            Self::Enqueue(queue, job) => _ = out.u8(1).text(queue).job(job),
            Self::Remove(queue, id) => _ = out.u8(2).text(queue).u64(id.0),
            Self::List(queue, after, limit) => {
                out.u8(3)
                    .text(queue)
                    .opt_u64(after.map(|id| id.0))
                    .u32(*limit);
            }
            Self::Dead(queue, after, limit) => {
                out.u8(4)
                    .text(queue)
                    .opt_u64(after.map(|id| id.0))
                    .u32(*limit);
            }
            Self::RetryDead(queue, id, at) => _ = out.u8(5).text(queue).u64(id.0).wall(*at),
            Self::DeleteDead(queue, id) => _ = out.u8(6).text(queue).u64(id.0),
            Self::PurgeDead(queue, before) => _ = out.u8(7).text(queue).wall(*before),
            Self::Stats(queue, now) => _ = out.u8(8).text(queue).wall(*now),
            Self::NextDue(queue) => _ = out.u8(9).text(queue),
            Self::ForgetDeadCheckpoint(queue, id) => _ = out.u8(10).text(queue).u64(id.0),
            Self::Replace(queue, job) => _ = out.u8(11).text(queue).job(job),
            Self::FindUnique(queue, key) => _ = out.u8(12).text(queue).text(key),
        }
        out.0
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, StoreError> {
        let mut input = In::start(bytes)?;
        let op = input.u8()?;
        let queue = input.text()?;
        let call = match op {
            1 => Self::Enqueue(queue, input.job()?),
            2 => Self::Remove(queue, JobId(input.u64()?)),
            3 => Self::List(queue, input.opt_u64()?.map(JobId), input.u32()?),
            4 => Self::Dead(queue, input.opt_u64()?.map(JobId), input.u32()?),
            5 => Self::RetryDead(queue, JobId(input.u64()?), input.wall()?),
            6 => Self::DeleteDead(queue, JobId(input.u64()?)),
            7 => Self::PurgeDead(queue, input.wall()?),
            8 => Self::Stats(queue, input.wall()?),
            9 => Self::NextDue(queue),
            10 => Self::ForgetDeadCheckpoint(queue, JobId(input.u64()?)),
            11 => Self::Replace(queue, input.job()?),
            12 => Self::FindUnique(queue, input.text()?),
            _ => return Err(malformed()),
        };
        input.end()?;
        Ok(call)
    }
}

/// Runs `call` on `store`: what the job queue object does with each
/// request.
pub(crate) async fn execute(store: &dyn QueueStore, call: Call) -> Result<Reply, StoreError> {
    Ok(match call {
        Call::Enqueue(queue, job) => Reply::Enqueued(store.enqueue(&queue, job).await?),
        Call::Remove(queue, id) => Reply::Flag(store.remove(&queue, id).await?),
        Call::List(queue, after, limit) => {
            Reply::Jobs(store.list_after(&queue, after, limit as usize).await?)
        }
        Call::Dead(queue, after, limit) => {
            Reply::Dead(store.dead_after(&queue, after, limit as usize).await?)
        }
        Call::RetryDead(queue, id, at) => Reply::Retried(store.retry_dead(&queue, id, at).await?),
        Call::DeleteDead(queue, id) => Reply::Flag(store.delete_dead(&queue, id).await?),
        Call::PurgeDead(queue, before) => Reply::Count(store.purge_dead(&queue, before).await?),
        Call::Stats(queue, now) => Reply::Stats(store.stats(&queue, now).await?),
        Call::NextDue(queue) => Reply::Due(store.next_due(&queue).await?),
        Call::ForgetDeadCheckpoint(queue, id) => {
            Reply::Flag(store.forget_dead_checkpoint(&queue, id).await?)
        }
        Call::Replace(queue, job) => Reply::Enqueued(store.replace(&queue, job).await?),
        Call::FindUnique(queue, key) => Reply::Found(store.find_unique(&queue, &key).await?),
    })
}

/// Encodes the outcome of a call.
pub(crate) fn encode_reply(reply: &Result<Reply, StoreError>) -> Vec<u8> {
    let mut out = Out::default();
    out.u8(FORMAT);
    let reply = match reply {
        Ok(reply) => reply,
        Err(error) => {
            let kind = match error.kind() {
                StoreErrorKind::Conflict => 1,
                StoreErrorKind::Corrupt => 2,
                StoreErrorKind::TooLarge => 4,
                StoreErrorKind::Invalid => 5,
                StoreErrorKind::Unsupported => 6,
                _ => 3,
            };
            out.u8(kind).text(&error.to_string());
            return out.0;
        }
    };
    out.u8(0);
    match reply {
        Reply::Enqueued(enqueued) => _ = out.u8(0).enqueued(*enqueued),
        Reply::Flag(flag) => _ = out.u8(1).u8(u8::from(*flag)),
        Reply::Jobs(jobs) => {
            out.u8(2).len(jobs.len());
            for job in jobs {
                out.u64(job.id.0).u32(job.attempt);
                out.opt_text(job.unique_key.as_deref())
                    .u8(job.priority.level());
                match &job.state {
                    JobState::Claimed {
                        worker,
                        locked_until,
                        ..
                    } => _ = out.u8(1).text(worker).wall(*locked_until),
                    JobState::Waiting { run_at, .. } => _ = out.u8(0).wall(*run_at),
                    // A state this build does not know reads as waiting now.
                    #[allow(unreachable_patterns)]
                    _ => _ = out.u8(0).wall(Wall::from_unix_millis(0)),
                }
                out.bytes(&job.payload).errors(&job.errors);
                out.opt_bytes(job.checkpoint.as_deref());
            }
        }
        Reply::Dead(jobs) => {
            out.u8(3).len(jobs.len());
            for job in jobs {
                out.u64(job.id.0)
                    .bytes(&job.payload)
                    .opt_bytes(job.checkpoint.as_deref());
                out.u32(job.attempt).opt_text(job.unique_key.as_deref());
                out.u8(job.priority.level())
                    .text(&job.reason)
                    .errors(&job.errors);
                out.wall(job.died_at);
            }
        }
        Reply::Retried(retried) => match retried {
            Some(enqueued) => _ = out.u8(4).u8(1).enqueued(*enqueued),
            None => _ = out.u8(4).u8(0),
        },
        Reply::Count(count) => _ = out.u8(5).u64(*count),
        Reply::Stats(stats) => {
            out.u8(6)
                .u64(stats.scheduled)
                .u64(stats.due)
                .u64(stats.running);
            out.u64(stats.dead).opt_wall(stats.oldest_due);
        }
        Reply::Due(due) => _ = out.u8(7).opt_wall(*due),
        Reply::Found(id) => _ = out.u8(8).opt_u64(id.map(|id| id.0)),
    }
    out.0
}

/// Decodes the outcome of a call.
pub(crate) fn decode_reply(bytes: &[u8]) -> Result<Reply, StoreError> {
    let mut input = In::start(bytes)?;
    match input.u8()? {
        0 => {}
        kind => {
            let kind = match kind {
                1 => StoreErrorKind::Conflict,
                2 => StoreErrorKind::Corrupt,
                4 => StoreErrorKind::TooLarge,
                5 => StoreErrorKind::Invalid,
                6 => StoreErrorKind::Unsupported,
                _ => StoreErrorKind::Unavailable,
            };
            return Err(StoreError::new(kind, input.text()?));
        }
    }
    let reply = match input.u8()? {
        0 => Reply::Enqueued(input.enqueued()?),
        1 => Reply::Flag(input.u8()? == 1),
        2 => {
            let mut jobs = Vec::new();
            for _ in 0..input.u32()? {
                let id = JobId(input.u64()?);
                let attempt = input.u32()?;
                let unique_key = input.opt_text()?.map(Into::into);
                let priority = input.priority()?;
                let state = match input.u8()? {
                    0 => JobState::waiting(input.wall()?),
                    1 => JobState::claimed(input.text()?, input.wall()?),
                    _ => return Err(malformed()),
                };
                let job = JobInfo::new(id, state, input.bytes()?)
                    .attempt(attempt)
                    .unique_key(unique_key)
                    .priority(priority)
                    .errors(input.errors()?)
                    .checkpoint(input.opt_bytes()?);
                jobs.push(job);
            }
            Reply::Jobs(jobs)
        }
        3 => {
            let mut jobs = Vec::new();
            for _ in 0..input.u32()? {
                let id = JobId(input.u64()?);
                let payload = input.bytes()?;
                let checkpoint = input.opt_bytes()?;
                let attempt = input.u32()?;
                let unique_key = input.opt_text()?.map(Into::into);
                let priority = input.priority()?;
                let reason = input.text()?;
                let errors = input.errors()?;
                let job = DeadJob::new(id, payload, reason, input.wall()?)
                    .checkpoint(checkpoint)
                    .attempt(attempt)
                    .unique_key(unique_key)
                    .priority(priority)
                    .errors(errors);
                jobs.push(job);
            }
            Reply::Dead(jobs)
        }
        4 => Reply::Retried(match input.u8()? {
            0 => None,
            _ => Some(input.enqueued()?),
        }),
        5 => Reply::Count(input.u64()?),
        6 => {
            let mut stats = QueueStats::default();
            stats.scheduled = input.u64()?;
            stats.due = input.u64()?;
            stats.running = input.u64()?;
            stats.dead = input.u64()?;
            stats.oldest_due = input.opt_wall()?;
            Reply::Stats(stats)
        }
        7 => Reply::Due(input.opt_wall()?),
        8 => Reply::Found(input.opt_u64()?.map(JobId)),
        _ => return Err(malformed()),
    };
    input.end()?;
    Ok(reply)
}

fn malformed() -> StoreError {
    StoreError::corrupt(
        "a message between the Worker and the job queue Durable Object cannot be read; \
         deploy the Worker and the Durable Object from the same build",
    )
}

/// Writes big-endian fields.
#[derive(Default)]
struct Out(Vec<u8>);

impl Out {
    fn u8(&mut self, value: u8) -> &mut Self {
        self.0.push(value);
        self
    }
    fn u32(&mut self, value: u32) -> &mut Self {
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }
    fn u64(&mut self, value: u64) -> &mut Self {
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }
    fn len(&mut self, len: usize) -> &mut Self {
        self.u32(u32::try_from(len).unwrap_or(u32::MAX))
    }
    fn wall(&mut self, value: Wall) -> &mut Self {
        self.0
            .extend_from_slice(&value.as_unix_millis().to_be_bytes());
        self
    }
    fn bytes(&mut self, value: &[u8]) -> &mut Self {
        self.len(value.len());
        self.0.extend_from_slice(value);
        self
    }
    fn text(&mut self, value: &str) -> &mut Self {
        self.bytes(value.as_bytes())
    }
    fn opt_u64(&mut self, value: Option<u64>) -> &mut Self {
        match value {
            Some(value) => self.u8(1).u64(value),
            None => self.u8(0),
        }
    }
    fn opt_wall(&mut self, value: Option<Wall>) -> &mut Self {
        match value {
            Some(value) => self.u8(1).wall(value),
            None => self.u8(0),
        }
    }
    fn opt_bytes(&mut self, value: Option<&[u8]>) -> &mut Self {
        match value {
            Some(value) => self.u8(1).bytes(value),
            None => self.u8(0),
        }
    }
    fn opt_text(&mut self, value: Option<&str>) -> &mut Self {
        self.opt_bytes(value.map(str::as_bytes))
    }
    fn enqueued(&mut self, value: Enqueued) -> &mut Self {
        match value {
            Enqueued::Existing(id) => self.u8(1).u64(id.0),
            Enqueued::Replaced { id, old, .. } => self.u8(2).u64(id.0).u64(old.0),
            // `Created`, and whatever else says that a job was added.
            added => self.u8(0).u64(added.id().0),
        }
    }
    fn job(&mut self, job: &NewJob) -> &mut Self {
        let trace = job.trace.map(|trace| trace.traceparent());
        self.bytes(&job.payload)
            .opt_wall(job.run_at)
            .opt_text(job.unique_key.as_deref())
            .u8(job.priority.level())
            .opt_text(trace.as_deref())
    }
    fn errors(&mut self, errors: &[AttemptError]) -> &mut Self {
        self.len(errors.len());
        for error in errors {
            self.u32(error.attempt).wall(error.at).text(&error.message);
        }
        self
    }
}

/// Reads what [`Out`] wrote; a short or malformed message is an error.
struct In<'a>(&'a [u8]);

impl<'a> In<'a> {
    fn start(bytes: &'a [u8]) -> Result<Self, StoreError> {
        let mut input = Self(bytes);
        match input.u8()? {
            FORMAT => Ok(input),
            _ => Err(malformed()),
        }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], StoreError> {
        if self.0.len() < n {
            return Err(malformed());
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Ok(head)
    }
    fn end(&self) -> Result<(), StoreError> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(malformed())
        }
    }
    fn u8(&mut self) -> Result<u8, StoreError> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32, StoreError> {
        let mut buf = [0; 4];
        buf.copy_from_slice(self.take(4)?);
        Ok(u32::from_be_bytes(buf))
    }
    fn u64(&mut self) -> Result<u64, StoreError> {
        let mut buf = [0; 8];
        buf.copy_from_slice(self.take(8)?);
        Ok(u64::from_be_bytes(buf))
    }
    fn wall(&mut self) -> Result<Wall, StoreError> {
        let mut buf = [0; 8];
        buf.copy_from_slice(self.take(8)?);
        Ok(Wall::from_unix_millis(i64::from_be_bytes(buf)))
    }
    fn bytes(&mut self) -> Result<Vec<u8>, StoreError> {
        let len = self.u32()? as usize;
        Ok(self.take(len)?.to_vec())
    }
    fn text(&mut self) -> Result<String, StoreError> {
        String::from_utf8(self.bytes()?).map_err(|_| malformed())
    }
    fn present(&mut self) -> Result<bool, StoreError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(malformed()),
        }
    }
    fn opt_u64(&mut self) -> Result<Option<u64>, StoreError> {
        if self.present()? {
            self.u64().map(Some)
        } else {
            Ok(None)
        }
    }
    fn opt_wall(&mut self) -> Result<Option<Wall>, StoreError> {
        if self.present()? {
            self.wall().map(Some)
        } else {
            Ok(None)
        }
    }
    fn opt_bytes(&mut self) -> Result<Option<Vec<u8>>, StoreError> {
        if self.present()? {
            self.bytes().map(Some)
        } else {
            Ok(None)
        }
    }
    fn opt_text(&mut self) -> Result<Option<String>, StoreError> {
        if self.present()? {
            self.text().map(Some)
        } else {
            Ok(None)
        }
    }
    fn priority(&mut self) -> Result<JobPriority, StoreError> {
        JobPriority::from_level(self.u8()?).ok_or_else(malformed)
    }
    fn enqueued(&mut self) -> Result<Enqueued, StoreError> {
        let tag = self.u8()?;
        let id = JobId(self.u64()?);
        Ok(match tag {
            0 => Enqueued::Created(id),
            1 => Enqueued::Existing(id),
            2 => Enqueued::replaced(id, JobId(self.u64()?)),
            _ => return Err(malformed()),
        })
    }
    fn job(&mut self) -> Result<NewJob, StoreError> {
        let mut job = NewJob::new(self.bytes()?);
        job.run_at = self.opt_wall()?;
        job.unique_key = self.opt_text()?.map(Into::into);
        job.priority = self.priority()?;
        job.trace = self
            .opt_text()?
            .and_then(|text| rda_base::trace::TraceContext::from_traceparent(&text));
        Ok(job)
    }
    fn errors(&mut self) -> Result<Vec<AttemptError>, StoreError> {
        let mut errors = Vec::new();
        for _ in 0..self.u32()? {
            let attempt = self.u32()?;
            let at = self.wall()?;
            errors.push(AttemptError::new(attempt, at, self.text()?));
        }
        Ok(errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(millis: i64) -> Wall {
        Wall::from_unix_millis(millis)
    }

    #[test]
    fn calls_survive_the_round_trip() {
        let job = NewJob::new(b"{}".to_vec())
            .run_at(at(1_800_000_000_000))
            .unique("remind:1")
            .priority(JobPriority::Low)
            .trace(rda_base::trace::TraceContext::from_traceparent(
                "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
            ));
        let calls = [
            Call::Enqueue("rda:jobs".into(), job.clone()),
            Call::Replace("rda:jobs".into(), job),
            Call::FindUnique("q".into(), "remind:1".into()),
            Call::Enqueue("q".into(), NewJob::new(Vec::new())),
            Call::Remove("q".into(), JobId(7)),
            Call::List("q".into(), Some(JobId(3)), 50),
            Call::Dead("q".into(), None, 10),
            Call::RetryDead("q".into(), JobId(9), at(-5)),
            Call::DeleteDead("q".into(), JobId(u64::MAX)),
            Call::PurgeDead("q".into(), at(12)),
            Call::Stats("q".into(), at(13)),
            Call::NextDue("q".into()),
            Call::ForgetDeadCheckpoint("q".into(), JobId(8)),
        ];
        for call in calls {
            assert_eq!(Call::decode(&call.encode()).unwrap(), call);
        }
    }

    #[test]
    fn replies_survive_the_round_trip() {
        let errors = vec![AttemptError::new(1, at(5), "boom")];
        let waiting = JobInfo::new(JobId(1), JobState::waiting(at(9)), vec![1, 2])
            .attempt(2)
            .unique_key(Some("u".into()))
            .priority(JobPriority::High)
            .errors(errors.clone())
            .checkpoint(Some(vec![3]));
        let claimed = JobInfo::new(JobId(2), JobState::claimed("w", at(10)), Vec::new());
        let dead = DeadJob::new(JobId(3), vec![4], "gave_up", at(11))
            .checkpoint(Some(vec![5]))
            .attempt(3)
            .unique_key(Some("d".into()))
            .priority(JobPriority::Bulk)
            .errors(errors);
        let mut stats = QueueStats::default();
        stats.scheduled = 1;
        stats.due = 2;
        stats.running = 3;
        stats.dead = 4;
        stats.oldest_due = Some(at(6));
        let replies = [
            Reply::Enqueued(Enqueued::Created(JobId(4))),
            Reply::Enqueued(Enqueued::Existing(JobId(5))),
            Reply::Enqueued(Enqueued::replaced(JobId(6), JobId(5))),
            Reply::Flag(true),
            Reply::Flag(false),
            Reply::Jobs(vec![waiting, claimed]),
            Reply::Dead(vec![dead]),
            Reply::Retried(None),
            Reply::Retried(Some(Enqueued::Created(JobId(6)))),
            Reply::Count(42),
            Reply::Stats(stats),
            Reply::Stats(QueueStats::default()),
            Reply::Due(Some(at(7))),
            Reply::Due(None),
            Reply::Found(Some(JobId(8))),
            Reply::Found(None),
        ];
        for reply in replies {
            let bytes = encode_reply(&Ok(reply.clone()));
            assert_eq!(decode_reply(&bytes).unwrap(), reply);
        }
    }

    #[test]
    fn errors_keep_their_kind() {
        for error in [
            StoreError::conflict("taken"),
            StoreError::corrupt("damaged"),
            StoreError::unavailable("down"),
            StoreError::new(StoreErrorKind::TooLarge, "2 MB"),
            StoreError::invalid("a wrong name"),
            StoreError::unsupported("not here"),
        ] {
            let (kind, message) = (error.kind(), error.to_string());
            let decoded = decode_reply(&encode_reply(&Err(error))).unwrap_err();
            assert_eq!(decoded.kind(), kind);
            assert!(decoded.to_string().contains(&message));
        }
    }

    /// A call through the wire to a store and back, as between the Worker
    /// and the object.
    async fn through(store: &rda_store::Memory, call: Call) -> Result<Reply, StoreError> {
        let call = Call::decode(&call.encode())?;
        decode_reply(&encode_reply(&execute(store, call).await))
    }

    #[tokio::test(start_paused = true)]
    async fn calls_run_on_the_store() {
        use std::sync::Arc;

        use rda_rt::test::TestClock;
        use rda_store::queue::Retry;
        use std::time::Duration;

        let clock = TestClock::new(at(1_800_000_000_000));
        let store = rda_store::Memory::new(Arc::new(clock));
        let job = NewJob::new(b"x".to_vec()).unique("k");
        let first = through(&store, Call::Enqueue("q".into(), job.clone())).await;
        let Ok(Reply::Enqueued(Enqueued::Created(id))) = first else {
            panic!("not created: {first:?}");
        };
        let again = through(&store, Call::Enqueue("q".into(), job)).await;
        assert_eq!(again.unwrap(), Reply::Enqueued(Enqueued::Existing(id)));
        let due = through(&store, Call::NextDue("q".into())).await.unwrap();
        assert_eq!(due, Reply::Due(Some(at(1_800_000_000_000))));

        // Bury it inside the "object", then manage the dead set remotely.
        let claimed = store
            .claim("q", "w", 1, Duration::from_secs(9))
            .await
            .unwrap();
        store
            .bury(&claimed[0], "gave_up", Some("no"))
            .await
            .unwrap();
        let Reply::Dead(dead) = through(&store, Call::Dead("q".into(), None, 10))
            .await
            .unwrap()
        else {
            panic!("not a dead list");
        };
        assert_eq!((dead[0].id, &*dead[0].reason), (id, "gave_up"));
        let retried = through(&store, Call::RetryDead("q".into(), id, at(5))).await;
        assert_eq!(
            retried.unwrap(),
            Reply::Retried(Some(Enqueued::Created(id)))
        );
        let Reply::Jobs(jobs) = through(&store, Call::List("q".into(), None, 10))
            .await
            .unwrap()
        else {
            panic!("not a job list");
        };
        assert_eq!(jobs[0].errors[0].message.as_ref(), "no");

        // A store error comes back with its kind.
        let claimed = store
            .claim("q", "w", 1, Duration::from_secs(9))
            .await
            .unwrap();
        let removed = through(&store, Call::Remove("q".into(), id)).await;
        assert_eq!(removed.unwrap(), Reply::Flag(true));
        let error = store
            .release(&claimed[0], Retry::at(at(0)))
            .await
            .unwrap_err();
        assert!(error.is_conflict());
    }

    #[tokio::test(start_paused = true)]
    async fn a_job_is_replaced_and_found_by_its_key() {
        use std::sync::Arc;

        use rda_rt::test::TestClock;

        let now = at(1_800_000_000_000);
        let store = rda_store::Memory::new(Arc::new(TestClock::new(now)));
        let find = || Call::FindUnique("q".into(), "k".into());
        assert_eq!(through(&store, find()).await.unwrap(), Reply::Found(None));

        let job = NewJob::new(b"1".to_vec()).unique("k");
        let first = Call::Replace("q".into(), job.clone());
        assert!(first.adds_job() && !find().adds_job());
        let first = through(&store, first).await;
        let Ok(Reply::Enqueued(Enqueued::Created(old))) = first else {
            panic!("not created: {first:?}");
        };
        let second = through(&store, Call::Replace("q".into(), job)).await;
        let Ok(Reply::Enqueued(second)) = second else {
            panic!("not replaced: {second:?}");
        };
        assert_eq!(second, Enqueued::replaced(second.id(), old));
        assert_ne!(second.id(), old);
        let found = through(&store, find()).await.unwrap();
        assert_eq!(found, Reply::Found(Some(second.id())));
        assert_eq!(store.list("q", 10).await.unwrap().len(), 1);
    }

    #[test]
    fn malformed_messages_are_refused() {
        let good = Call::NextDue("q".into()).encode();
        assert!(Call::decode(&good[..good.len() - 1]).is_err());
        let mut longer = good.clone();
        longer.push(0);
        assert!(Call::decode(&longer).is_err());
        let mut other_format = good;
        other_format[0] = FORMAT + 1;
        assert!(Call::decode(&other_format).is_err());
        assert!(decode_reply(&[]).is_err());
        assert!(Call::decode(&[FORMAT, 99, 0, 0, 0, 0]).is_err());
    }
}
