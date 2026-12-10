//! Importing Markdown files and folders, including folders of notes with
//! wiki links and embedded files, and
//! exporting documents and folders as Markdown files (requirement F-HIST-3),
//! and with the import and export formats of plugins (F-EXT-1). The client
//! picks the files: the desktop from its file system, the web client from
//! the browser, which offers an export as a download.
//!
//! A picked file that is not Markdown is read by the plugin import format
//! for its extension; when several plugins read that extension, the user
//! chooses one. A Markdown document can also be exported with a plugin's
//! export format, which makes one file.

use crate::shared::theme_parts::{SafeTone, dialog_part, protected_alert, safe_text};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogClose, DialogFooter};
use gpui_kit::component::label::Label;
use gpui_kit::*;

use super::backend::{Backend, Reply};
use super::model::ItemId;
use super::plugins::{Processor, ProcessorKind, processing};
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
    /// Files the user picked that are not Markdown, by name, for plugins'
    /// import formats to read.
    pub other_files: Vec<(String, Vec<u8>)>,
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

    /// Asks the user for a ZIP archive of Markdown files and imports it into
    /// the folder `parent` of a workspace, or its top level; `None` when the
    /// user cancels. Clients whose file picker accepts ZIP archives directly
    /// may reuse [`Transfer::import`].
    fn import_zip(
        self: std::rc::Rc<Self>,
        workspace: ItemId,
        parent: Option<ItemId>,
        window: &mut Window,
        cx: &mut App,
    ) -> Reply<Option<ImportReport>> {
        self.import(workspace, parent, window, cx)
    }

    /// Imports files or folders dropped from the system, as [`Transfer::import`]
    /// does those the user picks. A client that is given no paths, as in a
    /// browser, imports nothing.
    fn import_paths(
        self: std::rc::Rc<Self>,
        _workspace: ItemId,
        _parent: Option<ItemId>,
        _paths: Vec<std::path::PathBuf>,
    ) -> Reply<Option<ImportReport>> {
        Box::pin(async { Ok(None) })
    }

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

/// Importing Markdown files and exporting the workspace, as a page of the
/// workspace's dialog: import into the folder shown or the top level, and
/// export the folder shown, the open document, or the workspace.
pub fn transfer_page<B: Hooks + Transfer>(
    workbench: &WeakEntity<Workbench<B>>,
) -> super::settings_view::SettingsPage {
    let workbench = workbench.clone();
    super::settings_view::SettingsPage::new(
        "transfer",
        gpui_kit::component::Icon::new(gpui_kit::assets::IconName::ArrowUpDown),
        tr("transfer.title"),
        move |_, cx| {
            let (importing, importing_zip, exporting) =
                (workbench.clone(), workbench.clone(), workbench.clone());
            gpui_kit::component::v_flex()
                .gap_4()
                .child(super::settings_view::setting_row(
                    tr("transfer.import"),
                    Some(tr("transfer.import_hint")),
                    gpui_kit::component::h_flex()
                        .gap_2()
                        .child(
                            Button::new("transfer-import")
                                .label(tr("transfer.import_menu"))
                                .on_click(move |_, window, cx| {
                                    importing
                                        .update(cx, |this, cx| start_import(this, window, cx))
                                        .ok();
                                }),
                        )
                        .child(
                            Button::new("transfer-import-zip")
                                .label(tr("transfer.import_zip_menu"))
                                .on_click(move |_, window, cx| {
                                    importing_zip
                                        .update(cx, |this, cx| start_import_zip(this, window, cx))
                                        .ok();
                                }),
                        ),
                    cx,
                ))
                .child(super::settings_view::setting_row(
                    tr("transfer.export"),
                    Some(tr("transfer.export_what")),
                    Button::new("transfer-export")
                        .label(tr("transfer.export_menu"))
                        .on_click(move |_, window, cx| {
                            exporting
                                .update(cx, |this, cx| confirm_export(this, window, cx))
                                .ok();
                        }),
                    cx,
                ))
                .into_any_element()
        },
    )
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
    finish_import(workbench, workspace, parent, reply, window, cx);
}

/// Imports a ZIP archive into the folder shown, or the workspace's top level.
pub fn start_import_zip<B: Hooks + Transfer>(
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
        .import_zip(workspace, parent, window, cx);
    finish_import(workbench, workspace, parent, reply, window, cx);
}

/// Imports files or folders dropped from the system into the folder
/// `parent`, or the workspace's top level.
pub fn import_dropped<B: Hooks + Transfer>(
    workbench: &mut Workbench<B>,
    parent: Option<ItemId>,
    paths: Vec<std::path::PathBuf>,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    let Some(workspace) = workbench.workspace else {
        return;
    };
    let reply = workbench
        .backend
        .clone()
        .import_paths(workspace, parent, paths);
    finish_import(workbench, workspace, parent, reply, window, cx);
}

