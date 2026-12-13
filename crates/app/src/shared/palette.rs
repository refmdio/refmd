//! Command palette entries shared between the desktop and web clients.
//!
//! Each client supplies its own panel-opening callbacks through
//! [`PaletteHandlers`] and appends any platform-specific commands.

use std::rc::Rc;

use gpui_kit::{App, Context, SharedString, Window};

use super::workbench::{ClientCommand, Hooks, Workbench};
use crate::i18n::tr;

/// Action callback for a palette command.
pub type PaletteAction<B> = fn(&mut Workbench<B>, &mut Window, &mut Context<Workbench<B>>);

/// Client-supplied handlers for the palette commands common to desktop and web.
pub struct PaletteHandlers<B: Hooks> {
    pub share: PaletteAction<B>,
    pub history: PaletteAction<B>,
    pub attach_file: PaletteAction<B>,
    pub members: PaletteAction<B>,
    pub show_trash: PaletteAction<B>,
    pub account: PaletteAction<B>,
    pub plugins: Option<PaletteAction<B>>,
}

/// Builds a single palette command entry.
pub fn command<B: Hooks>(
    title: SharedString,
    run: impl Fn(&mut Workbench<B>, &mut Window, &mut Context<Workbench<B>>) + 'static,
) -> ClientCommand<B> {
    (title, Rc::new(run))
}

/// Returns the palette commands shared by both desktop and web clients for the
/// current workbench state.
pub fn shared_commands<B: Hooks + super::tags::References + super::transfer::Transfer>(
    workbench: &Workbench<B>,
    handlers: PaletteHandlers<B>,
    cx: &App,
) -> Vec<ClientCommand<B>> {
    let mut commands = Vec::new();
    if workbench.editor.is_some() {
        commands.extend([
            command(tr("tree.share"), handlers.share),
            command(tr("history.menu"), handlers.history),
        ]);
    }
    if workbench.editor.is_some() && workbench.can_edit_open(cx) {
        commands.extend([
            command(tr("tags.menu"), super::tags::open_details),
            command(tr("tree.attach_menu"), handlers.attach_file),
            command(tr("tree.move_menu"), super::moving::choose_move_target),
            command(tr("tree.move_to_trash"), super::moving::trash_target),
        ]);
    }
    if let Some(workspace) = workbench.workspace {
        commands.extend([
            command(tr("members.menu"), handlers.members),
            command(tr("audit.menu"), |this: &mut Workbench<B>, window, cx| {
                this.open_workspace_dialog(Some("audit"), window, cx);
            }),
            command(tr("transfer.import_menu"), super::transfer::start_import),
        ]);
        if workbench.can_export_in(workspace) {
            commands.push(command(
                tr("transfer.export_menu"),
                super::transfer::confirm_export,
            ));
        }
        commands.extend([
            command(tr("tree.trash"), handlers.show_trash),
            command(
                tr("workspace.settings"),
                |this: &mut Workbench<B>, window, cx| {
                    this.open_workspace_dialog(None, window, cx);
                },
            ),
        ]);
    }
    commands.push(command(tr("account.menu"), handlers.account));
    if let Some(plugins) = handlers.plugins {
        commands.push(command(tr("plugins.menu"), plugins));
    }
    commands
}
