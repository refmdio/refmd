//! The desktop's own commands in the command palette (F-EDIT-4): delegates
//! shared commands to [`crate::shared::palette`] and appends desktop-only
//! entries.

use gpui_kit::App;

use super::backend::Backend;
use super::workbench::Workbench;
use crate::i18n::tr;
use crate::shared::palette::{PaletteHandlers, command, shared_commands};
use crate::shared::workbench::ClientCommand;

/// The commands the palette offers now: those of the open document only
/// while one is open, and of the workspace only while one is selected.
pub fn commands(workbench: &Workbench, cx: &App) -> Vec<ClientCommand<Backend>> {
    let mut commands = shared_commands(
        workbench,
        PaletteHandlers {
            share: |this, window, cx| this.share_target(window, cx),
            history: |this, window, cx| this.open_history(window, cx),
            attach_file: |this, window, cx| this.attach_file(window, cx),
            members: |this, window, cx| this.open_members(window, cx),
            show_trash: |this, window, cx| this.show_trash(window, cx),
            account: |this, window, cx| this.open_account(window, cx),
            plugins: Some(|this, window, cx| this.open_plugins(window, cx)),
        },
        cx,
    );
    commands.extend([
        command(tr("notifications.title"), |this, window, cx| {
            this.open_notifications(window, cx);
        }),
        command(tr("preferences.menu"), |this, window, cx| {
            this.open_preferences(window, cx);
        }),
    ]);
    commands
}
