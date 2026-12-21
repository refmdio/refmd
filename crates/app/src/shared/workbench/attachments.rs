//! File-drop attachment uploads and plugin view attach/wikilink pickers for [`Workbench`].

use std::rc::Rc;

use gpui_kit::*;

use super::{Hooks, UploadingAttachment, Workbench, notify};
use crate::i18n::tr;
use crate::shared::model::ItemId;
use crate::shared::text::display_title;

impl<B: Hooks> Workbench<B> {
    pub(crate) fn active_plugin_view(
        &self,
    ) -> Option<(
        ItemId,
        ItemId,
        Entity<crate::shared::plugins::view::PluginView>,
    )> {
        let focused = self.editing.layout.focused;
        let (workspace, resource) = self
            .editing
            .layout
            .active_tab()
            .and_then(crate::shared::layout::Tab::document)?;
        let view = self
            .editing
            .open
            .get(&(focused, workspace, resource))
            .and_then(|open| open.view.clone())?;
        Some((workspace, resource, view))
    }

    pub(crate) fn plugin_view_document(
        &self,
        view: &Entity<crate::shared::plugins::view::PluginView>,
    ) -> Option<(ItemId, ItemId)> {
        if let Some(found) = self
            .editing
            .open
            .iter()
            .find(|(_, open)| open.view.as_ref() == Some(view))
            .map(|(&(_, workspace, resource), _)| (workspace, resource))
        {
            return Some(found);
        }
        // Sidebar panes whose plugin also contributes a document type attach
        // to the workspace's document of that type (generic across all plugins).
        if let Some((pane, _)) = self.plugins.panes.iter().find(|(_, v)| v == view)
            && let Some(workspace) = self.workspace
            && let Some(host) = self.plugin_host()
            && let Some(info) = host.installed().into_iter().find(|i| i.id == pane.plugin)
        {
            for dt in &info.manifest.contributes.document_types {
                let Some(dt_id) = dt["id"].as_str() else {
                    continue;
                };
                let qualified = format!("{}/{}", pane.plugin, dt_id);
                if let Some(doc) = self
                    .documents
                    .iter()
                    .find(|d| !d.is_folder() && (d.kind == qualified || d.kind == dt_id))
                {
                    return Some((workspace, doc.resource));
                }
            }
        }
        None
    }

