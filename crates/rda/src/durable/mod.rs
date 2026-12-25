//! The target-independent parts of the Durable Objects of `rda::workers`
//! (feature `worker-09`): message formats and state machines, compiled on
//! every target so they are tested natively. Only the wasm32 adapter uses
//! them.

#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

pub(crate) mod buckets;
pub(crate) mod logs;
pub(crate) mod queue_wire;
