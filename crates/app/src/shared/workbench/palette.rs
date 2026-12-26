//! Command palette entries shared between the desktop and web clients.
//!
//! Each client supplies its own panel-opening callbacks through
//! [`PaletteHandlers`] and appends any platform-specific commands.

use std::rc::Rc;

use gpui_kit::{App, Context, Window};

use crate::i18n::{tr, tr_aliases};
use crate::shared::workbench::{ClientCommand, Hooks, Workbench};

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

/// Builds a single palette command entry from an i18n key, automatically
/// indexing translations in all other languages for cross-language search.
pub fn command<B: Hooks>(
    key: &str,
    run: impl Fn(&mut Workbench<B>, &mut Window, &mut Context<Workbench<B>>) + 'static,
) -> ClientCommand<B> {
    ClientCommand {
        title: tr(key),
        aliases: tr_aliases(key),
        run: Rc::new(run),
    }
}

/// Returns the palette commands shared by both desktop and web clients for the
/// current workbench state.
pub fn shared_commands<
    B: Hooks + crate::shared::tags::References + crate::shared::transfer::Transfer,
>(
    workbench: &Workbench<B>,
    handlers: PaletteHandlers<B>,
    cx: &App,
) -> Vec<ClientCommand<B>> {
    let mut commands = Vec::new();
    if workbench.editor.is_some() {
        commands.extend([
            command("tree.share", handlers.share),
            command("history.menu", handlers.history),
        ]);
    }
    if workbench.editor.is_some() && workbench.can_edit_open(cx) {
        commands.extend([
            command("tags.menu", crate::shared::tags::open_details),
            command("tree.attach_menu", handlers.attach_file),
            command("tree.move_menu", crate::shared::moving::choose_move_target),
            command("tree.move_to_trash", crate::shared::moving::trash_target),
        ]);
    }
    if let Some(workspace) = workbench.workspace {
        commands.extend([
            command("members.menu", handlers.members),
            command("audit.menu", |this: &mut Workbench<B>, window, cx| {
                this.open_workspace_dialog(Some("audit"), window, cx);
            }),
            command(
                "transfer.import_menu",
                crate::shared::transfer::start_import,
            ),
        ]);
        if workbench.can_export_in(workspace) {
            commands.push(command(
                "transfer.export_menu",
                crate::shared::transfer::confirm_export,
            ));
        }
        commands.extend([
            command("tree.trash", handlers.show_trash),
            command(
                "workspace.settings",
                |this: &mut Workbench<B>, window, cx| {
                    this.open_workspace_dialog(None, window, cx);
                },
            ),
        ]);
    }
    commands.push(command("account.menu", handlers.account));
    if let Some(plugins) = handlers.plugins {
        commands.push(command("plugins.menu", plugins));
    }
    commands
}
