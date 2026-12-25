//! Headless GPUI UI, editor, navigation, and lock-contention benchmarks.
//! Run with:
//! `cargo test -p app --features desktop --release --lib perf::bench::ui:: -- --ignored --nocapture --test-threads 1`

mod editor;
mod micro;
mod workbench;
