//! The views of the document tree beyond the editor: a selected folder, the
//! trash, and choosing where to move a document or folder.

use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_engine::document::KIND_FOLDER;
use refmd_engine::{Id, Permission};

use super::Workbench;
use crate::shared::ItemId;
use crate::shared::workbench::Place;

fn display_title(title: &str) -> SharedString {
    crate::shared::text::display_title(title).into()
}
use crate::desktop::backend::{describe, now};
use crate::desktop::share::SharePanel;
use crate::i18n::{tr, tr_with};

impl Workbench {
    /// Shows a folder: its name, and moving or trashing it.
    pub fn show_folder(&mut self, folder: ItemId, window: &mut Window, cx: &mut Context<Self>) {
        self.save_editor(cx);
        self.editor = None;
        self.folder = Some(folder);
        self.place = Place::Folder(folder);
        let title = self
            .documents
            .iter()
            .find(|document| document.resource == folder)
            .map(|document| document.title.clone())
            .unwrap_or_default();
        self.extra
            .folder_name
            .update(cx, |input, cx| input.set_value(title, window, cx));
        cx.notify();
    }

    /// Shows the documents and folders in the trash.
    pub fn show_trash(&mut self, cx: &mut Context<Self>) {
        self.save_editor(cx);
        self.editor = None;
        self.place = Place::Trash;
        self.refresh_lists(cx);
    }

