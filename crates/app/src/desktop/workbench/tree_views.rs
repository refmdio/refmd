//! The views of the document tree beyond the editor: a selected folder, the
//! trash, and choosing where to move a document or folder.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_engine::Id;

use super::Workbench;
use crate::shared::ItemId;
use crate::shared::workbench::Place;

fn display_title(title: &str) -> SharedString {
    crate::shared::text::display_title(title).into()
}
use crate::desktop::backend::Backend;
use crate::desktop::backend::{describe, now};
use crate::i18n::tr;
use crate::shared::panels::sharing::SharingPanel;
use crate::shared::panels::trash::{TrashEvent, TrashView};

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

    /// The trash of a workspace: the documents and folders in it.
    pub(super) fn trash_entity(
        &mut self,
        workspace: ItemId,
        cx: &mut Context<Self>,
    ) -> Entity<TrashView<Backend>> {
        let backend = self.backend.clone();
        let view = cx.new(|cx| TrashView::new(backend, workspace, cx));
        let subscription = cx.subscribe(&view, |this, _, event, cx| {
            let TrashEvent::Changed = event;
            this.refresh_lists(cx);
        });
        self.subscriptions.push(subscription);
        self.extra.trash = Some(view.clone());
        view
    }

    /// Opens the selected workspace's dialog at its trash.
    pub fn show_trash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_workspace_dialog(Some("trash"), window, cx);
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

    /// The sharing panel of a document or folder.
    pub(super) fn sharing_entity(
        &mut self,
        (workspace, target): (ItemId, ItemId),
        cx: &mut Context<Self>,
    ) -> Entity<SharingPanel<Backend>> {
        let backend = self.backend.clone();
        // Publications carry the diagrams the plugins draw, as images.
        let panel = cx.new(|cx| {
            let renderer: std::sync::Arc<dyn crate::shared::preview::BlockRenderer> =
                std::sync::Arc::new(crate::desktop::preview::Renderers::global(cx));
            SharingPanel::new(backend, workspace, target, cx).with_renderer(Some(renderer))
        });
        self.extra.share = Some(panel.clone());
        panel
    }

    /// Opens sharing the open document or shown folder, in the popover under
    /// its share button.
    pub fn share_target(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(workspace), Some(target)) =
            (self.workspace, crate::shared::moving::target(self, cx))
        else {
            return;
        };
        let _ = window;
        self.open_share((workspace, target), cx);
    }

    /// The share panel, once opened.
    #[cfg(test)]
    pub fn share_panel(&self) -> Option<&Entity<SharingPanel<Backend>>> {
        self.extra.share.as_ref()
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
            Err(error) => crate::shared::workbench::notify(window, describe(&error), cx),
        }
    }

    /// The commands above the open document.
    /// The frequent commands for the open document, in its pane's header:
    /// sharing it, when the account may, and its comments.
    pub(super) fn document_commands(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let can_share_or_publish = self.workspace.is_some_and(|workspace| {
            let engine = self.backend.engine();
            let ws = Id::from(workspace);
            engine.can_share(ws)
                || engine
                    .permissions(ws)
                    .is_some_and(|p| p.contains(refmd_engine::Permission::Publish))
        });
        let comments = self.comments_shown();
        let mut commands = Vec::new();
        let document = self
            .editing
            .layout
            .active_tab()
            .and_then(crate::shared::layout::Tab::document);
        if can_share_or_publish && let Some(document) = document {
            commands.push(
                self.share_popover(
                    document,
                    Button::new("share-document")
                        .ghost()
                        .small()
                        .icon(gpui_kit::component::Icon::new(
                            gpui_kit::assets::IconName::Share2,
                        ))
                        .tooltip(tr("tree.share"))
                        .accessibility_label(tr("tree.share")),
                    Anchor::TopRight,
                    cx,
                ),
            );
        }
        commands.push(
            Button::new("toggle-comments")
                .ghost()
                .small()
                .icon(gpui_kit::component::Icon::new(
                    gpui_kit::assets::IconName::MessageSquare,
                ))
                .tooltip(tr("comments.title"))
                .accessibility_label(tr("comments.title"))
                .selected(comments)
                .toggled(comments)
                .on_click(
                    cx.listener(|this, _, window, cx| Workbench::toggle_comments(this, window, cx)),
                )
                .into_any_element(),
        );
        commands
    }

    /// The document menu's commands: its tags and links, attaching a file,
    /// its history, moving it, and moving it to the trash; only its history
    /// where it may not be changed.
    pub(super) fn document_menu(
        this: &WeakEntity<Self>,
        menu: PopupMenu,
        editable: bool,
        exportable: bool,
    ) -> PopupMenu {
        let item =
            |label: SharedString, run: fn(&mut Workbench, &mut Window, &mut Context<Workbench>)| {
                let this = this.clone();
                PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    this.update(cx, |this, cx| run(this, window, cx)).ok();
                })
            };
        let history = item(tr("history.menu"), |this, window, cx| {
            this.open_history(window, cx)
        });
        let export = item(tr("transfer.export_doc_menu"), |this, window, cx| {
            crate::shared::transfer::confirm_export_document(this, window, cx)
        });
        if !editable {
            let menu = menu.item(history);
            return if exportable { menu.item(export) } else { menu };
        }
        let menu = menu
            .item(item(tr("tags.menu"), crate::shared::tags::open_details))
            .item(item(tr("tree.attach_menu"), |this, window, cx| {
                this.attach_file(window, cx)
            }))
            .item(history);
        let menu = if exportable { menu.item(export) } else { menu };
        menu.separator()
            .item(item(tr("tree.move_menu"), |this, window, cx| {
                crate::shared::moving::choose_move_target(this, window, cx)
            }))
            .item(item(tr("tree.move_to_trash"), |this, window, cx| {
                crate::shared::moving::trash_target(this, window, cx)
            }))
    }

    pub(super) fn render_folder(&self, folder: ItemId, cx: &mut Context<Self>) -> AnyElement {
        let count = self
            .documents
            .iter()
            .filter(|document| document.parent == Some(folder))
            .count();
        let title = self
            .documents
            .iter()
            .find(|document| document.resource == folder)
            .map(|document| display_title(&document.title))
            .unwrap_or_default();
        v_flex()
            .size_full()
            .p_6()
            .gap_5()
            // The folder, what it holds, and what to do with it.
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                gpui_kit::component::Icon::new(
                                    gpui_kit::component::IconName::Folder,
                                )
                                .text_color(cx.theme().muted_foreground),
                            )
                            .child(
                                crate::shared::workbench::section_heading("heading-folder", title)
                                    .text_xl(),
                            ),
                    )
                    .child(
                        Label::new(match count {
                            0 => tr("tree.folder_empty").to_string(),
                            n => crate::i18n::count("count.items", n),
                        })
                        .text_sm()
                        .text_color(cx.theme().muted_foreground),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        Button::new("folder-new-document")
                            .label(tr("tree.new_document_here"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.new_document(window, cx)),
                            ),
                    )
                    .when_some(
                        self.workspace.filter(|workspace| {
                            self.backend.engine().can_share(Id::from(*workspace))
                        }),
                        |this, workspace| {
                            this.child(self.share_popover(
                                (workspace, folder),
                                Button::new("share-document").label(tr("tree.share")),
                                Anchor::TopLeft,
                                cx,
                            ))
                        },
                    )
                    .child(
                        Button::new("move-document")
                            .label(tr("tree.move"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                crate::shared::moving::choose_move_target(this, window, cx)
                            })),
                    )
                    .child(
                        Button::new("trash-document")
                            .ghost()
                            .label(tr("tree.move_to_trash"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                crate::shared::moving::trash_target(this, window, cx)
                            })),
                    ),
            )
            // Renaming, at the width of a name.
            .child(
                v_flex()
                    .gap_1()
                    .max_w(px(420.))
                    .child(Label::new(tr("tree.folder_name")).text_sm())
                    .child(
                        Input::new(&self.extra.folder_name)
                            .id("folder-name")
                            .aria_label(tr("tree.folder_name")),
                    ),
            )
            .into_any_element()
    }
}
