//! Note-taking workflows: templates, daily notes, extract-to-note, merge, and mentions.

use std::rc::Rc;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogAction, DialogClose, DialogFooter};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::*;

use super::{Hooks, Workbench, notify};
use crate::i18n::{tr, tr_with};
use crate::shared::model::ItemId;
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
            crate::shared::features::link_first_mention(&current_text, title, &link)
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

    /// Opens a template picker (`CorePluginId::Templates`), recursively
    /// listing Markdown notes inside the configured (or conventional) template
    /// folder.
    pub fn open_template_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.features.templates {
            return;
        }
        let Some(workspace) = self.workspace else {
            return;
        };
        let candidates = crate::shared::features::list_templates(
            &self.documents,
            &self.features.templates_config,
        );
        if candidates.is_empty() {
            notify(window, tr("templates.none"), cx);
            return;
        }
        let entries = candidates
            .into_iter()
            .map(|(resource, label)| {
                (
                    SharedString::from(crate::shared::text::display_title(&label)),
                    SharedString::default(),
                    resource,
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

    /// Inserts today's date formatted with `templates_config.date_format` at
    /// the caret (`Command::InsertCurrentDate`).
    pub fn insert_current_date(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.features.templates {
            return;
        }
        let now_ms = crate::shared::text::now_millis() as i64;
        let formatted = crate::shared::features::format_moment_local(
            now_ms,
            self.features.templates_config.effective_date_format(),
        );
        self.insert_text_at_caret(&formatted, 0, window, cx);
    }

    /// Inserts the current time formatted with `templates_config.time_format`
    /// at the caret (`Command::InsertCurrentTime`).
    pub fn insert_current_time(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.features.templates {
            return;
        }
        let now_ms = crate::shared::text::now_millis() as i64;
        let formatted = crate::shared::features::format_moment_local(
            now_ms,
            self.features.templates_config.effective_time_format(),
        );
        self.insert_text_at_caret(&formatted, 0, window, cx);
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
        let templates_config = self.features.templates_config.clone();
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
                let raw = match result {
                    Ok(raw) => raw,
                    Err(error) => {
                        notify(window, error, cx);
                        return;
                    }
                };
                let now_ms = crate::shared::text::now_millis() as i64;
                let expanded = crate::shared::features::expand_template_at(
                    &raw,
                    &current_title,
                    now_ms,
                    &templates_config,
                );
                this.insert_text_at_caret(&expanded, 0, window, cx);
            },
        );
    }

    /// Opens today's daily note using the configured date format, folder, and
    /// template (`CorePluginId::DailyNotes`), creating it when it does not
    /// exist yet.
    pub fn open_daily_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.features.daily_notes {
            return;
        }
        let Some(workspace) = self.workspace else {
            return;
        };
        let daily_cfg = self.features.daily_notes_config.clone();
        let templates_cfg = self.features.templates_config.clone();
        let now_ms = crate::shared::text::now_millis() as i64;
        let today =
            crate::shared::features::format_moment_local(now_ms, daily_cfg.effective_date_format());
        if let Some(existing) = crate::shared::features::find_daily_note_with_config(
            &self.documents,
            &today,
            &daily_cfg,
        ) {
            self.open_document(existing, window, cx);
            return;
        }
        if self.is_guest() || !self.can_edit_in(workspace) {
            return;
        }
        let parent =
            crate::shared::features::find_daily_folder_with_config(&self.documents, &daily_cfg);
        if let Some(template_id) = crate::shared::features::find_daily_template_with_config(
            &self.documents,
            &daily_cfg,
            &templates_cfg,
        ) {
            let reply = self.backend.document_text(workspace, template_id);
            crate::shared::backend::settle_in(
                self,
                window,
                cx,
                reply,
                move |this, result, window, cx| {
                    let body = match result {
                        Ok(raw) if !raw.trim().is_empty() => {
                            crate::shared::features::expand_template_at(
                                &raw,
                                &today,
                                now_ms,
                                &templates_cfg,
                            )
                        }
                        Ok(_) => String::new(),
                        Err(error) => {
                            notify(window, error, cx);
                            return;
                        }
                    };
                    this.create_daily_note(workspace, parent, today, body, window, cx);
                },
            );
        } else {
            self.create_daily_note(workspace, parent, today, String::new(), window, cx);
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
            refmd_model::KIND_MARKDOWN.into(),
            parent,
        );
        crate::shared::backend::settle_in(
            self,
            window,
            cx,
            create,
            move |this, result, window, cx| {
                let new_id = match result {
                    Ok(new_id) => new_id,
                    Err(error) => {
                        notify(window, error, cx);
                        return;
                    }
                };
                if body.is_empty() {
                    this.open_item(workspace, new_id, window, cx);
                    return;
                }
                let write = this.backend.set_text(workspace, new_id, body);
                crate::shared::backend::settle_in(
                    this,
                    window,
                    cx,
                    write,
                    move |this, result, window, cx| {
                        if let Err(error) = result {
                            notify(window, error, cx);
                            return;
                        }
                        this.open_item(workspace, new_id, window, cx);
                    },
                );
            },
        );
    }

    /// Prompts for a title and extracts the current selection (or active block)
    /// into a new document, replacing it with a link (`CorePluginId::NoteComposer`).
    pub fn prompt_extract_to_new_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.features.note_composer {
            return;
        }
        let Some((workspace, current_res, selected_text, range)) = self.selected_extract_range(cx)
        else {
            notify(window, tr("composer.no_selection"), cx);
            return;
        };
        let default_title = crate::shared::features::default_extract_title(&selected_text);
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
            refmd_model::KIND_MARKDOWN.into(),
            parent,
        );
        crate::shared::backend::settle_in(
            self,
            window,
            cx,
            create,
            move |this, result, window, cx| {
                let new_id = match result {
                    Ok(new_id) => new_id,
                    Err(error) => {
                        notify(window, error, cx);
                        return;
                    }
                };
                let write = this.backend.set_text(workspace, new_id, extracted);
                crate::shared::backend::settle_in(
                    this,
                    window,
                    cx,
                    write,
                    move |this, result, window, cx| {
                        if let Err(error) = result {
                            notify(window, error, cx);
                            return;
                        }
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
        if !self.features.note_composer {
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
                let existing = match result {
                    Ok(existing) => existing,
                    Err(error) => {
                        notify(window, error, cx);
                        return;
                    }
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
                    move |this, result, window, cx| {
                        if let Err(error) = result {
                            notify(window, error, cx);
                            return;
                        }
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
