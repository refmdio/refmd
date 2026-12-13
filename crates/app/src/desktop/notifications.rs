//! Desktop unread-notification badge counter and dialog trigger, delegating
//! UI rendering and navigation to [`crate::shared::notifications`].

use gpui_kit::*;

use super::backend::Backend;
use super::workbench::Workbench;
use crate::shared::notifications::{NotificationsPanel, open_notifications_dialog};

impl Workbench {
    /// The number of unread notifications, read again at most every few
    /// seconds, since opening notifications takes work.
    pub fn unread_notifications(&self) -> usize {
        let (checked, count) = self.extra.unread.get();
        if checked.is_some_and(|checked| checked.elapsed() < std::time::Duration::from_secs(5)) {
            return count;
        }
        let count = self
            .backend
            .engine()
            .notifications()
            .map(|items| items.iter().filter(|item| !item.read).count())
            .unwrap_or(0);
        self.extra
            .unread
            .set((Some(std::time::Instant::now()), count));
        count
    }

    /// Opens the notifications sheet, and returns its panel.
    pub fn open_notifications(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<NotificationsPanel<Backend>> {
        self.extra.unread.set((None, 0));
        open_notifications_dialog(
            self,
            |this| this.extra.unread.set((None, 0)),
            |this, window, cx| this.open_account(window, cx),
            window,
            cx,
        )
    }
}
