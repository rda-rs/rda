//! Discord limits: maximum lengths and counts of what a bot sends.
//!
//! Lengths count characters, counts count items. Most values come from
//! Discord's OpenAPI schema; the rest name their documentation source. A few
//! are marked provisional where the schema and the documentation disagree.
//! Builders check these before sending, so an oversized value fails locally
//! with a clear error instead of a `400 Bad Request`.
//!
//! # Examples
//!
//! ```
//! use rda_model::limits;
//!
//! let title = "Weekly report";
//! assert!(title.chars().count() <= limits::EMBED_TITLE);
//! ```

pub use crate::generated::limits::*;
