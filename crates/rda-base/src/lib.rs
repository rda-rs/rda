//! Core traits and types shared by every RDA crate.
//!
//! `rda-base` sits at the bottom of the RDA crate graph and has no async runtime
//! dependency. It defines the abstractions the rest of the library is written
//! against, so that protocol logic runs unchanged on tokio, in the browser
//! (WebAssembly) and under a deterministic test clock:
//!
//! - [`time`]: the [`Clock`](time::Clock) trait and the instant types
//!   [`Mono`](time::Mono), [`Wall`](time::Wall) and [`Boot`](time::Boot).
//! - [`rt`]: the [`Runtime`](rt::Runtime) trait for spawning tasks, and the
//!   [`MaybeSend`](rt::MaybeSend)/[`MaybeSync`](rt::MaybeSync) bounds.
//! - [`error`]: the classification axes [`RetryClass`](error::RetryClass) and
//!   [`Culprit`](error::Culprit) carried by every RDA error.
//! - [`metrics`]: the stable names of the metrics RDA reports, the
//!   [`MetricsSink`](metrics::MetricsSink) they are reported to and the
//!   [`Registry`](metrics::Registry) that renders them for Prometheus.
//! - [`skew`]: the [`SkewEstimator`](skew::SkewEstimator), which estimates how
//!   far the local clock is from Discord's.
//! - [`trace`]: the W3C [`TraceContext`](trace::TraceContext) that ties the
//!   work for one event together across processes, and the correlation ID
//!   of errors.
//!
//! Bot authors normally reach these types through the `rda` crate. Depend on
//! `rda-base` directly when implementing a runtime, a clock or a library that must
//! not pull in an executor.
#![doc(
    html_logo_url = "https://rda.rs/brand/mark.svg",
    html_favicon_url = "https://rda.rs/brand/favicon.svg"
)]
#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod error;
pub mod metrics;
pub mod rt;
mod service_links;
pub mod skew;
pub mod time;
pub mod trace;

#[doc(hidden)]
pub use service_links::is_service_link;
