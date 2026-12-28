//! Durable timeouts: a job per prompt that ends the flow when nobody
//! answered in time, also after a restart.

use rda_base::rt::BoxFuture;
use rda_http::client::Http;
use rda_store::{Expect, StoreErrorKind};

use super::record::{Record, Status};
use super::turn::{LATE_CLICKS, record_key};
use crate::error::Result;
use crate::jobs::{JobCtx, JobHandler, JobOptions, Jobs};

/// The job that ends flows whose prompt was not answered in time.
///
/// Each prompt enqueues one job for its deadline, which marks the flow as
/// timed out and removes the prompt's components with the bot token (not
/// possible for ephemeral messages), also after a restart. A
/// prompt made of components alone, such as a Components V2 message, keeps
/// them grayed out instead, as Discord allows no empty message.
///
/// A client with flows registers and runs it by itself. A bot that gets its
/// interactions over HTTP has no jobs of its own: it registers this one with
/// the [`Jobs`] it gets as a state, and a
/// [`Worker`](crate::jobs::Worker) on the same store runs them. Without it a
/// flow still ends when its prompt is answered late, but nothing happens
/// while nobody clicks.
///
/// ```no_run
/// use rda::flow::FlowTimeouts;
/// use rda::jobs::Jobs;
/// use rda::store::Store;
///
/// fn jobs(store: Store) -> Jobs {
///     Jobs::new(store).register(FlowTimeouts)
/// }
/// ```
///
#[derive(Clone, Copy, Debug, Default)]
pub struct FlowTimeouts;

impl JobHandler for FlowTimeouts {
    /// The instance's ID and the number of the prompt that waits.
    type Payload = (String, u32);

    const NAME: &'static str = "rda:flow-timeout";

    fn options(&self) -> JobOptions {
        // A missed timeout is still enforced at the next answer, so a few
        // attempts are enough.
        JobOptions::new().max_attempts(3)
    }

    fn run(&self, ctx: JobCtx, (id, turn): (String, u32)) -> BoxFuture<'static, Result> {
        let (jobs, http) = (ctx.jobs().clone(), ctx.http().clone());
        Box::pin(async move { expire(&jobs, &http, &id, turn).await })
    }
}

/// Enqueues the timeout of prompt `turn` of instance `id` for `at`, if the
/// bot's [`Jobs`] run [`FlowTimeouts`]. A failure is only logged: the
/// next answer enforces the deadline anyway.
pub(super) async fn schedule(jobs: Option<&Jobs>, id: &str, turn: u32, at: rda_base::time::Wall) {
    let Some(jobs) = jobs.filter(|jobs| jobs.is_registered(FlowTimeouts::NAME)) else {
        return;
    };
    let enqueued = jobs
        .enqueue_as::<FlowTimeouts>((id.to_owned(), turn))
        .at(at)
        .await;
    if let Err(error) = enqueued {
        tracing::warn!(flow = id, %error, "the flow's timeout could not be scheduled");
    }
}

