//! Reading a flow instance's saved state from the store, for tests
//! (feature `test-util`).

use rda_model::id::UserId;

use super::record::{Record, Status};
use super::turn::record_key;
use crate::error::Result;
use crate::store::Store;

/// Where a flow instance is in its life, as [`FlowSnapshot::status`]
/// reports it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FlowStatus {
    /// Waiting for the answer to a prompt.
    Running,
    /// Ended by [`Flow::finish`](super::Flow::finish) or by its body
    /// returning `Ok`.
    Finished,
    /// Ended because its prompt was not answered within the idle time or
    /// the flow reached its time to live.
    TimedOut,
    /// Ended by an error of its body, or because the registered flow
    /// changed (another version, or no longer registered).
    Failed,
}

/// `running`, `finished`, `timed out` or `failed`.
impl std::fmt::Display for FlowStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Running => "running",
            Self::Finished => "finished",
            Self::TimedOut => "timed out",
            Self::Failed => "failed",
        })
    }
}

/// What the store holds for one flow instance, read with [`inspect`]:
/// for tests that check where a flow stands after an interaction, a
/// timeout or a restart.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FlowSnapshot {
    /// The name of the flow the instance runs.
    pub name: String,
    /// The flow's version when the instance started.
    pub version: u32,
    /// Where the instance is in its life.
    pub status: FlowStatus,
    /// The user who may answer its prompts, or `None` for a
    /// [shared](super::FlowBuilder::shared) flow.
    pub owner: Option<UserId>,
    /// The keys of the recorded steps, in the order they were recorded:
    /// answered prompts and completed [`once`](super::Flow::once) steps.
    /// Each of them is replayed, not run again, on later turns.
    pub steps: Vec<String>,
    /// The key of the prompt the instance waits for; `None` once it has
    /// ended.
    pub waiting_for: Option<String>,
    /// How many prompts the instance has shown so far, modals included.
    pub prompts: u32,
}

/// Reads the saved state of flow instance `instance` (its
/// [`Flow::id`](super::Flow::id), which is also the part of its
/// components' custom IDs after `f:`) from `store`.
///
/// It returns `None` when the store has no record of the instance: it
/// never existed, or its record expired (an hour after the instance
/// ended or reached its time to live).
///
/// # Errors
///
/// The store's error when the record cannot be read, and an internal
/// error when the stored bytes are not a flow record this release can
/// read.
pub async fn inspect(store: &Store, instance: &str) -> Result<Option<FlowSnapshot>> {
    let Some(entry) = store.kv().get(&record_key(instance)).await? else {
        return Ok(None);
    };
    let record = Record::decode(&entry.value).ok_or_else(|| {
        crate::error::Error::internal(format!(
            "the record of flow instance `{instance}` could not be read"
        ))
    })?;
    Ok(Some(FlowSnapshot {
        status: match record.status {
            Status::Running => FlowStatus::Running,
            Status::Finished => FlowStatus::Finished,
            Status::TimedOut => FlowStatus::TimedOut,
            Status::Failed => FlowStatus::Failed,
        },
        steps: record.journal.into_iter().map(|entry| entry.key).collect(),
        waiting_for: record.pending.map(|pending| pending.key),
        name: record.name,
        version: record.version,
        owner: record.owner,
        prompts: record.turn,
    }))
}
