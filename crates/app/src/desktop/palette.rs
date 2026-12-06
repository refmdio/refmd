//! The desktop's own commands in the command palette (F-EDIT-4): what its
//! document bar, document menu, workspace menu, account menu, and status
//! bar do, so that every command is listed and reached from the keyboard.

use std::rc::Rc;

use gpui_kit::{App, SharedString};

use super::backend::Backend;
use super::workbench::Workbench;
use crate::i18n::tr;
use crate::shared::workbench::ClientCommand;

fn command(
    title: SharedString,
    run: impl Fn(&mut Workbench, &mut gpui_kit::Window, &mut gpui_kit::Context<Workbench>) + 'static,
) -> ClientCommand<Backend> {
    (title, Rc::new(run))
}

/// The commands the palette offers now: those of the open document only
/// while one is open, and of the workspace only while one is selected.
pub fn commands(workbench: &Workbench, cx: &App) -> Vec<ClientCommand<Backend>> {
    let mut commands = Vec::new();
    if workbench.editor.is_some() {
        commands.extend([
            command(tr("tree.share"), |this, window, cx| {
                this.share_target(window, cx)
            }),
            command(tr("comments.title"), |this, window, cx| {
                this.toggle_comments(window, cx)
            }),
            command(tr("history.menu"), |this, window, cx| {
                this.open_history(window, cx)
            }),
        ]);
    }
    // Changing the open document, only where it may be changed.
    if workbench.editor.is_some() && workbench.can_edit_open(cx) {
        commands.extend([
            command(tr("tags.menu"), crate::shared::tags::open_details),
            command(tr("tree.attach_menu"), |this, window, cx| {
                this.attach_file(window, cx)
            }),
            command(
                tr("tree.move_menu"),
                crate::shared::moving::choose_move_target,
            ),
            command(
                tr("tree.move_to_trash"),
                crate::shared::moving::trash_target,
            ),
        ]);
    }
    if workbench.workspace.is_some() {
        commands.extend([
            command(tr("members.menu"), |this, window, cx| {
                this.open_members(window, cx)
            }),
            command(tr("audit.menu"), |this, window, cx| {
                this.open_workspace_dialog(Some("audit"), window, cx);
            }),
            command(
                tr("transfer.import_menu"),
                crate::shared::transfer::start_import,
            ),
            command(
                tr("transfer.export_menu"),
                crate::shared::transfer::confirm_export,
            ),
            command(tr("tree.trash"), |this, window, cx| {
                this.show_trash(window, cx)
            }),
            command(tr("workspace.settings"), |this, window, cx| {
                this.open_workspace_dialog(None, window, cx);
            }),
        ]);
    }
    commands.extend([
        command(tr("notifications.title"), |this, window, cx| {
            this.open_notifications(window, cx);
        }),
        command(tr("account.menu"), |this, window, cx| {
            this.open_account(window, cx)
        }),
        command(tr("preferences.menu"), |this, window, cx| {
            this.open_preferences(window, cx);
        }),
        command(tr("plugins.menu"), |this, window, cx| {
            this.open_plugins(window, cx)
        }),
    ]);
    commands
}
