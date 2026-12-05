//! Importing Markdown files and folders, including Obsidian vaults, and
//! exporting documents and folders as Markdown files (requirement F-HIST-3).
//! The client picks the files: the desktop from its file system, the web
//! client from the browser, which offers an export as a download.

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{IconName, Sizable as _};
use gpui_kit::*;

use super::backend::{Backend, Reply};
use super::model::ItemId;
use super::text::display_title;
use super::workbench::{Hooks, Place, Workbench};
use crate::i18n::{count, tr, tr_with};

/// What an import did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub documents: usize,
    pub folders: usize,
    pub attachments: usize,
    /// Paths left out, with the reason.
    pub skipped: Vec<(String, String)>,
}

/// What an export wrote.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExportReport {
    pub files: usize,
    /// Where the files went, as the user would find them.
    pub destination: String,
    /// Documents of other types, which are left out.
    pub skipped: usize,
    /// Attachments not yet on this device, whose links are left as they are.
    pub missing_attachments: usize,
}

/// What import and export need from a client.
pub trait Transfer: Backend {
    /// Asks the user for Markdown files or folders and imports them into the
    /// folder `parent` of a workspace, or its top level; `None` when the user
    /// cancels.
    fn import(
        self: std::rc::Rc<Self>,
        workspace: ItemId,
        parent: Option<ItemId>,
        window: &mut Window,
        cx: &mut App,
    ) -> Reply<Option<ImportReport>>;

    /// Exports a folder, a document, or with `root` `None` the whole
    /// workspace, to where the user chooses; `None` when the user cancels.
    fn export(
        self: std::rc::Rc<Self>,
        workspace: ItemId,
        root: Option<ItemId>,
        name: String,
        window: &mut Window,
        cx: &mut App,
    ) -> Reply<Option<ExportReport>>;
}

/// What an export would cover: the folder shown, the open document, or the
/// workspace, with its name.
fn export_target<B: Hooks>(workbench: &Workbench<B>, cx: &App) -> (Option<ItemId>, String) {
    let titled = |resource: ItemId| {
        let title = workbench
            .documents
            .iter()
            .find(|item| item.resource == resource)
            .map(|item| display_title(&item.title))
            .unwrap_or_default();
        (Some(resource), title)
    };
    if let Place::Folder(folder) = workbench.place {
        return titled(folder);
    }
    if workbench.place == Place::Nothing
        && let Some(editor) = &workbench.editor
    {
        return titled(editor.read(cx).resource());
    }
    let workspace = workbench
        .workspace
        .map(|workspace| workbench.workspace_name(workspace));
    (None, workspace.unwrap_or_default().to_string())
}

/// The Import button beside the Documents group's: imports into the folder
/// shown, or the workspace's top level.
pub fn import_button<B: Hooks + Transfer>(workbench: &WeakEntity<Workbench<B>>) -> AnyElement {
    let importing = workbench.clone();
    Button::new("import-files")
        .ghost()
        .xsmall()
        .icon(IconName::ArrowDown)
        .tooltip(tr("transfer.import"))
        .accessibility_label(tr("transfer.import"))
        .on_click(move |_, window, cx| {
            importing
                .update(cx, |this, cx| start_import(this, window, cx))
                .ok();
        })
        .into_any_element()
}

/// The Export button beside the Documents group's: exports the folder shown,
/// the open document, or the workspace, after naming it.
pub fn export_button<B: Hooks + Transfer>(workbench: &WeakEntity<Workbench<B>>) -> AnyElement {
    let exporting = workbench.clone();
    Button::new("export-files")
        .ghost()
        .xsmall()
        .icon(IconName::ArrowUp)
        .tooltip(tr("transfer.export"))
        .accessibility_label(tr("transfer.export"))
        .on_click(move |_, window, cx| {
            exporting
                .update(cx, |this, cx| confirm_export(this, window, cx))
                .ok();
        })
        .into_any_element()
}

/// Imports into the folder shown, or the workspace's top level.
pub fn start_import<B: Hooks + Transfer>(
    workbench: &mut Workbench<B>,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    let Some(workspace) = workbench.workspace else {
        return;
    };
    let parent = match workbench.place {
        Place::Folder(folder) => Some(folder),
        _ => None,
    };
    let reply = workbench
        .backend
        .clone()
        .import(workspace, parent, window, cx);
    super::backend::settle_in(
        workbench,
        window,
        cx,
        reply,
        |this, result, window, cx| match result {
            Ok(Some(report)) => {
                window.push_notification(import_message(&report), cx);
                this.refresh_lists(cx);
            }
            Ok(None) => {}
            Err(error) => window
                .push_notification(tr_with("transfer.import_failed", &[("error", &error)]), cx),
        },
    );
}

/// Asks before exporting, since the files are not encrypted.
pub fn confirm_export<B: Hooks + Transfer>(
    workbench: &mut Workbench<B>,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    let Some(workspace) = workbench.workspace else {
        return;
    };
    let (root, name) = export_target(workbench, cx);
    let this = cx.entity().downgrade();
    let title = tr_with("transfer.export_title", &[("name", &name)]);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let this = this.clone();
        let name = name.clone();
        alert
            .title(title.clone())
            .description(tr("transfer.export_hint"))
            .confirm()
            .ok_text(tr("transfer.export_confirm"))
            .on_ok(move |_, window, cx| {
                let name = name.clone();
                this.update(cx, |this, cx| {
                    let reply = this
                        .backend
                        .clone()
                        .export(workspace, root, name, window, cx);
                    super::backend::settle_in(this, window, cx, reply, |_, result, window, cx| {
                        match result {
                            Ok(Some(report)) => {
                                window.push_notification(export_message(&report), cx)
                            }
                            Ok(None) => {}
                            Err(error) => window.push_notification(
                                tr_with("transfer.export_failed", &[("error", &error)]),
                                cx,
                            ),
                        }
                    });
                })
                .ok();
                true
            })
    });
}

/// The sentence that reports an import.
pub fn import_message(report: &ImportReport) -> String {
    let mut message = tr_with(
        "transfer.imported",
        &[
            ("documents", &count("count.documents", report.documents)),
            (
                "attachments",
                &count("count.attachments", report.attachments),
            ),
        ],
    )
    .to_string();
    if !report.skipped.is_empty() {
        message.push(' ');
        message.push_str(&tr_with(
            "transfer.skipped",
            &[("files", &count("count.files", report.skipped.len()))],
        ));
    }
    message
}

/// The sentence that reports an export.
pub fn export_message(report: &ExportReport) -> String {
    let mut message = tr_with(
        "transfer.exported",
        &[
            ("files", &count("count.files", report.files)),
            ("destination", &report.destination),
        ],
    )
    .to_string();
    if report.missing_attachments > 0 {
        message.push(' ');
        message.push_str(&tr_with(
            "transfer.missing_attachments",
            &[(
                "attachments",
                &count("count.attachments", report.missing_attachments),
            )],
        ));
    }
    message
}

#[cfg(test)]
#[path = "transfer_tests.rs"]
mod tests;