/// Reports an import, after importing what plugins' formats read.
fn finish_import<B: Hooks + Transfer>(
    workbench: &mut Workbench<B>,
    workspace: ItemId,
    parent: Option<ItemId>,
    reply: Reply<Option<ImportReport>>,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    super::backend::settle_in(
        workbench,
        window,
        cx,
        reply,
        move |this, result, window, cx| match result {
            Ok(Some(mut report)) => {
                let files = std::mem::take(&mut report.other_files);
                let pending = PluginImport {
                    workspace,
                    parent,
                    report,
                    files,
                    chosen: BTreeMap::new(),
                };
                import_with_plugins(this, pending, window, cx);
            }
            Ok(None) => {}
            Err(error) => window
                .push_notification(tr_with("transfer.import_failed", &[("error", &error)]), cx),
        },
    );
}

/// What a plugin cannot read, as a reason in the import's report.
const UNREAD: &str = "not Markdown, and no plugin reads it";

/// Files of an import that plugins read, with the formats the user chose.
struct PluginImport {
    workspace: ItemId,
    parent: Option<ItemId>,
    report: ImportReport,
    files: Vec<(String, Vec<u8>)>,
    /// The format chosen for each extension that several formats read, or
    /// `None` when the user skipped those files.
    chosen: BTreeMap<String, Option<Processor>>,
}

fn extension_of(name: &str) -> Option<String> {
    name.rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty())
        .map(|(_, extension)| extension.to_ascii_lowercase())
}

/// The import formats that read files with an extension.
fn formats_for(formats: &[Processor], extension: &str) -> Vec<Processor> {
    formats
        .iter()
        .filter(|processor| {
            matches!(&processor.kind, ProcessorKind::Import { extensions }
                if extensions.iter().any(|e| e == extension))
        })
        .cloned()
        .collect()
}

/// Imports the picked files that are not Markdown with plugins' formats,
/// asking which format to use when several read a file, then reports the
/// whole import.
fn import_with_plugins<B: Hooks + Transfer>(
    workbench: &mut Workbench<B>,
    mut pending: PluginImport,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    let host = workbench.backend.plugin_host();
    let formats = host
        .as_ref()
        .map(processing::import_formats)
        .unwrap_or_default();
    // An extension that several formats read, with nothing chosen for it yet.
    let undecided = pending.files.iter().find_map(|(name, _)| {
        let extension = extension_of(name)?;
        let candidates = formats_for(&formats, &extension);
        (candidates.len() > 1 && !pending.chosen.contains_key(&extension))
            .then(|| (name.clone(), extension, candidates))
    });
    if let Some((name, extension, candidates)) = undecided {
        choose_import_format(pending, name, extension, candidates, window, cx);
        return;
    }
    let Some(host) = host.filter(|_| !pending.files.is_empty()) else {
        for (name, _) in pending.files.drain(..) {
            pending.report.skipped.push((name, UNREAD.into()));
        }
        window.push_notification(import_message(&pending.report), cx);
        workbench.refresh_lists(cx);
        return;
    };
    let backend = workbench.backend.clone();
    cx.spawn_in(window, async move |this, cx| {
        let PluginImport {
            workspace,
            parent,
            mut report,
            files,
            chosen,
        } = pending;
        for (name, content) in files {
            let extension = extension_of(&name).unwrap_or_default();
            let processor = match chosen.get(&extension) {
                Some(choice) => choice.clone(),
                None => formats_for(&formats, &extension).into_iter().next(),
            };
            let Some(processor) = processor else {
                report.skipped.push((name, UNREAD.into()));
                continue;
            };
            let documents = match processing::import(
                host.clone(),
                processor,
                name.clone(),
                content,
                cx,
            )
            .await
            {
                Ok(documents) => documents,
                Err(error) => {
                    report.skipped.push((name, error.message));
                    continue;
                }
            };
            match processing::create_imported(backend.clone(), workspace, parent, documents).await {
                Ok(created) => report.documents += created,
                Err(error) => report.skipped.push((name, error)),
            }
        }
        this.update_in(cx, |this, window, cx| {
            this.backend.changed_locally();
            window.push_notification(import_message(&report), cx);
            this.refresh_lists(cx);
        })
        .ok();
    })
    .detach();
}

/// What happens when the user chooses a format, or none.
type Chosen = Rc<dyn Fn(Option<Processor>, &mut Window, &mut App)>;

