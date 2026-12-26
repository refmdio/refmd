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

use futures::StreamExt as _;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::{DialogClose, DialogFooter};
use gpui_kit::component::label::Label;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::select::{SearchableVec, Select, SelectItem, SelectState};
use gpui_kit::component::{Disableable as _, IndexPath, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{count, tr, tr_with};
use crate::shared::backend::{Backend, Reply};
use crate::shared::export_context::{DocumentExportOptions, ExportPaperSize, ExportThemeMode};
use crate::shared::model::ItemId;
use crate::shared::plugins::{Processor, ProcessorKind, processing};
use crate::shared::text::display_title;
use crate::shared::workbench::{Hooks, Place, Workbench};

/// Incremental progress emitted while importing files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportProgress {
    pub completed: usize,
    pub total: usize,
    pub current_file: Option<String>,
}

/// Sender used by desktop/web transfer backends to stream import progress to
/// the settings UI.
pub type ImportProgressSink = futures::channel::mpsc::UnboundedSender<ImportProgress>;

/// Current or most recent import status shown in the Settings dialog.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ImportStatus {
    #[default]
    Idle,
    Running(ImportProgress),
    Completed(ImportReport),
    Failed(String),
}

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
    #[cfg(any(not(target_arch = "wasm32"), test))]
    fn import_paths(
        self: std::rc::Rc<Self>,
        _workspace: ItemId,
        _parent: Option<ItemId>,
        _paths: Vec<std::path::PathBuf>,
    ) -> Reply<Option<ImportReport>> {
        Box::pin(async { Ok(None) })
    }

    /// Registers or clears a progress channel for the active import.
    fn set_import_progress(&self, _sink: Option<ImportProgressSink>) {}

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
) -> crate::shared::settings_view::SettingsPage {
    let workbench = workbench.clone();
    crate::shared::settings_view::SettingsPage::new(
        "transfer",
        gpui_kit::component::Icon::new(gpui_kit::assets::IconName::ArrowUpDown),
        tr("transfer.title"),
        move |_, cx| {
            let (status, can_export) = workbench
                .upgrade()
                .map(|wb| {
                    let read = wb.read(cx);
                    let can_export = read
                        .selected_workspace()
                        .is_some_and(|ws| read.can_export_in(ws));
                    (read.import_status.clone(), can_export)
                })
                .unwrap_or_default();
            let is_running = matches!(status, ImportStatus::Running(_));
            let (importing, importing_zip, exporting, dismiss_wb) = (
                workbench.clone(),
                workbench.clone(),
                workbench.clone(),
                workbench.clone(),
            );
            gpui_kit::component::v_flex()
                .w_full()
                .gap_4()
                .child(crate::shared::settings_view::setting_row(
                    tr("transfer.import"),
                    Some(tr("transfer.import_hint")),
                    gpui_kit::component::h_flex()
                        .gap_2()
                        .child(
                            Button::new("transfer-import")
                                .label(tr("transfer.import_menu"))
                                .disabled(is_running)
                                .on_click(move |_, window, cx| {
                                    importing
                                        .update(cx, |this, cx| start_import(this, window, cx))
                                        .ok();
                                }),
                        )
                        .child(
                            Button::new("transfer-import-zip")
                                .label(tr("transfer.import_zip_menu"))
                                .disabled(is_running)
                                .on_click(move |_, window, cx| {
                                    importing_zip
                                        .update(cx, |this, cx| start_import_zip(this, window, cx))
                                        .ok();
                                }),
                        ),
                    cx,
                ))
                .when_some(
                    render_import_status(&status, dismiss_wb, cx),
                    |this, card| this.child(card),
                )
                .child(crate::shared::settings_view::setting_row(
                    tr("transfer.export"),
                    Some(tr("transfer.export_what")),
                    Button::new("transfer-export")
                        .label(tr("transfer.export_menu"))
                        .disabled(!can_export)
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

fn render_import_status<B: Hooks + Transfer>(
    status: &ImportStatus,
    workbench: WeakEntity<Workbench<B>>,
    cx: &App,
) -> Option<AnyElement> {
    let theme = cx.theme();
    let dismiss_button = |wb: WeakEntity<Workbench<B>>| {
        Button::new("transfer-status-dismiss")
            .ghost()
            .xsmall()
            .icon(gpui_kit::assets::IconName::Close)
            .tooltip(tr("transfer.dismiss_status"))
            .accessibility_label(tr("transfer.dismiss_status"))
            .on_click(move |_, _, cx| {
                wb.update(cx, |this, cx| {
                    this.set_import_status(ImportStatus::Idle, cx)
                })
                .ok();
            })
    };
    match status {
        ImportStatus::Idle => None,
        ImportStatus::Running(progress) => {
            let heading = if progress.total > 0 {
                tr_with(
                    "transfer.importing_count",
                    &[
                        ("done", &progress.completed.to_string()),
                        ("total", &progress.total.to_string()),
                    ],
                )
            } else {
                tr("transfer.importing")
            };
            let percent = if progress.total > 0 {
                ((progress.completed as f32 / progress.total as f32) * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            };
            let progress_label = heading.clone();
            let mut card = gpui_kit::component::v_flex()
                .w_full()
                .p_3()
                .gap_2()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .bg(theme.muted.opacity(0.35))
                .child(
                    gpui_kit::component::h_flex()
                        .w_full()
                        .justify_between()
                        .items_center()
                        .child(div().text_sm().font_medium().child(heading))
                        .when(progress.total > 0, |this| {
                            this.child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!("{}%", percent.round() as u32)),
                            )
                        }),
                );
            if progress.total > 0 {
                card = card.child(
                    Progress::new("import-progress")
                        .small()
                        .value(percent)
                        .accessibility_label(progress_label),
                );
            } else {
                card = card.child(
                    Progress::new("import-progress")
                        .small()
                        .loading(true)
                        .accessibility_label(progress_label),
                );
            }
            if let Some(file) = &progress.current_file
                && !file.is_empty()
            {
                card = card.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .truncate()
                        .child(file.clone()),
                );
            }
            Some(card.into_any_element())
        }
        ImportStatus::Completed(report) => {
            let dismiss = dismiss_button(workbench);
            let mut card = gpui_kit::component::v_flex()
                .w_full()
                .p_3()
                .gap_2()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .bg(theme.muted.opacity(0.25))
                .child(
                    gpui_kit::component::h_flex()
                        .w_full()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_sm()
                                .font_medium()
                                .child(tr("transfer.import_complete")),
                        )
                        .child(dismiss),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(import_message(report)),
                );
            if !report.skipped.is_empty() {
                let mut list = gpui_kit::component::v_flex().w_full().gap_1().pt_1();
                for (name, reason) in report.skipped.iter().take(10) {
                    list = list.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .truncate()
                            .child(format!("• {name}: {reason}")),
                    );
                }
                if report.skipped.len() > 10 {
                    list = list.child(div().text_xs().text_color(theme.muted_foreground).child(
                        tr_with(
                            "transfer.skipped_more",
                            &[("count", &(report.skipped.len() - 10).to_string())],
                        ),
                    ));
                }
                card = card.child(list);
            }
            Some(card.into_any_element())
        }
        ImportStatus::Failed(error) => {
            let dismiss = dismiss_button(workbench);
            Some(
                gpui_kit::component::v_flex()
                    .w_full()
                    .p_3()
                    .gap_1()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.danger)
                    .child(
                        gpui_kit::component::h_flex()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_sm()
                                    .font_medium()
                                    .text_color(theme.danger)
                                    .child(tr("transfer.import_error_title")),
                            )
                            .child(dismiss),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(error.clone()),
                    )
                    .into_any_element(),
            )
        }
    }
}

