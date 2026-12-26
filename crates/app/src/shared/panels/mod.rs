//! Panels shared by both clients over [`super::manage::Manage`]: the members
//! of a workspace, the share links of a document, the devices of the
//! account, and the trash.

pub mod account_reset;
pub mod audit;
pub mod devices;
pub mod enroll_view;
pub mod general;
pub mod git_sync;
pub mod git_sync_targets;
pub mod history;
pub mod history_diff;
pub mod incompatible;
pub mod install_ui;
pub mod members;
pub mod roles;
pub mod settings_view;
pub mod share_popover;
pub mod sharing;
pub mod trash;
pub mod workspace_sharing;

/// Formats a byte count into a human-readable string (B / KiB / MiB / GiB).
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.1} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Renders a semantic-token storage usage progress bar.
pub fn usage_bar(used: u64, limit: Option<u64>, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let label = match limit {
        Some(max) if max > 0 => format!("{} / {}", format_bytes(used), format_bytes(max)),
        _ => format_bytes(used),
    };
    let ratio = limit
        .filter(|&max| max > 0)
        .map(|max| (used as f32 / max as f32).clamp(0.0, 1.0));
    let bar_color = match ratio {
        Some(r) if r >= 0.95 => theme.danger,
        Some(r) if r >= 0.80 => theme.warning,
        _ => theme.primary,
    };
    v_flex()
        .w_full()
        .gap_1()
        .child(
            gpui_kit::component::label::Label::new(label)
                .text_sm()
                .text_color(theme.foreground),
        )
        .when_some(ratio, |this, r| {
            this.child(
                div()
                    .w_full()
                    .h(px(6.))
                    .rounded_full()
                    .bg(theme.muted)
                    .overflow_hidden()
                    .child(div().h_full().w(relative(r)).bg(bar_color)),
            )
        })
        .into_any_element()
}

use gpui_kit::component::{ActiveTheme as _, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// Says, while the server can't be reached, that what a panel changes
/// waits for a connection (requirement 2.4).
pub fn offline_notice(connected: bool, cx: &App) -> Option<AnyElement> {
    (!connected).then(|| {
        let message = crate::i18n::tr("offline.needs_connection");
        h_flex()
            .id("offline-notice")
            .test_support()
            .role(Role::Status)
            .aria_label(message.clone())
            .gap_2()
            .items_start()
            .child(
                gpui_kit::component::Icon::new(IconName::TriangleAlert)
                    .text_color(cx.theme().warning),
            )
            // The message wraps within the panel's width.
            .child(div().flex_1().min_w_0().text_sm().child(message))
            .into_any_element()
    })
}
