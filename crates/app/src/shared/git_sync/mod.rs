//! Built-in Git synchronization feature (`FeatureId::GitSync`).
//!
//! Provides a unified [`AppGitHost`] adapter over [`GitSyncTransport`] (shared
//! across Desktop and Web), the native GPUI Settings -> Features -> Git sync
//! view ([`GitSyncSettingsView`]), and command-palette quick sync.

mod host;
mod render;
mod settings;

pub use host::{AppGitHost, GitSyncTransport};
pub use settings::GitSyncSettingsView;

use gpui_kit::*;
use refmd_git_sync::GitError;
use refmd_git_sync::config::Settings;
use refmd_git_sync::sync::synchronize;

use crate::i18n::tr;
use crate::shared::workbench::{Hooks, Workbench, notify};

/// Workspace data & device credential namespace used by the built-in Git sync
/// feature. Kept as `"org.refmd.git"` so existing workspaces preserve their
/// saved Git repository configuration, sync state, and credentials.
pub const GIT_SYNC_DATA_KEY: &str = "org.refmd.git";

pub(super) const MAX_SHOWN_CHANGES: usize = 20;
pub(super) const MAX_SHOWN_HISTORY: usize = 10;

/// Formats a Unix timestamp (seconds) as `YYYY-MM-DD HH:MM` in local time.
pub(super) fn format_timestamp(unix_secs: i64, tz_offset_minutes: i64) -> String {
    let local = unix_secs.saturating_add(tz_offset_minutes.saturating_mul(60));
    let days = local.div_euclid(86_400);
    let secs_of_day = local.rem_euclid(86_400);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let (year, m, d) = refmd_model::civil_from_days(days);
    format!("{year:04}-{m:02}-{d:02} {hour:02}:{minute:02}")
}

/// Triggers an immediate Git synchronization for the active workspace from the
/// command palette or ribbon.
pub fn run_quick_sync<B: Hooks>(
    workbench: &mut Workbench<B>,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    if !workbench.features.git_sync || workbench.is_guest() {
        return;
    }
    let Some(workspace) = workbench.workspace else {
        notify(window, tr("git_sync.open_workspace_hint"), cx);
        return;
    };
    let Some(mut host) = workbench.backend.git_sync_host(workspace) else {
        notify(window, tr("git_sync.unavailable"), cx);
        return;
    };
    let ws_id = workspace.encode();
    notify(window, tr("git_sync.syncing"), cx);
    cx.spawn_in(window, async move |this, cx| {
        let settings = Settings::default();
        let outcome = synchronize(host.as_mut(), &settings, &ws_id).await;
        let _ = this.update_in(cx, |_, window, cx| match outcome {
            Ok(done) => notify(window, done.summary(), cx),
            Err(GitError::NotConfigured) => {
                notify(window, tr("git_sync.state_unconfigured"), cx);
            }
            Err(err) => notify(window, err.to_string(), cx),
        });
    })
    .detach();
}