/// Asks which of several plugins' formats reads the picked files with an
/// extension, then goes on with the import.
fn choose_import_format<B: Hooks + Transfer>(
    pending: PluginImport,
    name: String,
    extension: String,
    candidates: Vec<Processor>,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    let this = cx.entity().downgrade();
    // Whichever way the dialog closes, the import goes on once.
    let pending = Rc::new(RefCell::new(Some(pending)));
    let go_on: Chosen = Rc::new({
        let extension = extension.clone();
        move |choice, window, cx| {
            let Some(mut pending) = pending.borrow_mut().take() else {
                return;
            };
            pending.chosen.insert(extension.clone(), choice);
            this.update(cx, |this, cx| {
                import_with_plugins(this, pending, window, cx)
            })
            .ok();
        }
    });
    let title = tr_with("transfer.choose_format", &[("name", &name)]);
    window.open_dialog(
        cx,
        dialog_part(move |dialog, _, cx| {
            let muted = cx.theme().muted_foreground;
            let mut footer = DialogFooter::new()
                .child(DialogClose::new().trigger(|button| button.label(tr("transfer.skip"))));
            for (index, processor) in candidates.iter().enumerate() {
                let (go_on, chosen) = (go_on.clone(), processor.clone());
                footer = footer.child(
                    div().size_full().child(
                        Button::new(SharedString::from(format!("import-format-{index}")))
                            .w_full()
                            .label(processor.title.trim_end_matches('…').to_owned())
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                go_on(Some(chosen.clone()), window, cx);
                            }),
                    ),
                );
            }
            let skip = go_on.clone();
            dialog
                .title(title.clone())
                .w(px(460.))
                .on_cancel(move |_, window, cx| {
                    skip(None, window, cx);
                    true
                })
                .child(
                    Label::new(tr("transfer.choose_format_hint"))
                        .text_sm()
                        .text_color(muted),
                )
                .footer(footer)
        }),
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
    // A Markdown document can also go out in a plugin's format.
    let is_document = root.is_some_and(|root| {
        workbench
            .documents
            .iter()
            .any(|item| item.resource == root && item.kind == refmd_web_api::KIND_MARKDOWN)
    });
    let formats = workbench
        .backend
        .plugin_host()
        .filter(|_| is_document)
        .map(|host| processing::export_formats(&host))
        .unwrap_or_default();
    if !formats.is_empty() {
        choose_export_format(workspace, root, name, formats, window, cx);
        return;
    }
    let this = cx.entity().downgrade();
    let title = tr_with("transfer.export_title", &[("name", &name)]);
    window.open_alert_dialog(
        cx,
        protected_alert(false, move |alert, _, cx| {
            let this = this.clone();
            let name = name.clone();
            alert
                .title(title.clone())
                .description(safe_text(tr("transfer.export_hint"), SafeTone::Muted, cx))
                .confirm()
                .ok_text(tr("transfer.export_confirm"))
                .on_ok(move |_, window, cx| {
                    let name = name.clone();
                    this.update(cx, |this, cx| {
                        let reply = this
                            .backend
                            .clone()
                            .export(workspace, root, name, window, cx);
                        super::backend::settle_in(
                            this,
                            window,
                            cx,
                            reply,
                            |_, result, window, cx| match result {
                                Ok(Some(report)) => {
                                    window.push_notification(export_message(&report), cx)
                                }
                                Ok(None) => {}
                                Err(error) => window.push_notification(
                                    tr_with("transfer.export_failed", &[("error", &error)]),
                                    cx,
                                ),
                            },
                        );
                    })
                    .ok();
                    true
                })
        }),
    );
}

/// Asks how to export a Markdown document, after saying that the result is
/// not encrypted: as Markdown files, or in a plugin's format.
fn choose_export_format<B: Hooks + Transfer>(
    workspace: ItemId,
    root: Option<ItemId>,
    name: String,
    formats: Vec<Processor>,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    let this = cx.entity().downgrade();
    let title = tr_with("transfer.export_title_any", &[("name", &name)]);
    window.open_dialog(
        cx,
        dialog_part(move |dialog, _, cx| {
            let muted = cx.theme().muted_foreground;
            let mut footer = DialogFooter::new()
                .child(DialogClose::new().trigger(|button| button.label(tr("common.cancel"))));
            for (index, processor) in formats.iter().enumerate() {
                let (this, processor) = (this.clone(), processor.clone());
                footer = footer.child(
                    div().size_full().child(
                        Button::new(SharedString::from(format!("export-format-{index}")))
                            .w_full()
                            .label(processor.title.clone())
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                let processor = processor.clone();
                                this.update(cx, |this, cx| {
                                    this.export_document(processor, window, cx)
                                })
                                .ok();
                            }),
                    ),
                );
            }
            let (this, name) = (this.clone(), name.clone());
            footer = footer.child(
                div().size_full().child(
                    Button::new("export-markdown")
                        .primary()
                        .w_full()
                        .label(tr("transfer.export_markdown"))
                        .on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let name = name.clone();
                            this.update(cx, |this, cx| {
                                let reply = this
                                    .backend
                                    .clone()
                                    .export(workspace, root, name, window, cx);
                                super::backend::settle_in(this, window, cx, reply, report_export);
                            })
                            .ok();
                        }),
                ),
            );
            dialog
                .title(title.clone())
                .w(px(480.))
                .child(
                    Label::new(tr("transfer.export_hint"))
                        .text_sm()
                        .text_color(muted),
                )
                .footer(footer)
        }),
    );
}

fn report_export<B: Hooks>(
    _: &mut Workbench<B>,
    result: Result<Option<ExportReport>, String>,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    match result {
        Ok(Some(report)) => window.push_notification(export_message(&report), cx),
        Ok(None) => {}
        Err(error) => {
            window.push_notification(tr_with("transfer.export_failed", &[("error", &error)]), cx)
        }
    }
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
