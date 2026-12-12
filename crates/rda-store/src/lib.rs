//! Storage capability traits (key-value, lease, queue, blob), the domain stores built on them, an in-memory backend and a conformance test suite for backend authors.
//!
//! This crate is part of RDA and is in early development. So far it has
//! [`identify`], the identify queue that paces new gateway sessions.

pub mod identify;