/// Ends instance `id` if it still waits for prompt `turn` past its
/// deadline, and removes the prompt's components.
async fn expire(jobs: &Jobs, http: &Http, id: &str, turn: u32) -> Result {
    let store = jobs.store();
    let key = record_key(id);
    let Some(entry) = store.kv().get(&key).await? else {
        return Ok(());
    };
    let Some(mut record) = Record::decode(&entry.value) else {
        return Ok(());
    };
    if record.status != Status::Running || record.turn != turn || record.pending.is_none() {
        // Answered (the turn's number stays until the next prompt), or
        // ended otherwise, in the meantime.
        return Ok(());
    }
    let left = record
        .deadline
        .checked_duration_since(store.clock().wall())
        .filter(|left| !left.is_zero());
    if let Some(left) = left {
        // The deadline is a time of this host's clock and the job was due by
        // the store's: one that is ahead starts it early.
        jobs.enqueue_as::<FlowTimeouts>((id.to_owned(), turn))
            .after(left)
            .await?;
        return Ok(());
    }
    record.status = Status::TimedOut;
    record.pending = None;
    let saved = store
        .kv()
        .put(
            &key,
            record.encode(),
            Some(LATE_CLICKS),
            Expect::Version(entry.version),
        )
        .await;
    match saved {
        Ok(_) => {}
        // An answer came in at the last moment.
        Err(error) if error.kind() == StoreErrorKind::Conflict => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    if let (Some(channel), Some(message)) = (record.channel, record.message) {
        let edit = crate::interaction::outdated::retire(http, channel, message).await;
        if let Err(error) = edit {
            // An ephemeral or deleted message: nothing left to disable.
            tracing::debug!(flow = id, %error, "the timed-out prompt could not be edited");
            crate::observe::edit_skipped(http, &error.into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use rda_base::time::{Clock as _, Wall};
    use rda_rt::test::TestClock;
    use rda_store::queue::JobState;

    use super::super::record::{Pending, StepKind};
    use super::*;
    use crate::store::Store;

    #[tokio::test(start_paused = true)]
    async fn a_timeout_that_runs_early_waits_for_the_deadline() {
        let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
        let store = Store::in_memory_with_clock(Arc::new(clock.clone()));
        let jobs = Jobs::new(store.clone()).register(FlowTimeouts);
        let http = Http::new(rda_model::secret::Token::new("token").unwrap());
        let deadline = clock.wall().saturating_add(Duration::from_secs(30));
        let record = Record {
            name: "ticket".to_owned(),
            version: 1,
            owner: None,
            status: Status::Running,
            turn: 2,
            deadline,
            expires: deadline,
            channel: None,
            message: None,
            input: Vec::new(),
            pending: Some(Pending {
                key: "plan".to_owned(),
                kind: StepKind::Ask,
            }),
            journal: Vec::new(),
            trace: None,
            shown: 2,
            since: 2,
            answered_by: None,
            private: false,
            fresh: false,
        };
        let key = record_key("AAAAAAAAAAA");
        let kv = store.kv();
        kv.put(&key, record.encode(), None, Expect::Any)
            .await
            .unwrap();
        let status = async || {
            let entry = kv.get(&key).await.unwrap().unwrap();
            Record::decode(&entry.value).unwrap().status
        };

        // As when the clock of the store is half a minute ahead.
        expire(&jobs, &http, "AAAAAAAAAAA", 2).await.unwrap();
        assert_eq!(status().await, Status::Running);
        let waiting = store.queues().list(crate::jobs::QUEUE, 10).await.unwrap();
        assert_eq!(waiting.len(), 1);
        assert!(
            matches!(waiting[0].state, JobState::Waiting { run_at, .. } if run_at == deadline),
            "{:?}",
            waiting[0].state
        );

        clock.advance(Duration::from_secs(30)).await;
        expire(&jobs, &http, "AAAAAAAAAAA", 2).await.unwrap();
        assert_eq!(status().await, Status::TimedOut);
    }

    #[test]
    fn timeouts_of_the_released_version_are_read_and_written() {
        // The job RDA 0.1.1 left in the queue for a prompt that waits, and
        // where it kept the flow.
        const RELEASED: &[u8] = br#"["AAAAAAAAAAA",3]"#;
        assert_eq!(FlowTimeouts::NAME, "rda:flow-timeout");
        assert_eq!(record_key("AAAAAAAAAAA"), "rda:flow:AAAAAAAAAAA");
        let payload: <FlowTimeouts as JobHandler>::Payload =
            rda_model::json::from_slice(&mut RELEASED.to_vec()).unwrap();
        assert_eq!(payload, ("AAAAAAAAAAA".to_owned(), 3));
        assert_eq!(rda_model::json::to_vec(&payload).unwrap(), RELEASED);
    }
}
