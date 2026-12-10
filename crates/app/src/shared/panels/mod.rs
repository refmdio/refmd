//! Panels shared by both clients over [`super::manage::Manage`]: the members
//! of a workspace, the share links of a document, the devices of the
//! account, and the trash.

pub mod devices;
pub mod members;
pub mod roles;
pub mod sharing;
pub mod trash;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{ActiveTheme as _, IconName, h_flex};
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
