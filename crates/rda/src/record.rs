//! Recording a running bot's traffic to a file, redacted, so a production
//! incident can be replayed in a test (feature `record`).
//!
//! [`Redactor`] removes secrets and personal data from the payloads
//! before anything is written.

pub mod redact;

pub use redact::Redactor;
