//! The web client's own commands in the command palette (F-EDIT-4): delegates
//! shared commands to [`crate::shared::palette`] and appends web-only entries.

use gpui_kit::App;

use super::panels;
use super::{Transport, WebBackend};
use crate::i18n::tr;
use crate::shared::palette::{PaletteHandlers, command, shared_commands};
use crate::shared::workbench::{ClientCommand, Workbench};

type Bench<T> = Workbench<WebBackend<T>>;

/// The commands the palette offers now: those of the open document only
/// while one is open, of the workspace only while one is selected, and those
/// that need something of the client only when it has it.
pub fn commands<T: Transport>(workbench: &Bench<T>, cx: &App) -> Vec<ClientCommand<WebBackend<T>>> {
    let mut commands = shared_commands(
        workbench,
        PaletteHandlers {
            share: Workbench::share_target,
            history: Workbench::open_history,
            attach_file: panels::attach_file,
            members: Workbench::open_members,
            show_trash: Workbench::show_trash,
            account: Workbench::open_account,
            plugins: workbench
                .backend
                .plugin_admin()
                .is_some()
                .then_some(Workbench::open_plugins),
        },
        cx,
    );
    if workbench.workspace.is_some() {
        commands.push(command(
            tr("transfer.import_zip_menu"),
            crate::shared::transfer::start_import_zip,
        ));
    }
    if workbench.backend.language.get().is_some() {
        commands.push(command(tr("language.menu"), panels::open_language));
    }
    commands.push(command(
        tr("notifications.title"),
        panels::open_notifications,
    ));
    commands
}