    pub(super) fn apply_pending_plugin_attach(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((view, target)) = self.pending_plugin_attach.take() else {
            return;
        };
        let Some((workspace, resource)) = self.plugin_view_document(&view) else {
            return;
        };
        let picked = B::open_file(self, Vec::new(), window, cx);
        let backend = self.backend.clone();
        let wb = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let Some((name, content)) = picked.await else {
                return;
            };
            let result = backend
                .attach_bytes(workspace, resource, name.clone(), content)
                .await;
            cx.update(|window, cx| match result {
                Ok((_, relative_path)) => {
                    let link = crate::shared::preview::attachment_link(&name, &relative_path);
                    view.update(cx, |view, cx| view.deliver_attachment(&target, link, cx));
                    if let Some(wb) = wb.upgrade() {
                        wb.update(cx, |wb, cx| {
                            wb.refresh_plugin_view_attachments(workspace, resource, &view, cx);
                        });
                    }
                }
                Err(error) => notify(window, error, cx),
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn apply_pending_plugin_wikilink(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((view, target, replace_trigger)) = self.pending_plugin_wikilink.take() else {
            return;
        };
        if !view.read(cx).can_use_document_pickers() {
            return;
        }
        let current = self
            .plugin_view_document(&view)
            .map(|(_, resource)| resource);
        let entries: Vec<(SharedString, SharedString, ItemId)> = self
            .documents
            .iter()
            .filter(|item| !item.is_folder() && Some(item.resource) != current)
            .map(|item| {
                (
                    SharedString::from(display_title(&item.title)),
                    SharedString::default(),
                    item.resource,
                )
            })
            .collect();
        self.show_picker(
            tr("doclinks.title"),
            tr("doclinks.placeholder"),
            entries,
            Rc::new(move |this, resource, window, cx| {
                let Some(title) = this
                    .documents
                    .iter()
                    .find(|item| item.resource == resource)
                    .map(|item| item.title.clone())
                else {
                    return;
                };
                view.update(cx, |view, cx| {
                    view.deliver_wikilink(&target, &title, replace_trigger, window, cx)
                });
            }),
            window,
            cx,
        );
    }

    fn active_rendered_caret(&self, cx: &App) -> Option<usize> {
        let focused = self.editing.layout.focused;
        let (workspace, resource) = self
            .editing
            .layout
            .active_tab()
            .and_then(crate::shared::layout::Tab::document)?;
        let open = self.editing.open.get(&(focused, workspace, resource))?;
        if open.as_text {
            return None;
        }
        open.rendered.as_ref()?.read(cx).caret_offset(cx)
    }

    /// Highlights editable text areas of the active plugin view (e.g. Journal
    /// composer) during a file drag. Returns `true` when an editable plugin
    /// view handled the drop indicator itself (so the outer full-window drop
    /// overlay should stay hidden).
    pub fn set_file_drop_active(&mut self, active: bool, cx: &mut Context<Self>) -> bool {
        let mut handled = false;
        let active_view = self.active_plugin_view().map(|(_, _, view)| view);
        let editable = self
            .active_tab()
            .is_some_and(|open| open.editor.read(cx).editable());
        for open in self.editing.open.values() {
            if let Some(view) = &open.view {
                let highlight = active && editable && active_view.as_ref() == Some(view);
                if highlight {
                    handled = true;
                }
                view.update(cx, |view, cx| view.set_file_drop_active(highlight, cx));
            }
        }
        handled
    }

    /// Encrypts and attaches dropped files (from Web DataTransfer or Desktop
    /// drag-and-drop) to the active Markdown editor or plugin view (e.g. Journal).
    pub fn attach_dropped_bytes(
        &mut self,
        files: Vec<(String, Vec<u8>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if files.is_empty() {
            return;
        }
        if self.active_plugin_view().is_none()
            && self.mode() == Some(crate::shared::layout::Mode::Source)
            && self.dispatch_plugin_editor_drop_bytes(files.clone(), window, cx)
        {
            return;
        }
        self.attach_dropped_bytes_direct(files, window, cx);
    }

    pub(crate) fn attach_dropped_bytes_direct(
        &mut self,
        files: Vec<(String, Vec<u8>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if files.is_empty() {
            return;
        }
        let total = files.len();
        let backend = self.backend.clone();
        // Check the active plugin view before `self.editor`, because plugin
        // tabs also keep a backing `Editor` entity in `self.editor`.
        if let Some((workspace, resource, view)) = self.active_plugin_view() {
            if !self
                .active_tab()
                .is_some_and(|open| open.editor.read(cx).editable())
            {
                return;
            }
            cx.spawn_in(window, async move |this, cx| {
                for (index, (name, bytes)) in files.into_iter().enumerate() {
                    let _ = this.update(cx, |this, cx| {
                        this.uploading_attachment = Some(UploadingAttachment {
                            current: index + 1,
                            total,
                            name: name.clone(),
                        });
                        cx.notify();
                    });
                    let result = backend
                        .attach_bytes(workspace, resource, name.clone(), bytes)
                        .await;
                    let keep = cx
                        .update(|window, cx| match result {
                            Ok((_, relative_path)) => {
                                let link =
                                    crate::shared::preview::attachment_link(&name, &relative_path);
                                view.update(cx, |view, cx| {
                                    view.deliver_attachment("composer", link, cx)
                                });
                                let _ = this.update(cx, |this, cx| {
                                    this.refresh_plugin_view_attachments(
                                        workspace, resource, &view, cx,
                                    );
                                });
                            }
                            Err(error) => notify(window, error, cx),
                        })
                        .is_ok();
                    if !keep {
                        break;
                    }
                }
                let _ = this.update(cx, |this, cx| {
                    this.uploading_attachment = None;
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        if let Some(editor) = self.editor.clone() {
            if !editor.read(cx).editable() {
                return;
            }
            let (workspace, resource, initial_caret) = {
                let ed = editor.read(cx);
                let caret = self
                    .active_rendered_caret(cx)
                    .unwrap_or_else(|| ed.cursor_offset(cx));
                (ed.workspace(), ed.resource(), caret)
            };
            cx.spawn_in(window, async move |this, cx| {
                let mut next_offset = initial_caret;
                for (index, (name, bytes)) in files.into_iter().enumerate() {
                    let _ = this.update(cx, |this, cx| {
                        this.uploading_attachment = Some(UploadingAttachment {
                            current: index + 1,
                            total,
                            name: name.clone(),
                        });
                        cx.notify();
                    });
                    let result = backend
                        .attach_bytes(workspace, resource, name.clone(), bytes)
                        .await;
                    let keep = cx
                        .update(|window, cx| match result {
                            Ok((_, relative_path)) => {
                                let link =
                                    crate::shared::preview::attachment_link(&name, &relative_path);
                                editor.update(cx, |editor, cx| {
                                    let before_len = editor.text_len(cx);
                                    editor.insert_attachment_link_at(
                                        next_offset,
                                        &link,
                                        window,
                                        cx,
                                    );
                                    let added = editor.text_len(cx).saturating_sub(before_len);
                                    next_offset = next_offset.saturating_add(added);
                                });
                                let _ = this.update(cx, |this, cx| {
                                    let previews: Vec<_> = this
                                        .editing
                                        .open
                                        .iter()
                                        .filter(|((_, ws, res), _)| {
                                            *ws == workspace && *res == resource
                                        })
                                        .filter_map(|(_, open)| {
                                            open.plugin_preview
                                                .as_ref()
                                                .map(|(_, _, view)| view.clone())
                                        })
                                        .collect();
                                    for preview in previews {
                                        this.refresh_plugin_view_attachments(
                                            workspace, resource, &preview, cx,
                                        );
                                    }
                                });
                            }
                            Err(error) => notify(window, error, cx),
                        })
                        .is_ok();
                    if !keep {
                        break;
                    }
                }
                let _ = this.update(cx, |this, cx| {
                    this.uploading_attachment = None;
                    cx.notify();
                });
            })
            .detach();
        }
    }
}
