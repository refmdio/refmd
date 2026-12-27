//! Desktop notification dialog trigger and OS-level notification dispatch,
//! delegating UI rendering, unread badge counting, and navigation to
//! [`crate::shared::notifications`].

use gpui_kit::*;

use super::backend::Backend;
use super::workbench::Workbench;
use crate::shared::notifications::NotificationsPanel;

impl Workbench {
    /// Opens the notifications sheet, and returns its panel.
    pub fn open_notifications(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<NotificationsPanel<Backend>> {
        self.open_shared_notifications(window, cx)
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
