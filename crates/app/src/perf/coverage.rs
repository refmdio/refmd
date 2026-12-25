//! Compile-time exhaustiveness guard for RefMD's user-facing UI enumerations
//! (`Command`, `LeftView`, `RightView`, `layout::Mode`).
//!
//! Uses wildcard-free `match` statements so adding any new UI command, view,
//! or mode forces explicit classification. Every `Measured(...)` pattern is
//! also verified against real emitted metrics in `Refmd.Perf.Coverage`.

use crate::shared::commands::Command;
use crate::shared::layout::Mode;
use crate::shared::shell::{LeftView, RightView};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PerfCoverage {
    /// Directly exercised by the named real benchmark metric (or `e2e.*.<scenario>`).
    Measured(&'static str),
    /// Explicitly exempted with an architectural justification.
    Exempt(&'static str),
}

/// Exhaustive classification of ALL `Command` variants (NO `_ =>` wildcard!).
pub(crate) const fn command_coverage(cmd: Command) -> PerfCoverage {
    use PerfCoverage::{Exempt, Measured};
    match cmd {
        // Modals, palettes, pickers, shortcuts
        Command::ShowCommands => Measured("e2e.*.overlays_sweep"),
        Command::KeyboardShortcuts => Measured("e2e.*.settings_all_pages_sweep"),
        Command::GoToDocument => Measured("e2e.*.overlays_sweep"),
        Command::SwitchWorkspace => Measured("e2e.*.workspace_switch"),

        // Document & workspace CRUD lifecycle
        Command::NewDocument => Measured("e2e.*.document_crud_lifecycle"),
        Command::NewFolder => Measured("e2e.*.document_crud_lifecycle"),
        Command::NewWorkspace => Measured("e2e.*.workspace_switch"),
        Command::ExtractToNewNote => Measured("e2e.*.document_crud_lifecycle"),
        Command::MergeWithDocument => Measured("e2e.*.document_crud_lifecycle"),
        Command::OpenDailyNote => Measured("plugins.journal_search_event"),
        Command::NewTemporaryNote => Measured("e2e.*.document_crud_lifecycle"),
        Command::SaveTemporaryNote => Measured("e2e.*.document_crud_lifecycle"),

        // Search, find, replace, navigation
        Command::SearchDocuments => Measured("e2e.*.search_workspace"),
        Command::FindInDocument => Measured("ui.find_matches_ascii_100kib"),
        Command::ReplaceInDocument => Measured("ui.find_matches_ascii_100kib"),
        Command::GoBack => Measured("e2e.*.open_cached_large_doc"),
        Command::GoForward => Measured("e2e.*.open_cached_large_doc"),
        Command::LinkToDocument => Measured("model.quick_open_fuzzy"),

        // Editor modes & Neovim
        Command::EditSource => Measured("e2e.*.mode_sweep"),
        Command::EditRendered => Measured("e2e.*.mode_sweep"),
        Command::ShowPreview => Measured("e2e.*.mode_sweep"),
        Command::TogglePreview => Measured("e2e.*.mode_sweep"),
        Command::ToggleNvimMode => Measured("nvim.wasi_cold_start"),

        // Sidebars, comments, graph, themes
        Command::ToggleLeftSidebar => Measured("e2e.*.sidebar_views_sweep"),
        Command::ToggleRightSidebar => Measured("e2e.*.sidebar_views_sweep"),
        Command::ToggleBookmark => Measured("e2e.*.sidebar_views_sweep"),
        Command::AddComment => Measured("engine.comments_list_50"),
        Command::ToggleComments => Measured("e2e.*.sidebar_views_sweep"),
        Command::OpenGraphView => Measured("e2e.*.overlays_sweep"),
        Command::OpenLocalGraphView => Measured("ui.graph_compute_layout"),
        Command::UseDefaultTheme => Measured("e2e.*.settings_all_pages_sweep"),

        // Git sync (enabled in L3 seed so feature:git-sync page is genuinely rendered)
        Command::GitSyncNow => Measured("git_sync.pack_write_200docs"),
        Command::GitConfigure => Measured("e2e.*.settings_all_pages_sweep"),

        // Templates / text inserts (templates feature enabled in L3 seed)
        Command::InsertTemplate => Measured("e2e.*.settings_all_pages_sweep"),
        Command::InsertCurrentDate => Measured("e2e.*.editor_typing_large_doc"),
        Command::InsertCurrentTime => Measured("e2e.*.editor_typing_large_doc"),

        // Layout / pane / tab / zoom state mutations (O(1) layout tree operations)
        Command::NewTab => Exempt("O(1) empty tab slot allocation"),
        Command::CloseTab => Measured("e2e.*.open_cached_large_doc"),
        Command::NextTab => Measured("e2e.*.open_cached_large_doc"),
        Command::PreviousTab => Measured("e2e.*.open_cached_large_doc"),
        Command::SplitView => Exempt("O(1) split layout flag"),
        Command::SplitRight => Exempt("O(1) pane split"),
        Command::SplitDown => Exempt("O(1) pane split"),
        Command::FocusNextPane => Exempt("O(1) focus transfer"),
        Command::FocusPreviousPane => Exempt("O(1) focus transfer"),
        Command::MoveTabToNextPane => Exempt("O(1) layout tree move"),
        Command::ClosePane => Exempt("O(1) pane removal"),
        Command::GrowPane => Exempt("O(1) pane ratio step"),
        Command::ShrinkPane => Exempt("O(1) pane ratio step"),
        Command::SaveWorkspaceLayout => Exempt("small JSON setting write"),
        Command::LoadWorkspaceLayout => Exempt("small JSON setting read"),
        Command::ActivateDecoration => Exempt("delegates to open_document or plugin command"),
        Command::ZoomIn => Exempt("O(1) font scale constant"),
        Command::ZoomOut => Exempt("O(1) font scale constant"),
        Command::ResetZoom => Exempt("O(1) font scale reset"),
    }
}

/// Exhaustive classification of ALL `LeftView` variants (NO `_ =>` wildcard!).
pub(crate) const fn left_view_coverage(view: LeftView) -> PerfCoverage {
    use PerfCoverage::Measured;
    match view {
        LeftView::Files => Measured("e2e.*.sidebar_views_sweep"),
        LeftView::Search => Measured("e2e.*.sidebar_views_sweep"),
        LeftView::Bookmarks => Measured("e2e.*.sidebar_views_sweep"),
        LeftView::Plugin => Measured("plugins.bases_open_query"),
    }
}

/// Exhaustive classification of ALL `RightView` variants (NO `_ =>` wildcard!).
pub(crate) const fn right_view_coverage(view: RightView) -> PerfCoverage {
    use PerfCoverage::Measured;
    match view {
        RightView::Outline => Measured("e2e.*.sidebar_views_sweep"),
        RightView::Links => Measured("e2e.*.sidebar_views_sweep"),
        RightView::Comments => Measured("e2e.*.sidebar_views_sweep"),
        RightView::Plugin => Measured("plugins.slides_50_keystroke"),
    }
}

/// Exhaustive classification of ALL `layout::Mode` variants (NO `_ =>` wildcard!).
pub(crate) const fn mode_coverage(mode: Mode) -> PerfCoverage {
    use PerfCoverage::Measured;
    match mode {
        Mode::Rendered => Measured("e2e.*.mode_sweep"),
        Mode::Source => Measured("e2e.*.mode_sweep"),
        Mode::Preview => Measured("e2e.*.mode_sweep"),
    }
}

/// Collects every distinct `Measured(...)` pattern declared by this crate so
/// `Refmd.Perf.Coverage` can verify that 100% of them exist in real snapshots.
pub(crate) fn all_measured_patterns() -> Vec<&'static str> {
    let mut out = std::collections::BTreeSet::new();
    for cmd in Command::ALL {
        if let PerfCoverage::Measured(m) = command_coverage(cmd) {
            out.insert(m);
        }
    }
    for v in [
        LeftView::Files,
        LeftView::Search,
        LeftView::Bookmarks,
        LeftView::Plugin,
    ] {
        if let PerfCoverage::Measured(m) = left_view_coverage(v) {
            out.insert(m);
        }
    }
    for v in [
        RightView::Outline,
        RightView::Links,
        RightView::Comments,
        RightView::Plugin,
    ] {
        if let PerfCoverage::Measured(m) = right_view_coverage(v) {
            out.insert(m);
        }
    }
    for m in [Mode::Rendered, Mode::Source, Mode::Preview] {
        if let PerfCoverage::Measured(name) = mode_coverage(m) {
            out.insert(name);
        }
    }
    out.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perf_coverage_all_enumerations_classified() {
        let mut measured = 0usize;
        let mut exempt = 0usize;
        for cmd in Command::ALL {
            match command_coverage(cmd) {
                PerfCoverage::Measured(name) => {
                    assert!(!name.is_empty(), "empty metric name for {cmd:?}");
                    measured += 1;
                }
                PerfCoverage::Exempt(reason) => {
                    assert!(!reason.is_empty(), "empty exemption reason for {cmd:?}");
                    exempt += 1;
                }
            }
        }
        assert_eq!(measured + exempt, Command::ALL.len());
        assert!(measured >= 35, "expected >= 35 measured commands");

        let patterns = all_measured_patterns();
        assert!(!patterns.is_empty());
        // If `REFMD_PERF_VERIFY_SNAPSHOT` is set, mechanically assert EVERY
        // declared `Measured(...)` pattern actually exists in that snapshot JSON!
        if let Ok(path) = std::env::var("REFMD_PERF_VERIFY_SNAPSHOT") {
            let text = std::fs::read_to_string(&path).expect("read snapshot json");
            let snap: serde_json::Value = serde_json::from_str(&text).expect("parse snapshot json");
            let emitted: std::collections::BTreeSet<String> = snap["metrics"]
                .as_array()
                .expect("metrics array")
                .iter()
                .filter_map(|m| m["name"].as_str().map(str::to_owned))
                .collect();
            let mut missing = Vec::new();
            for pat in &patterns {
                if let Some(suffix) = pat.strip_prefix("e2e.*.") {
                    for plat in ["desktop", "web"] {
                        let full = format!("e2e.{plat}.{suffix}");
                        if !emitted.contains(&full) {
                            missing.push(full);
                        }
                    }
                } else if !emitted.contains(*pat) {
                    missing.push((*pat).to_owned());
                }
            }
            assert!(
                missing.is_empty(),
                "perf::coverage::Measured patterns missing from snapshot {path}: {missing:?}"
            );
        }
    }
}
