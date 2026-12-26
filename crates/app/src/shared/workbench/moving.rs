//! Moving the open document or the shown folder into another folder, and
//! moving it to the trash, from the document menu of either client.

use crate::shared::theme_parts::dialog_part;
use gpui_kit::component::WindowExt as _;
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::backend::{Backend, settle_in};
use crate::shared::model::ItemId;
use crate::shared::text::display_title;
use crate::shared::workbench::{Hooks, Place, Workbench};

/// The resource the move and trash commands act on: the open document, or
/// the shown folder.
pub fn target<B: Backend + Hooks>(workbench: &Workbench<B>, cx: &App) -> Option<ItemId> {
    match (&workbench.editor, workbench.place) {
        (Some(editor), _) => Some(editor.read(cx).resource()),
        (None, Place::Folder(folder)) => Some(folder),
        _ => None,
    }
}

/// The folder titles of a folder and the folders it is in, joined by ` / `.
pub fn path_of<B: Backend + Hooks>(workbench: &Workbench<B>, folder: ItemId) -> String {
    let mut parts = Vec::new();
    let mut current = Some(folder);
    while let Some(id) = current {
        let Some(document) = workbench
            .documents
            .iter()
            .find(|document| document.resource == id)
        else {
            break;
        };
        parts.push(display_title(&document.title).to_string());
        if parts.len() > 32 {
            break;
        }
        current = document.parent;
    }
    parts.reverse();
    parts.join(" / ")
}

/// The folders the target can move into, by path, after the top level:
/// every folder except the target and what is beneath it.
pub fn choices<B: Backend + Hooks>(
    workbench: &Workbench<B>,
    target: ItemId,
) -> Vec<(Option<ItemId>, String)> {
    let beneath = |id: ItemId| {
        let mut current = Some(id);
        let mut steps = 0;
        while let Some(step) = current {
            if step == target {
                return true;
            }
            steps += 1;
            if steps > 1024 {
                return false;
            }
            current = workbench
                .documents
                .iter()
                .find(|document| document.resource == step)
                .and_then(|document| document.parent);
        }
        false
    };
    let mut choices: Vec<(Option<ItemId>, String)> = vec![(None, tr("tree.top_level").to_string())];
    for folder in workbench
        .documents
        .iter()
        .filter(|document| document.is_folder() && !beneath(document.resource))
    {
        choices.push((Some(folder.resource), path_of(workbench, folder.resource)));
    }
    choices[1..].sort_by(|a, b| a.1.cmp(&b.1));
    choices
}

/// Opens the dialog that chooses where the open document or shown folder
/// moves.
pub fn choose_move_target<B: Backend + Hooks>(
    workbench: &mut Workbench<B>,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    if let Some(target) = target(workbench, cx) {
        choose_move(workbench, target, window, cx);
    }
}

/// Opens the dialog that chooses where a document or folder moves.
pub fn choose_move<B: Backend + Hooks>(
    workbench: &mut Workbench<B>,
    target: ItemId,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    let choices = choices(workbench, target);
    let this = cx.entity().downgrade();
    let name = workbench
        .documents
        .iter()
        .find(|document| document.resource == target)
        .map(|document| display_title(&document.title))
        .unwrap_or_default();
    window.open_dialog(
        cx,
        dialog_part(move |dialog, window, cx| {
            let this = this.clone();
            dialog
                .title(tr_with("tree.move_title", &[("name", &name)]))
                .w(crate::shared::settings_view::clamp_dialog_width(
                    px(420.),
                    window,
                ))
                .child(crate::shared::workbench::list_rows().gap_1().children(
                    choices.iter().enumerate().map(|(index, (parent, path))| {
                        let this = this.clone();
                        let parent = *parent;
                        crate::shared::workbench::list_row(
                            ("move-target", index),
                            Some(gpui_kit::component::IconName::Folder),
                            path.clone(),
                            None,
                            cx,
                        )
                        .on_click(move |_, window, cx| {
                            this.update(cx, |this, cx| {
                                move_target(this, target, parent, window, cx)
                            })
                            .ok();
                        })
                    }),
                ))
        }),
    );
}

/// Moves a resource into a folder, or to the top level.
pub fn move_target<B: Backend + Hooks>(
    workbench: &mut Workbench<B>,
    target: ItemId,
    parent: Option<ItemId>,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    let Some(workspace) = workbench.workspace else {
        return;
    };
    workbench.save_editor(cx);
    window.close_dialog(cx);
    let reply = workbench.backend.move_item(workspace, target, parent);
    settle_in(workbench, window, cx, reply, |this, result, window, cx| {
        finish(this, result, window, cx)
    });
}

/// Moves the open document or the shown folder to the trash.
pub fn trash_target<B: Backend + Hooks>(
    workbench: &mut Workbench<B>,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    if let Some(target) = target(workbench, cx) {
        trash(workbench, target, window, cx);
    }
}

/// Moves a document or folder to the trash, closing its tabs.
pub fn trash<B: Backend + Hooks>(
    workbench: &mut Workbench<B>,
    target: ItemId,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    let Some(workspace) = workbench.workspace else {
        return;
    };
    workbench.save_editor(cx);
    let reply = workbench.backend.trash(workspace, target);
    settle_in(
        workbench,
        window,
        cx,
        reply,
        move |this, result, window, cx| {
            if result.is_ok() {
                close_tabs_of(this, workspace, target, window, cx);
                if self::target(this, cx) == Some(target) {
                    this.editor = None;
                    this.place = Place::Nothing;
                }
            }
            finish(this, result, window, cx);
        },
    );
}

/// Closes every tab of a document, in every pane.
fn close_tabs_of<B: Backend + Hooks>(
    workbench: &mut Workbench<B>,
    workspace: ItemId,
    resource: ItemId,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    // Last first, so that the indices of the others stay the same.
    let mut tabs: Vec<_> = workbench
        .editing
        .layout
        .tabs()
        .into_iter()
        .filter(|(_, _, tab)| tab.document() == Some((workspace, resource)))
        .map(|(pane, index, _)| (pane, index))
        .collect();
    tabs.reverse();
    for (pane, index) in tabs {
        workbench.close_tab(pane, index, window, cx);
    }
}

/// Refreshes after a change, or reports its failure.
fn finish<B: Backend + Hooks>(
    workbench: &mut Workbench<B>,
    result: Result<(), String>,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    match result {
        Ok(()) => workbench.refresh_lists(cx),
        Err(error) => crate::shared::workbench::notify(window, error, cx),
    }
}
