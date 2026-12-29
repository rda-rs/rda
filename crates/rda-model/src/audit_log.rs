//! Audit logs: guild audit logs: the record of administrative actions.
//!
//! The types here are generated from Discord's OpenAPI schema, with typed
//! access to the changes of an entry.

mod changes;
mod target;

pub use changes::ChangedRole;
pub use target::{AuditLogChangeKind, AuditLogTarget};

pub use crate::generated::audit_log::*;
