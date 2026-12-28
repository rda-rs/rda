//! Jobs that are not tried again.

use std::fmt::{self};

use rda_model::json::DeserializeOwned;
use rda_model::timestamp::Timestamp;
use rda_store::queue::{AttemptError, JobId};

use super::manage;
use crate::context::timestamp;
use crate::error::Result;

/// Why a job moved to the dead set; see [`DeadJob`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DeadReason {
    /// Every attempt failed ([`JobOptions::max_attempts`]), or the runs
    /// that used them up never finished (the process stopped while they
    /// ran), or an outage held the job back for longer than its limit.
    ///
    /// [`JobOptions::max_attempts`]: super::JobOptions::max_attempts
    AttemptsExhausted,
    /// A run returned [`GiveUp`].
    ///
    /// [`GiveUp`]: super::GiveUp
    GaveUp,
    /// Discord carried out a request that changes something, but its
    /// answer could not be read
    /// ([`HttpError::Json`](rda_http::error::HttpError::Json)). Another run
    /// would do it again, such as send the same message, so the job ends
    /// with the first such answer. Look at what it did before you call
    /// [`Jobs::retry_dead`].
    ///
    /// [`Jobs::retry_dead`]: super::Jobs::retry_dead
    AnswerUnreadable,
    /// The saved job could not be read: it is not in a known format, or
    /// its payload does not parse as the job's payload type.
    Undecodable,
    /// No worker had the job's type registered for a day (see
    /// [`Jobs::register`]).
    ///
    /// [`Jobs::register`]: super::Jobs::register
    UnknownKind,
    /// A reason this version of RDA does not know, as saved by another
    /// one.
    Other(Box<str>),
}

impl DeadReason {
    /// The reason as it is saved in the store.
    pub fn as_str(&self) -> &str {
        match self {
            Self::AttemptsExhausted => "attempts_exhausted",
            Self::GaveUp => "gave_up",
            Self::AnswerUnreadable => "answer_unreadable",
            Self::Undecodable => "undecodable",
            Self::UnknownKind => "unknown_kind",
            Self::Other(reason) => reason,
        }
    }

    /// The reason saved as `text`.
    fn parse(text: &str) -> Self {
        match text {
            "attempts_exhausted" => Self::AttemptsExhausted,
            "gave_up" => Self::GaveUp,
            "answer_unreadable" => Self::AnswerUnreadable,
            "undecodable" => Self::Undecodable,
            "unknown_kind" => Self::UnknownKind,
            other => Self::Other(other.into()),
        }
    }
}

impl fmt::Display for DeadReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::AttemptsExhausted => "its attempts are used up",
            Self::GaveUp => "it gave up",
            Self::AnswerUnreadable => {
                "Discord did what it asked for, but the answer could not be read"
            }
            Self::Undecodable => "its saved form cannot be read",
            Self::UnknownKind => "no worker knows its type",
            Self::Other(reason) => reason,
        })
    }
}

/// A job in the dead set, from [`Jobs::list_dead`].
///
/// [`Jobs::list_dead`]: super::Jobs::list_dead
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DeadJob {
    /// The job's ID; give it to [`Jobs::retry_dead`] or
    /// [`Jobs::delete_dead`].
    ///
    /// [`Jobs::retry_dead`]: super::Jobs::retry_dead
    /// [`Jobs::delete_dead`]: super::Jobs::delete_dead
    pub id: JobId,
    /// The job's [name](super::JobHandler::NAME), or `None` when the saved job is
    /// not in a known format.
    pub name: Option<String>,
    /// The version of the payload's saved form
    /// ([`JobHandler::VERSION`]), or 0 when [`name`](Self::name) is
    /// `None`.
    ///
    /// [`JobHandler::VERSION`]: super::JobHandler::VERSION
    pub version: u32,
    /// The payload as JSON, or the saved bytes as they are when
    /// [`name`](Self::name) is `None`. Read it with
    /// [`payload_as`](Self::payload_as).
    pub payload: Vec<u8>,
    /// How many attempts the job used.
    pub attempt: u32,
    /// Why the job is dead.
    pub reason: DeadReason,
    /// The newest failed attempts, oldest first, at most
    /// [`MAX_ERRORS`](rda_store::queue::MAX_ERRORS).
    pub errors: Vec<AttemptError>,
    /// When the job died (store time).
    pub died_at: Timestamp,
}

impl DeadJob {
    pub(super) fn from_store(dead: rda_store::queue::DeadJob) -> Self {
        let (name, version, payload) = manage::split(dead.payload);
        Self {
            id: dead.id,
            name,
            version,
            payload,
            attempt: dead.attempt,
            reason: DeadReason::parse(&dead.reason),
            errors: dead.errors,
            died_at: timestamp(dead.died_at),
        }
    }

    /// The payload parsed as `T`, usually the job's
    /// [`Payload`](super::JobHandler::Payload) type.
    ///
    /// # Errors
    ///
    /// An error when the payload does not parse as `T`.
    pub fn payload_as<T: DeserializeOwned>(&self) -> Result<T> {
        let mut bytes = self.payload.clone();
        Ok(rda_model::json::from_slice(&mut bytes)?)
    }
}