fn begin_import_tracking<B: Hooks + Transfer>(
    workbench: &mut Workbench<B>,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<ImportProgress>();
    workbench.backend.set_import_progress(Some(tx));
    workbench.set_import_status(ImportStatus::Running(ImportProgress::default()), cx);
    cx.spawn_in(window, async move |this, cx| {
        while let Some(progress) = rx.next().await {
            if this
                .update(cx, |this, cx| {
                    if matches!(this.import_status, ImportStatus::Running(_)) {
                        this.set_import_status(ImportStatus::Running(progress), cx);
                    }
                })
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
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
    begin_import_tracking(workbench, window, cx);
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
    begin_import_tracking(workbench, window, cx);
    let reply = workbench
        .backend
        .clone()
        .import_zip(workspace, parent, window, cx);
    finish_import(workbench, workspace, parent, reply, window, cx);
}

/// Imports files or folders dropped from the system into the folder
/// `parent`, or the workspace's top level.
#[cfg(any(not(target_arch = "wasm32"), test))]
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
    begin_import_tracking(workbench, window, cx);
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
    crate::shared::backend::settle_in(
        workbench,
        window,
        cx,
        reply,
        move |this, result, window, cx| {
            this.backend.set_import_progress(None);
            match result {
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
                Ok(None) => {
                    this.set_import_status(ImportStatus::Idle, cx);
                }
                Err(error) => {
                    this.set_import_status(ImportStatus::Failed(error.clone()), cx);
                    window.push_notification(
                        tr_with("transfer.import_failed", &[("error", &error)]),
                        cx,
                    );
                }
            }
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

/// Returns the set of lowercase file extensions accepted by enabled import
/// plugins (used by both desktop and web transfer backends).
#[cfg(any(target_arch = "wasm32", test))]
pub fn plugin_import_extensions(
    host: Option<&crate::shared::plugins::Host>,
) -> std::collections::BTreeSet<String> {
    host.map(processing::import_formats)
        .unwrap_or_default()
        .into_iter()
        .flat_map(|proc| match proc.kind {
            ProcessorKind::Import { extensions } => extensions,
            _ => Vec::new(),
        })
        .collect()
}

/// Whether `name` has an extension handled by an enabled import plugin.
#[cfg(any(target_arch = "wasm32", test))]
pub fn is_plugin_import_file(name: &str, extensions: &std::collections::BTreeSet<String>) -> bool {
    extension_of(name).is_some_and(|ext| extensions.contains(&ext))
}

/// Validates a file's byte length against the plugin import limit.
pub fn check_plugin_import_size(name: &str, size: u64) -> Result<(), (String, String)> {
    if size > processing::MAX_CONTENT as u64 {
        Err((name.to_owned(), "larger than 64 MiB".into()))
    } else {
        Ok(())
    }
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
        workbench.set_import_status(ImportStatus::Completed(pending.report.clone()), cx);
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
        let total = files.len();
        for (idx, (name, content)) in files.into_iter().enumerate() {
            let progress = ImportProgress {
                completed: idx,
                total,
                current_file: Some(name.clone()),
            };
            let _ = this.update(cx, |this, cx| {
                this.set_import_status(ImportStatus::Running(progress), cx);
            });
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
            this.set_import_status(ImportStatus::Completed(report.clone()), cx);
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
        dialog_part(move |dialog, window, cx| {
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
                .w(crate::shared::settings_view::clamp_dialog_width(
                    px(460.),
                    window,
                ))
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

/// Asks before exporting the currently open document, offering Markdown and
/// any enabled plugin export formats in a single format-picker dialog.
pub fn confirm_export_document<B: Hooks + Transfer>(
    workbench: &mut Workbench<B>,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    let Some(workspace) = workbench.workspace else {
        return;
    };
    if !workbench.can_export_in(workspace) {
        crate::shared::workbench::notify(window, tr("transfer.export_forbidden"), cx);
        return;
    }
    let Some(editor) = &workbench.editor else {
        confirm_export(workbench, window, cx);
        return;
    };
    let resource = editor.read(cx).resource();
    let name = workbench
        .documents
        .iter()
        .find(|item| item.resource == resource)
        .map(|item| display_title(&item.title))
        .unwrap_or_default();
    open_export_dialog(workbench, workspace, Some(resource), name, window, cx);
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
    if !workbench.can_export_in(workspace) {
        crate::shared::workbench::notify(window, tr("transfer.export_forbidden"), cx);
        return;
    }
    let (root, name) = export_target(workbench, cx);
    open_export_dialog(workbench, workspace, root, name, window, cx);
}

fn open_export_dialog<B: Hooks + Transfer>(
    workbench: &mut Workbench<B>,
    workspace: ItemId,
    root: Option<ItemId>,
    name: String,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) {
    // A Markdown document can also go out in a plugin's format.
    let is_document = root.is_some_and(|root| {
        workbench
            .documents
            .iter()
            .any(|item| item.resource == root && item.kind == refmd_model::KIND_MARKDOWN)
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
                        crate::shared::backend::settle_in(this, window, cx, reply, report_export);
                    })
                    .ok();
                    true
                })
        }),
    );
}

/// One format option in the document export dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ExportFormat {
    Markdown,
    Plugin(Processor),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ExportFormatChoice {
    value: ExportFormat,
    title: SharedString,
}

impl SelectItem for ExportFormatChoice {
    type Value = ExportFormat;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ExportThemeChoice {
    value: ExportThemeMode,
    title: SharedString,
}

impl SelectItem for ExportThemeChoice {
    type Value = ExportThemeMode;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ExportPaperChoice {
    value: ExportPaperSize,
    title: SharedString,
}

impl SelectItem for ExportPaperChoice {
    type Value = ExportPaperSize;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }
}

#[derive(Clone, Copy, Debug)]
struct ExportOptionFlags {
    toc: bool,
    page_numbers: bool,
}

fn export_format_capabilities(format: &ExportFormat) -> (bool, bool, bool, bool) {
    // Returns (supports_theme, supports_toc, supports_paper_size, supports_page_numbers)
    let ExportFormat::Plugin(processor) = format else {
        return (false, false, false, false);
    };
    let ext = match &processor.kind {
        ProcessorKind::Export { extension } => extension.to_ascii_lowercase(),
        _ => String::new(),
    };
    let is_pdf = ext == "pdf";
    let is_html = ext == "html" || ext == "htm";
    let is_epub = ext == "epub";
    let is_latex = ext == "tex";
    let is_typst = ext == "typ";
    let supports_theme = is_pdf || is_html || is_epub || is_latex;
    let supports_toc = is_pdf || is_html || is_epub || is_latex || is_typst;
    let supports_paper = is_pdf || is_latex || is_typst;
    (supports_theme, supports_toc, supports_paper, is_pdf)
}

/// Asks how to export a Markdown document: Markdown or any enabled plugin
/// export format chosen from a single `Select`, followed by format-specific
/// theme/PDF options, the unencrypted notice, and a primary Export button.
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
    let mut choices = Vec::with_capacity(formats.len() + 1);
    choices.push(ExportFormatChoice {
        value: ExportFormat::Markdown,
        title: tr("transfer.format_markdown"),
    });
    for processor in formats {
        choices.push(ExportFormatChoice {
            title: processor.title.clone().into(),
            value: ExportFormat::Plugin(processor),
        });
    }
    let select_state = cx.new(|cx| {
        SelectState::new(
            SearchableVec::new(choices),
            Some(IndexPath::default()),
            window,
            cx,
        )
        .searchable(true)
    });
    let theme_choices = vec![
        ExportThemeChoice {
            value: ExportThemeMode::App,
            title: tr("transfer.theme_app"),
        },
        ExportThemeChoice {
            value: ExportThemeMode::Print,
            title: tr("transfer.theme_print"),
        },
        ExportThemeChoice {
            value: ExportThemeMode::Plain,
            title: tr("transfer.theme_plain"),
        },
    ];
    let theme_state = cx.new(|cx| {
        SelectState::new(
            SearchableVec::new(theme_choices),
            Some(IndexPath::default()),
            window,
            cx,
        )
    });
    let paper_choices = vec![
        ExportPaperChoice {
            value: ExportPaperSize::A4,
            title: tr("transfer.paper_a4"),
        },
        ExportPaperChoice {
            value: ExportPaperSize::Letter,
            title: tr("transfer.paper_letter"),
        },
        ExportPaperChoice {
            value: ExportPaperSize::A5,
            title: tr("transfer.paper_a5"),
        },
    ];
    let paper_state = cx.new(|cx| {
        SelectState::new(
            SearchableVec::new(paper_choices),
            Some(IndexPath::default()),
            window,
            cx,
        )
    });
    let flags = cx.new(|_| ExportOptionFlags {
        toc: false,
        page_numbers: true,
    });
    window.open_dialog(
        cx,
        dialog_part(move |dialog, window, cx| {
            let muted = cx.theme().muted_foreground;
            let current_format = select_state
                .read(cx)
                .selected_value()
                .cloned()
                .unwrap_or(ExportFormat::Markdown);
            let (supports_theme, supports_toc, supports_paper, supports_page_numbers) =
                export_format_capabilities(&current_format);
            let current_flags = *flags.read(cx);
            let (
                this,
                name,
                select_state_for_ok,
                theme_state_for_ok,
                paper_state_for_ok,
                flags_for_ok,
            ) = (
                this.clone(),
                name.clone(),
                select_state.clone(),
                theme_state.clone(),
                paper_state.clone(),
                flags.clone(),
            );
            let footer = DialogFooter::new()
                .child(DialogClose::new().trigger(|button| button.label(tr("common.cancel"))))
                .child(
                    div().size_full().child(
                        Button::new("export-confirm")
                            .primary()
                            .w_full()
                            .label(tr("transfer.export_confirm"))
                            .on_click(move |_, window, cx| {
                                let selected = select_state_for_ok
                                    .read(cx)
                                    .selected_value()
                                    .cloned()
                                    .unwrap_or(ExportFormat::Markdown);
                                let theme_mode = theme_state_for_ok
                                    .read(cx)
                                    .selected_value()
                                    .copied()
                                    .unwrap_or(ExportThemeMode::App);
                                let page_size = paper_state_for_ok
                                    .read(cx)
                                    .selected_value()
                                    .copied()
                                    .unwrap_or(ExportPaperSize::A4);
                                let f = *flags_for_ok.read(cx);
                                let export_options = DocumentExportOptions {
                                    theme_mode,
                                    page_size,
                                    toc: f.toc,
                                    page_numbers: f.page_numbers,
                                };
                                window.close_dialog(cx);
                                let name = name.clone();
                                this.update(cx, |this, cx| match selected {
                                    ExportFormat::Markdown => {
                                        let reply = this
                                            .backend
                                            .clone()
                                            .export(workspace, root, name, window, cx);
                                        crate::shared::backend::settle_in(
                                            this,
                                            window,
                                            cx,
                                            reply,
                                            report_export,
                                        );
                                    }
                                    ExportFormat::Plugin(processor) => {
                                        this.export_document_with_options(
                                            processor,
                                            export_options,
                                            window,
                                            cx,
                                        );
                                    }
                                })
                                .ok();
                            }),
                    ),
                );
            let flags_for_toc = flags.clone();
            let flags_for_pages = flags.clone();
            dialog
                .title(title.clone())
                .w(crate::shared::settings_view::clamp_dialog_width(
                    px(460.),
                    window,
                ))
                .child(
                    gpui_kit::component::v_flex()
                        .w_full()
                        .gap_3()
                        .child(
                            gpui_kit::component::v_flex()
                                .w_full()
                                .gap_1p5()
                                .child(Label::new(tr("transfer.format_label")).text_sm())
                                .child(
                                    Select::new(&select_state)
                                        .id("export-format-select")
                                        .w_full()
                                        .accessibility_label(tr("transfer.format_label")),
                                ),
                        )
                        .when(supports_theme, |this| {
                            this.child(
                                gpui_kit::component::v_flex()
                                    .w_full()
                                    .gap_1p5()
                                    .child(Label::new(tr("transfer.theme_label")).text_sm())
                                    .child(
                                        Select::new(&theme_state)
                                            .id("export-theme-select")
                                            .w_full()
                                            .accessibility_label(tr("transfer.theme_label")),
                                    ),
                            )
                        })
                        .when(supports_paper, |this| {
                            this.child(
                                gpui_kit::component::v_flex()
                                    .w_full()
                                    .gap_1p5()
                                    .child(Label::new(tr("transfer.paper_size_label")).text_sm())
                                    .child(
                                        Select::new(&paper_state)
                                            .id("export-paper-select")
                                            .w_full()
                                            .accessibility_label(tr("transfer.paper_size_label")),
                                    ),
                            )
                        })
                        .when(supports_toc || supports_page_numbers, |this| {
                            this.child(
                                gpui_kit::component::v_flex()
                                    .w_full()
                                    .gap_2()
                                    .when(supports_toc, |this| {
                                        let label = tr("transfer.include_toc");
                                        this.child(
                                            Checkbox::new("export-include-toc")
                                                .checked(current_flags.toc)
                                                .label(label.clone())
                                                .accessibility_label(label)
                                                .on_click(move |checked, _, cx| {
                                                    flags_for_toc.update(cx, |f, cx| {
                                                        f.toc = *checked;
                                                        cx.notify();
                                                    });
                                                }),
                                        )
                                    })
                                    .when(supports_page_numbers, |this| {
                                        let label = tr("transfer.include_page_numbers");
                                        this.child(
                                            Checkbox::new("export-page-numbers")
                                                .checked(current_flags.page_numbers)
                                                .label(label.clone())
                                                .accessibility_label(label)
                                                .on_click(move |checked, _, cx| {
                                                    flags_for_pages.update(cx, |f, cx| {
                                                        f.page_numbers = *checked;
                                                        cx.notify();
                                                    });
                                                }),
                                        )
                                    }),
                            )
                        })
                        .child(
                            Label::new(tr("transfer.export_hint"))
                                .text_sm()
                                .text_color(muted),
                        ),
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
