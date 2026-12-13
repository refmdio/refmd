//! Note-taking workflows: templates, daily notes, extract-to-note, merge, and mentions.

use std::rc::Rc;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogAction, DialogClose, DialogFooter};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::*;

use super::{Hooks, Workbench, notify};
use crate::i18n::{tr, tr_with};
use crate::shared::model::{DocumentItem, ItemId};
use crate::shared::theme_parts::dialog_part;

impl<B: Hooks> Workbench<B> {
    /// Replaces the first unlinked mention of `title` in the active document
    /// with a Markdown link to `(workspace, target)`.
    pub fn link_unlinked_mention(
        &mut self,
        workspace: ItemId,
        target: ItemId,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.editor.clone() else {
            return;
        };
        let current_text = editor.read(cx).body().read(cx).value().to_string();
        let link = crate::shared::tags::markdown_link(title, workspace, target);
        let Some(updated) =
            crate::shared::core_plugins::link_first_mention(&current_text, title, &link)
        else {
            return;
        };
        editor.update(cx, |ed, cx| {
            ed.body()
                .update(cx, |body, cx| body.set_value(updated.clone(), window, cx));
            ed.save_now(cx);
        });
        cx.notify();
    }

    /// Opens a template picker (`CorePluginId::Templates`), prioritizing
    /// documents inside a `Templates` / `テンプレート` folder if one exists.
    pub fn open_template_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.core_plugins.templates {
            return;
        }
        let Some(workspace) = self.workspace else {
            return;
        };
        let template_folders: Vec<ItemId> = self
            .documents
            .iter()
            .filter(|d| {
                d.is_folder()
                    && matches!(
                        d.title.trim().to_ascii_lowercase().as_str(),
                        "templates" | "template" | "テンプレート"
                    )
            })
            .map(|d| d.resource)
            .collect();
        let candidates: Vec<&DocumentItem> = if !template_folders.is_empty() {
            let in_folder: Vec<&DocumentItem> = self
                .documents
                .iter()
                .filter(|d| {
                    !d.is_folder()
                        && d.parent
                            .is_some_and(|parent| template_folders.contains(&parent))
                })
                .collect();
            if in_folder.is_empty() {
                self.documents.iter().filter(|d| !d.is_folder()).collect()
            } else {
                in_folder
            }
        } else {
            self.documents.iter().filter(|d| !d.is_folder()).collect()
        };
        if candidates.is_empty() {
            notify(window, tr("templates.none"), cx);
            return;
        }
        let entries = candidates
            .into_iter()
            .map(|d| {
                (
                    SharedString::from(crate::shared::text::display_title(&d.title)),
                    SharedString::default(),
                    d.resource,
                )
            })
            .collect();
        self.show_picker(
            tr("templates.pick_title"),
            tr("templates.pick_placeholder"),
            entries,
            Rc::new(move |this, template_id, window, cx| {
                this.insert_template(workspace, template_id, window, cx)
            }),
            window,
            cx,
        );
    }

    pub(super) fn insert_template(
        &mut self,
        workspace: ItemId,
        template_id: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_title = self
            .editor
            .as_ref()
            .and_then(|ed| {
                let res = ed.read(cx).resource();
                self.documents
                    .iter()
                    .find(|d| d.resource == res)
                    .map(|d| d.title.clone())
            })
            .unwrap_or_default();
        let target_doc = self.focused_document();
        let reply = self.backend.document_text(workspace, template_id);
        crate::shared::backend::settle_in(
            self,
            window,
            cx,
            reply,
            move |this, result, window, cx| {
                if this.focused_document() != target_doc {
                    return;
                }
                let Ok(raw) = result else {
                    return;
                };
                let now_ms = crate::shared::text::now_millis() as i64;
                let date = crate::shared::plugins::template::format_local(now_ms, "%Y-%m-%d");
                let time = crate::shared::plugins::template::format_local(now_ms, "%H:%M");
                let expanded = crate::shared::core_plugins::expand_template(
                    &raw,
                    &current_title,
                    &date,
                    &time,
                );
                this.insert_text_at_caret(&expanded, 0, window, cx);
            },
        );
    }

    /// Opens today's daily note (`YYYY-MM-DD`), creating it (with a matching
    /// daily template if present) when it does not exist yet (`CorePluginId::DailyNotes`).
    pub fn open_daily_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.core_plugins.daily_notes {
            return;
        }
        let Some(workspace) = self.workspace else {
            return;
        };
        let now_ms = crate::shared::text::now_millis() as i64;
        let today = crate::shared::plugins::template::format_local(now_ms, "%Y-%m-%d");
        let time = crate::shared::plugins::template::format_local(now_ms, "%H:%M");
        if let Some(existing) =
            crate::shared::core_plugins::find_daily_note(&self.documents, &today)
        {
            self.open_document(existing, window, cx);
            return;
        }
        if self.is_guest() || !self.can_edit_in(workspace) {
            return;
        }
        let parent = crate::shared::core_plugins::find_daily_folder(&self.documents);
        if let Some(template_id) = crate::shared::core_plugins::find_daily_template(&self.documents)
        {
            let reply = self.backend.document_text(workspace, template_id);
            crate::shared::backend::settle_in(
                self,
                window,
                cx,
                reply,
                move |this, result, window, cx| {
                    let body = match result {
                        Ok(raw) if !raw.trim().is_empty() => {
                            crate::shared::core_plugins::expand_template(
                                &raw, &today, &today, &time,
                            )
                        }
                        _ => format!("# {today}\n\n"),
                    };
                    this.create_daily_note(workspace, parent, today, body, window, cx);
                },
            );
        } else {
            let body = format!("# {today}\n\n");
            self.create_daily_note(workspace, parent, today, body, window, cx);
        }
    }

    pub(super) fn create_daily_note(
        &mut self,
        workspace: ItemId,
        parent: Option<ItemId>,
        title: String,
        body: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let create = self.backend.create_document(
            workspace,
            title,
            refmd_web_api::KIND_MARKDOWN.into(),
            parent,
        );
        crate::shared::backend::settle_in(
            self,
            window,
            cx,
            create,
            move |this, result, window, cx| {
                let Ok(new_id) = result else {
                    return;
                };
                let write = this.backend.set_text(workspace, new_id, body);
                crate::shared::backend::settle_in(
                    this,
                    window,
                    cx,
                    write,
                    move |this, _, window, cx| {
                        this.open_item(workspace, new_id, window, cx);
                    },
                );
            },
        );
    }

    /// Prompts for a title and extracts the current selection (or active block)
    /// into a new document, replacing it with a link (`CorePluginId::NoteComposer`).
    pub fn prompt_extract_to_new_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.core_plugins.note_composer {
            return;
        }
        let Some((workspace, current_res, selected_text, range)) = self.selected_extract_range(cx)
        else {
            notify(window, tr("composer.no_selection"), cx);
            return;
        };
        let default_title = crate::shared::core_plugins::default_extract_title(&selected_text);
        let input = cx.new(|cx| {
            let mut state =
                InputState::new(window, cx).placeholder(tr("composer.new_title_placeholder"));
            state.set_value(default_title, window, cx);
            state.focus(window, cx);
            state
        });
        let this = cx.entity().downgrade();
        window.open_dialog(
            cx,
            dialog_part(move |dialog, _, _| {
                let this = this.clone();
                let input_ok = input.clone();
                let extracted = selected_text.clone();
                let range = range.clone();
                dialog
                    .title(tr("composer.extract_title"))
                    .w(px(400.))
                    .on_ok(move |_, window, cx| {
                        let title = input_ok.read(cx).value().trim().to_owned();
                        if title.is_empty() {
                            return false;
                        }
                        this.update(cx, |wb, cx| {
                            wb.extract_to_new_note(
                                workspace,
                                current_res,
                                title,
                                extracted.clone(),
                                range.clone(),
                                window,
                                cx,
                            )
                        })
                        .ok();
                        true
                    })
                    .child(
                        Input::new(&input)
                            .id("composer-extract-title")
                            .aria_label(tr("composer.new_title_placeholder")),
                    )
                    .footer(
                        DialogFooter::new()
                            .child(
                                DialogClose::new()
                                    .trigger(|button| button.label(tr("common.cancel"))),
                            )
                            .child(
                                DialogAction::new().child(
                                    Button::new("composer-extract-confirm")
                                        .primary()
                                        .label(tr("composer.extract_action")),
                                ),
                            ),
                    )
            }),
        );
    }

    pub(super) fn selected_extract_range(
        &self,
        cx: &App,
    ) -> Option<(ItemId, ItemId, String, std::ops::Range<usize>)> {
        let tab = self.active_tab()?;
        let ed = tab.editor.read(cx);
        let (workspace, resource) = (ed.workspace(), ed.resource());
        let body = ed.body().read(cx);
        let full = body.value().to_string();
        let range = body.selected_range();
        if !range.is_empty() && range.end <= full.len() {
            let slice = full[range.clone()].to_owned();
            if !slice.trim().is_empty() {
                return Some((workspace, resource, slice, range));
            }
        }
        if let Some(rendered) = &tab.rendered
            && let Some(active) = rendered.read(cx).active_range()
            && active.end <= full.len()
        {
            let slice = full[active.clone()].to_owned();
            if !slice.trim().is_empty() {
                return Some((workspace, resource, slice, active));
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn extract_to_new_note(
        &mut self,
        workspace: ItemId,
        current_res: ItemId,
        title: String,
        extracted: String,
        range: std::ops::Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let parent = self
            .documents
            .iter()
            .find(|d| d.resource == current_res)
            .and_then(|d| d.parent);
        let create = self.backend.create_document(
            workspace,
            title.clone(),
            refmd_web_api::KIND_MARKDOWN.into(),
            parent,
        );
        crate::shared::backend::settle_in(
            self,
            window,
            cx,
            create,
            move |this, result, window, cx| {
                let Ok(new_id) = result else {
                    return;
                };
                let write = this.backend.set_text(workspace, new_id, extracted);
                crate::shared::backend::settle_in(
                    this,
                    window,
                    cx,
                    write,
                    move |this, _, window, cx| {
                        let link = crate::shared::tags::markdown_link(&title, workspace, new_id);
                        if let Some(editor) = this.editor.clone()
                            && editor.read(cx).resource() == current_res
                        {
                            let full = editor.read(cx).body().read(cx).value().to_string();
                            if range.end <= full.len() {
                                let mut updated = String::with_capacity(full.len() + link.len());
                                updated.push_str(&full[..range.start]);
                                updated.push_str(&link);
                                updated.push_str(&full[range.end..]);
                                editor.update(cx, |ed, cx| {
                                    ed.body()
                                        .update(cx, |body, cx| body.set_value(updated, window, cx));
                                    ed.save_now(cx);
                                });
                            }
                        }
                        this.select_workspace(workspace, cx);
                        notify(
                            window,
                            tr_with("composer.extracted", &[("title", &title)]),
                            cx,
                        );
                    },
                );
            },
        );
    }

    /// Opens a picker to merge the current document's contents into another
    /// document (`CorePluginId::NoteComposer`).
    pub fn open_merge_document_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.core_plugins.note_composer {
            return;
        }
        let Some((workspace, current_res)) = self.editor.as_ref().map(|ed| {
            let ed = ed.read(cx);
            (ed.workspace(), ed.resource())
        }) else {
            return;
        };
        let entries: Vec<_> = self
            .documents
            .iter()
            .filter(|d| !d.is_folder() && d.resource != current_res)
            .map(|d| {
                (
                    SharedString::from(crate::shared::text::display_title(&d.title)),
                    SharedString::default(),
                    d.resource,
                )
            })
            .collect();
        if entries.is_empty() {
            notify(window, tr("composer.no_target"), cx);
            return;
        }
        self.show_picker(
            tr("composer.merge_title"),
            tr("composer.merge_placeholder"),
            entries,
            Rc::new(move |this, target, window, cx| {
                this.merge_into_document(workspace, current_res, target, window, cx)
            }),
            window,
            cx,
        );
    }

    pub(super) fn merge_into_document(
        &mut self,
        workspace: ItemId,
        source_res: ItemId,
        target_res: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.editor.clone() else {
            return;
        };
        if editor.read(cx).resource() != source_res {
            return;
        }
        let source_text = editor.read(cx).body().read(cx).value().to_string();
        let target_title = self
            .documents
            .iter()
            .find(|d| d.resource == target_res)
            .map(|d| d.title.clone())
            .unwrap_or_default();
        let read_target = self.backend.document_text(workspace, target_res);
        crate::shared::backend::settle_in(
            self,
            window,
            cx,
            read_target,
            move |this, result, window, cx| {
                let Ok(existing) = result else {
                    return;
                };
                let merged = if existing.trim().is_empty() {
                    source_text
                } else {
                    format!("{}\n\n{}", existing.trim_end(), source_text)
                };
                let write = this.backend.set_text(workspace, target_res, merged);
                crate::shared::backend::settle_in(
                    this,
                    window,
                    cx,
                    write,
                    move |this, _, window, cx| {
                        this.open_document(target_res, window, cx);
                        notify(
                            window,
                            tr_with("composer.merged", &[("title", &target_title)]),
                            cx,
                        );
                    },
                );
            },
        );
    }
}
