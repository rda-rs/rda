//! [`StoreError`], the error every store capability returns.

use std::error::Error;
use std::fmt;

use rda_base::error::{Culprit, RetryClass};

/// What kind of failure a [`StoreError`] is.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum StoreErrorKind {
    /// A conditional write lost: a compare-and-set precondition did not hold,
    /// a lease is no longer held by the caller, or a job claim has expired or
    /// was taken over. The store is healthy; re-read and decide again.
    Conflict,
    /// The backend could not be reached or failed to read or write (I/O error,
    /// disk full, connection lost, a background task died). Retrying with
    /// backoff may help.
    Unavailable,
    /// Stored data could not be decoded: the file was damaged or written by an
    /// incompatible version. Retrying does not help.
    Corrupt,
    /// The backend refuses what was to be written because it is too large
    /// (a message broker's limit, for example). Retrying the same write does
    /// not help; the backend's limit can usually be raised.
    TooLarge,
    /// The call itself is wrong, whatever the store holds: a blob name that
    /// is not allowed (see [`blob::check_name`](crate::blob::check_name)),
    /// a blob writer used after one of its writes failed, or a role the
    /// store was not given. Also a backend set up wrong for it: tables that
    /// are missing, a login the server refuses, or an account that may not do
    /// what the call needs. Retrying does not help; the message says what to
    /// change.
    Invalid,
    /// This store cannot do what was asked: an optional method that a store of
    /// your own does not implement, for example. Retrying does not help; use
    /// a store that can do it, or implement the method.
    Unsupported,
}

/// A store operation failed.
///
/// Use [`kind`](Self::kind) to tell a lost compare-and-set
/// ([`Conflict`](StoreErrorKind::Conflict)), which is part of normal
/// operation, from a backend failure.
///
/// # Examples
///
/// ```
/// use rda_store::{StoreError, StoreErrorKind};
///
/// let error = StoreError::new(StoreErrorKind::Conflict, "the value changed");
/// assert!(error.is_conflict());
/// assert_eq!(error.to_string(), "store conflict: the value changed");
/// ```
#[derive(Debug)]
pub struct StoreError {
    kind: StoreErrorKind,
    message: Box<str>,
    source: Option<Box<dyn Error + Send + Sync + 'static>>,
}

impl StoreError {
    /// An error of `kind` with a message saying what went wrong.
    pub fn new(kind: StoreErrorKind, message: impl Into<Box<str>>) -> Self {
        Self {
            kind,
            message: message.into(),
            source: None,
        }
    }

    /// Attaches the underlying error, returned by [`Error::source`].
    #[must_use]
    pub fn with_source(mut self, source: impl Error + Send + Sync + 'static) -> Self {
        self.source = Some(Box::new(source));
        self
    }

    /// A [`Conflict`](StoreErrorKind::Conflict) error.
    pub fn conflict(message: impl Into<Box<str>>) -> Self {
        Self::new(StoreErrorKind::Conflict, message)
    }

    /// An [`Unavailable`](StoreErrorKind::Unavailable) error.
    pub fn unavailable(message: impl Into<Box<str>>) -> Self {
        Self::new(StoreErrorKind::Unavailable, message)
    }

    /// A [`Corrupt`](StoreErrorKind::Corrupt) error.
    pub fn corrupt(message: impl Into<Box<str>>) -> Self {
        Self::new(StoreErrorKind::Corrupt, message)
    }

    /// An [`Invalid`](StoreErrorKind::Invalid) error.
    pub fn invalid(message: impl Into<Box<str>>) -> Self {
        Self::new(StoreErrorKind::Invalid, message)
    }

    /// An [`Unsupported`](StoreErrorKind::Unsupported) error.
    pub fn unsupported(message: impl Into<Box<str>>) -> Self {
        Self::new(StoreErrorKind::Unsupported, message)
    }

    /// What kind of failure this is.
    pub fn kind(&self) -> StoreErrorKind {
        self.kind
    }

    /// What went wrong, without the kind, which the `Display` text puts
    /// first: to make another error from this one, for example.
    ///
    /// ```
    /// use rda_store::StoreError;
    ///
    /// let error = StoreError::unavailable("the server hung up");
    /// assert_eq!(error.message(), "the server hung up");
    /// ```
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Whether this is a lost conditional write
    /// ([`Conflict`](StoreErrorKind::Conflict)).
    pub fn is_conflict(&self) -> bool {
        self.kind == StoreErrorKind::Conflict
    }

    /// Whether retrying makes sense: never for a conflict (the caller must
    /// re-read first), corrupt data or a call that cannot work or that the
    /// store does not support, with backoff for an unavailable backend.
    pub fn retry_class(&self) -> RetryClass {
        match self.kind {
            StoreErrorKind::Unavailable => RetryClass::Backoff,
            StoreErrorKind::Conflict
            | StoreErrorKind::Corrupt
            | StoreErrorKind::TooLarge
            | StoreErrorKind::Invalid
            | StoreErrorKind::Unsupported => RetryClass::Never,
        }
    }

    /// Who is responsible: a conflict is a [`Developer`](Culprit::Developer)
    /// matter when it reaches a handler unhandled, and so is an
    /// [invalid](StoreErrorKind::Invalid) call and one the store does
    /// [not support](StoreErrorKind::Unsupported); everything else is
    /// [`Infra`](Culprit::Infra).
    pub fn culprit(&self) -> Culprit {
        match self.kind {
            StoreErrorKind::Conflict | StoreErrorKind::Invalid | StoreErrorKind::Unsupported => {
                Culprit::Developer
            }
            StoreErrorKind::Unavailable | StoreErrorKind::Corrupt | StoreErrorKind::TooLarge => {
                Culprit::Infra
            }
        }
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self.kind {
            StoreErrorKind::Conflict => "store conflict",
            StoreErrorKind::Unavailable => "the store is unavailable",
            StoreErrorKind::Corrupt => "stored data is corrupt",
            StoreErrorKind::TooLarge => "too large for the store",
            StoreErrorKind::Invalid => "invalid use of the store",
            StoreErrorKind::Unsupported => "not supported by the store",
        };
        write!(f, "{what}: {}", self.message)
    }
}

impl Error for StoreError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &(dyn Error + 'static))
    }
}
