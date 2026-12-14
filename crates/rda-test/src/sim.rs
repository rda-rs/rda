//! Building blocks for deterministic simulations: a seeded random number
//! generator ([`SimRng`]) and a recorded, replayable [`Trace`].

mod rng;
mod trace;

pub use rng::SimRng;
pub use trace::{ParseTraceError, Trace, TraceDifference, TraceEntry, TraceKind};