    /// Renames the shown folder to the name in its field.
    pub(super) fn rename_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(workspace), Place::Folder(folder)) = (self.workspace, self.place) else {
            return;
        };
        let name = self.extra.folder_name.read(cx).value().trim().to_owned();
        let current = self
            .documents
            .iter()
            .find(|document| document.resource == folder)
            .map(|document| document.title.clone());
        if name.is_empty() || current.as_deref() == Some(name.as_str()) {
            return;
        }
        let result = self.backend.engine().rename_document(
            Id::from(workspace),
            Id::from(folder),
            &name,
            now(),
        );
        self.finish(result, window, cx);
    }

    /// The resource the move and trash commands act on: the open document,
    /// or the shown folder.
    fn target(&self, cx: &App) -> Option<ItemId> {
        match (&self.editor, self.place) {
            (Some(editor), _) => Some(editor.read(cx).resource()),
            (None, Place::Folder(folder)) => Some(folder),
            _ => None,
        }
    }

    pub fn trash_target(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(workspace), Some(target)) = (self.workspace, self.target(cx)) else {
            return;
        };
        self.save_editor(cx);
        let result =
            self.backend
                .engine()
                .trash_document(Id::from(workspace), Id::from(target), now());
        if result.is_ok() {
            self.editor = None;
            self.place = Place::Nothing;
        }
        self.finish(result, window, cx);
    }

    /// Opens the share dialog of the open document or shown folder.
    pub fn share_target(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(workspace), Some(target)) = (self.workspace, self.target(cx)) else {
            return;
        };
        let backend = self.backend.clone();
        let panel =
            cx.new(|cx| SharePanel::new(backend, Id::from(workspace), Id::from(target), cx));
        self.extra.share = Some(panel.clone());
        let name = self
            .documents
            .iter()
            .find(|document| document.resource == target)
            .map(|document| display_title(&document.title))
            .unwrap_or_default();
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title(tr_with("tree.share_title", &[("name", &name)]))
                .w(px(480.))
                .child(panel.clone())
        });
    }

    /// The share panel, once opened.
    pub fn share_panel(&self) -> Option<&Entity<SharePanel>> {
        self.extra.share.as_ref()
    }

    /// Opens the dialog that chooses where the open document or shown folder
    /// moves.
    pub fn choose_move_target(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.target(cx) else {
            return;
        };
        // Folders, except the target and what is beneath it, by path.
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
                current = self
                    .documents
                    .iter()
                    .find(|document| document.resource == step)
                    .and_then(|document| document.parent);
            }
            false
        };
        let mut choices: Vec<(Option<ItemId>, String)> =
            vec![(None, tr("tree.top_level").to_string())];
        for folder in self
            .documents
            .iter()
            .filter(|document| document.kind == KIND_FOLDER && !beneath(document.resource))
        {
            choices.push((Some(folder.resource), self.path_of(folder.resource)));
        }
        choices[1..].sort_by(|a, b| a.1.cmp(&b.1));
        let this = cx.entity().downgrade();
        let name = self
            .documents
            .iter()
            .find(|document| document.resource == target)
            .map(|document| display_title(&document.title))
            .unwrap_or_default();
        window.open_dialog(cx, move |dialog, _, _| {
            let this = this.clone();
            dialog
                .title(tr_with("tree.move_title", &[("name", &name)]))
                .w(px(420.))
                .child(v_flex().gap_1().children(choices.iter().enumerate().map(
                    |(index, (parent, path))| {
                        let this = this.clone();
                        let parent = *parent;
                        Button::new(("move-target", index))
                            .ghost()
                            .w_full()
                            .justify_start()
                            .icon(gpui_kit::component::IconName::Folder)
                            .label(path.clone())
                            .on_click(move |_, window, cx| {
                                this.update(cx, |this, cx| {
                                    this.move_target(target, parent, window, cx)
                                })
                                .ok();
                            })
                    },
                )))
        });
    }

    fn move_target(
        &mut self,
        target: ItemId,
        parent: Option<ItemId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace else {
            return;
        };
        self.save_editor(cx);
        let result = self.backend.engine().move_document(
            Id::from(workspace),
            Id::from(target),
            parent.map(Id::from),
            now(),
        );
        window.close_dialog(cx);
        self.finish(result, window, cx);
    }

    fn restore(&mut self, resource: ItemId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace else {
            return;
        };
        let result =
            self.backend
                .engine()
                .restore_document(Id::from(workspace), Id::from(resource), now());
        self.finish(result, window, cx);
    }

    fn confirm_purge(
        &mut self,
        resource: ItemId,
        name: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .title(tr_with("tree.purge_title", &[("name", &name)]))
                .description(tr("tree.purge_hint"))
                .confirm()
                .ok_text(tr("tree.purge"))
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, window, cx| {
                    this.update(cx, |this, cx| {
                        let Some(workspace) = this.workspace else {
                            return;
                        };
                        let result = this
                            .backend
                            .engine()
                            .purge_document(Id::from(workspace), Id::from(resource));
                        this.finish(result, window, cx);
                    })
                    .ok();
                    true
                })
        });
    }

    /// Sends a successful change and refreshes, or reports the failure.
    fn finish(
        &mut self,
        result: Result<(), refmd_engine::Error>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(()) => {
                self.backend.changed();
                self.refresh_lists(cx);
            }
            Err(error) => window.push_notification(describe(&error), cx),
        }
    }

    /// The path of a folder, such as `Projects / Archive`.
    fn path_of(&self, folder: ItemId) -> String {
        let mut parts = Vec::new();
        let mut current = Some(folder);
        while let Some(id) = current {
            let Some(document) = self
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

    /// The commands above the open document.
    pub(super) fn render_document_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let previewing = self.mode() == Some(crate::shared::layout::Mode::Preview);
        let can_share = self
            .workspace
            .is_some_and(|workspace| self.backend.engine().can_share(Id::from(workspace)));
        h_flex()
            .px_6()
            .pt_2()
            .gap_1()
            .justify_end()
            .when(can_share, |this| {
                this.child(
                    Button::new("share-document")
                        .ghost()
                        .small()
                        .label(tr("tree.share"))
                        .on_click(cx.listener(|this, _, window, cx| this.share_target(window, cx))),
                )
            })
            .child(
                Button::new("attach-file")
                    .ghost()
                    .small()
                    .label(tr("tree.attach"))
                    .on_click(cx.listener(|this, _, window, cx| this.attach_file(window, cx))),
            )
            .child(
                Button::new("open-history")
                    .ghost()
                    .small()
                    .label(tr("history.title"))
                    .on_click(cx.listener(|this, _, window, cx| this.open_history(window, cx))),
            )
            .child(
                Button::new("toggle-comments")
                    .ghost()
                    .small()
                    .label(if self.extra.comments.is_some() {
                        tr("tree.hide_comments")
                    } else {
                        tr("comments.title")
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_comments(window, cx))),
            )
            .child(
                Button::new("toggle-preview")
                    .ghost()
                    .small()
                    .label(if previewing {
                        tr("tree.edit")
                    } else {
                        tr("tree.preview")
                    })
                    .tooltip_with_action(
                        if previewing {
                            tr("tree.edit_tooltip")
                        } else {
                            tr("tree.preview_tooltip")
                        },
                        &crate::TogglePreview,
                        None,
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_preview(window, cx))),
            )
            .child(
                Button::new("move-document")
                    .ghost()
                    .small()
                    .label(tr("tree.move"))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.choose_move_target(window, cx)),
                    ),
            )
            .child(
                Button::new("trash-document")
                    .ghost()
                    .small()
                    .label(tr("tree.move_to_trash"))
                    .on_click(cx.listener(|this, _, window, cx| this.trash_target(window, cx))),
            )
    }

    pub(super) fn render_folder(&self, folder: ItemId, cx: &mut Context<Self>) -> AnyElement {
        let count = self
            .documents
            .iter()
            .filter(|document| document.parent == Some(folder))
            .count();
        v_flex()
            .size_full()
            .p_6()
            .gap_4()
            .child(
                v_flex()
                    .gap_2()
                    .child(Label::new(tr("tree.folder_name")))
                    .child(
                        Input::new(&self.extra.folder_name)
                            .id("folder-name")
                            .aria_label(tr("tree.folder_name")),
                    ),
            )
            .child(
                Label::new(match count {
                    0 => tr("tree.folder_empty").to_string(),
                    n => crate::i18n::count("count.items", n),
                })
                .text_color(cx.theme().muted_foreground),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("folder-new-document")
                            .label(tr("tree.new_document_here"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.new_document(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("share-document")
                            .label(tr("tree.share"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.share_target(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("move-document")
                            .label(tr("tree.move"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.choose_move_target(window, cx)
                            })),
                    )
                    .child(
                        Button::new("trash-document")
                            .label(tr("tree.move_to_trash"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.trash_target(window, cx)),
                            ),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn render_trash(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(workspace) = self.workspace else {
            return div().into_any_element();
        };
        let (trashed, can_purge) = {
            let engine = self.backend.engine();
            (
                engine
                    .trashed_documents(Id::from(workspace))
                    .unwrap_or_default(),
                engine
                    .permissions(Id::from(workspace))
                    .is_some_and(|permissions| permissions.contains(Permission::Purge)),
            )
        };
        let muted = cx.theme().muted_foreground;
        v_flex()
            .id("trash")
            .size_full()
            .p_6()
            .gap_2()
            .overflow_y_scroll()
            .child(
                Label::new(tr("tree.trash"))
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                Label::new(tr("tree.trash_hint"))
                    .text_sm()
                    .text_color(muted),
            )
            .when(trashed.is_empty(), |this| {
                this.child(Label::new(tr("tree.trash_empty")).text_color(muted))
            })
            .children(trashed.into_iter().enumerate().map(|(index, document)| {
                let resource = document.resource;
                let name = display_title(&document.title);
                let purge_name = name.clone();
                h_flex()
                    .id(("trashed", index))
                    .gap_2()
                    .py_1()
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .child(
                        Button::new(("restore-document", index))
                            .small()
                            .label(tr("tree.restore"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.restore(ItemId::from(resource), window, cx)
                            })),
                    )
                    .when(can_purge, |this| {
                        this.child(
                            Button::new(("purge-document", index))
                                .small()
                                .ghost()
                                .label(tr("tree.purge"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.confirm_purge(
                                        ItemId::from(resource),
                                        purge_name.clone(),
                                        window,
                                        cx,
                                    )
                                })),
                        )
                    })
            }))
            .into_any_element()
    }
}
