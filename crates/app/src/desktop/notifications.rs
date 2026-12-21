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

/// Dispatches a non-blocking OS-level desktop notification.
pub(crate) fn send_os_notification(title: &str, body: &str) {
    #[cfg(test)]
    {
        let _ = (title, body);
    }

    #[cfg(not(test))]
    {
        let title = title.chars().take(120).collect::<String>();
        let body = body.chars().take(320).collect::<String>();
        std::thread::spawn(move || {
            #[cfg(target_os = "linux")]
            {
                let _ = std::process::Command::new("notify-send")
                    .args(["-a", "RefMD", "--", &title, &body])
                    .status();
            }
            #[cfg(target_os = "macos")]
            {
                let _ = std::process::Command::new("osascript")
                    .args([
                        "-e",
                        "on run argv",
                        "-e",
                        "display notification (item 2 of argv) with title (item 1 of argv)",
                        "-e",
                        "end run",
                        "--",
                        &title,
                        &body,
                    ])
                    .status();
            }
            #[cfg(target_os = "windows")]
            {
                let _ = (title, body);
            }
        });
    }
}
