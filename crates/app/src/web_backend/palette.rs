//! The web client's own commands in the command palette (F-EDIT-4): what its
//! document commands and menu, workspace menu, and account menu do, so that
//! every command is listed and reached from the keyboard.

use std::rc::Rc;

use gpui_kit::{App, Context, SharedString, Window};

use super::panels;
use super::{Transport, WebBackend};
use crate::i18n::tr;
use crate::shared::workbench::{ClientCommand, Workbench};

type Bench<T> = Workbench<WebBackend<T>>;

fn command<T: Transport>(
    title: SharedString,
    run: impl Fn(&mut Bench<T>, &mut Window, &mut Context<Bench<T>>) + 'static,
) -> ClientCommand<WebBackend<T>> {
    (title, Rc::new(run))
}

/// The commands the palette offers now: those of the open document only
/// while one is open, of the workspace only while one is selected, and those
/// that need something of the client only when it has it.
pub fn commands<T: Transport>(workbench: &Bench<T>, cx: &App) -> Vec<ClientCommand<WebBackend<T>>> {
    let mut commands = Vec::new();
    if workbench.editor.is_some() {
        commands.extend([
            command(tr("tree.share"), panels::open_sharing),
            command(tr("comments.title"), panels::toggle_comments),
            command(tr("history.menu"), panels::open_history),
        ]);
    }
    // Changing the open document, only where it may be changed.
    if workbench.editor.is_some() && workbench.can_edit_open(cx) {
        commands.extend([
            command(tr("tags.menu"), crate::shared::tags::open_details),
            command(tr("tree.attach_menu"), panels::attach_file),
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
            command(tr("members.menu"), panels::open_members),
            command(tr("audit.menu"), |this: &mut Bench<T>, window, cx| {
                if let Some(workspace) = this.workspace {
                    crate::shared::audit::open_audit(this.backend.clone(), workspace, window, cx);
                }
            }),
            command(
                tr("transfer.import_menu"),
                crate::shared::transfer::start_import,
            ),
            command(
                tr("transfer.export_menu"),
                crate::shared::transfer::confirm_export,
            ),
            command(tr("tree.trash"), |this: &mut Bench<T>, _, cx| {
                panels::show_trash(this, cx)
            }),
        ]);
    }
    commands.push(command(tr("account.menu"), panels::open_devices));
    if let Some(store) = workbench.backend.language.get() {
        commands.push(command(
            tr("language.menu"),
            move |_: &mut Bench<T>, window, cx| panels::open_language(store, window, cx),
        ));
    }
    if workbench.backend.plugin_admin().is_some() {
        commands.push(command(tr("plugins.menu"), panels::open_plugins));
    }
    commands
}
