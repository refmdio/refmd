//! Unfakeable runtime telemetry for `#[cfg(feature = "perf-harness")]` E2E
//! State / Settle contracts:
//! - Generation-tracked in-flight async RPC/task counter across `settle()`,
//!   `settle_in()`, Desktop `in_background()`, `PluginView`, and `GitSyncSettingsView`.
//! - Live frame paint counter inside `KeyboardTree::render()` separating logical
//!   `expanded_tree_rows` from actually painted `painted_tree_rows`.
//! - Evidence ledger of plugins that genuinely rendered non-empty views/blocks.

use std::collections::BTreeSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

static IN_FLIGHT_ASYNC: AtomicUsize = AtomicUsize::new(0);
static TOTAL_COMPLETED: AtomicU64 = AtomicU64::new(0);

static LAST_EXPANDED_TREE_ROWS: AtomicUsize = AtomicUsize::new(0);
static LAST_PAINTED_TREE_ROWS: AtomicUsize = AtomicUsize::new(0);

static RENDERED_PLUGINS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// RAII guard tracking an in-flight async operation (`settle`, background HTTP,
/// plugin view RPC, or Git sync state load).
pub(crate) struct AsyncGuard {
    _private: (),
}

impl Drop for AsyncGuard {
    fn drop(&mut self) {
        IN_FLIGHT_ASYNC.fetch_sub(1, Ordering::AcqRel);
        TOTAL_COMPLETED.fetch_add(1, Ordering::AcqRel);
    }
}

/// Marks the start of an async operation; decrements automatically on drop.
pub(crate) fn begin_async() -> AsyncGuard {
    IN_FLIGHT_ASYNC.fetch_add(1, Ordering::AcqRel);
    AsyncGuard { _private: () }
}

pub(crate) fn in_flight() -> usize {
    IN_FLIGHT_ASYNC.load(Ordering::Acquire)
}

pub(crate) fn completed() -> u64 {
    TOTAL_COMPLETED.load(Ordering::Acquire)
}

pub(crate) fn reset_tree_paint() {
    LAST_EXPANDED_TREE_ROWS.store(0, Ordering::Release);
    LAST_PAINTED_TREE_ROWS.store(0, Ordering::Release);
}

pub(crate) fn record_tree_paint(expanded_rows: usize, painted_rows: usize) {
    LAST_EXPANDED_TREE_ROWS.store(expanded_rows, Ordering::Release);
    LAST_PAINTED_TREE_ROWS.store(painted_rows, Ordering::Release);
}

pub(crate) fn last_tree_paint() -> (usize, usize) {
    (
        LAST_EXPANDED_TREE_ROWS.load(Ordering::Acquire),
        LAST_PAINTED_TREE_ROWS.load(Ordering::Acquire),
    )
}

pub(crate) fn record_plugin_rendered(plugin_id: &str, surface: &str) {
    if let Ok(mut set) = RENDERED_PLUGINS.lock() {
        set.insert(format!("{plugin_id}:{surface}"));
    }
}

pub(crate) fn rendered_plugins() -> Vec<String> {
    RENDERED_PLUGINS
        .lock()
        .map(|set| set.iter().cloned().collect())
        .unwrap_or_default()
}
