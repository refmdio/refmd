//! Consolidated performance benchmarks, opt-in E2E harness, runtime settle
//! tracking, and UI enum coverage guards for `app`.
//!
//! Zero bytes in production builds (`#[cfg(any(test, feature = "perf-harness"))]`).

#[cfg(feature = "perf-harness")]
pub(crate) mod track;

#[cfg(feature = "perf-harness")]
pub(crate) mod harness;

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) mod bench;

#[cfg(test)]
pub(crate) mod coverage;
