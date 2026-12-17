//! Workbench lifecycle for device-local temporary notes: creation,
//! TTL persistence & expiration, close confirmation, and promotion to a
//! workspace document.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogAction, DialogClose, DialogFooter};
use gpui_kit::component::label::Label;
use gpui_kit::component::{Sizable as _, WindowExt as _};
use gpui_kit::*;
use refmd_model::KIND_MARKDOWN;

use super::SAVE_LAYOUT_DELAY;
use crate::i18n::{tr, tr_with};
use crate::shared::backend::settle_in;
use crate::shared::layout::{Mode, OpenMode, PaneId, Tab};
use crate::shared::model::ItemId;
use crate::shared::scratch::{
    SCRATCH_WORKSPACE, ScratchNote, ScratchTtl, is_scratch_workspace, next_scratch_id,
};
use crate::shared::text::{display_title, now_millis};
use crate::shared::theme_parts::dialog_part;
use crate::shared::workbench::{Hooks, Place, Workbench, notify};

impl<B: Hooks> Workbench<B> {
    /// Schedules persisting active temporary notes to device-local settings.
    pub(crate) fn persist_scratch(&mut self, cx: &mut Context<Self>) {
        if !self.editing.scratch_loaded {
            return;
        }
        self.editing.save_scratch = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_LAYOUT_DELAY).await;
            this.update(cx, |this, cx| this.persist_scratch_now(cx))
                .ok();
        }));
    }

    /// Immediately persists active temporary notes to device-local settings.
    pub(crate) fn persist_scratch_now(&mut self, cx: &mut Context<Self>) {
        self.editing.save_scratch = None;
        if !self.editing.scratch_loaded {
            return;
        }
        let reply = self.backend.set_setting(
            crate::shared::scratch::SETTING,
            self.editing.scratch.to_json(),
        );
        crate::shared::backend::settle(self, cx, reply, |_, result, _| {
            #[cfg(target_arch = "wasm32")]
            if result.is_ok()
                && let Some(storage) =
                    web_sys::window().and_then(|w| w.local_storage().ok().flatten())
            {
                let _ = storage.set_item("refmd.sync.scratch", &now_millis().to_string());
            }
            #[cfg(not(target_arch = "wasm32"))]
            let _ = result;
        });
    }

    /// Reloads device-local temporary notes from storage (e.g. when another
    /// browser tab updates them) without clobbering a pending local save.
    #[cfg(target_arch = "wasm32")]
    pub fn reload_scratch(&mut self, cx: &mut Context<Self>) {
        if self.is_guest() || self.editing.save_scratch.is_some() {
            return;
        }
        let reply = self.backend.setting(crate::shared::scratch::SETTING);
        crate::shared::backend::settle(self, cx, reply, |this, result, cx| {
            if let Ok(Some(text)) = result {
                let loaded = crate::shared::scratch::ScratchStore::from_json(&text, now_millis());
                this.editing.scratch.merge_loaded(loaded);
                this.editing.scratch_loaded = true;
                cx.notify();
            }
        });
    }

    /// Looks up a temporary note by its ID.
    pub fn scratch_note(&self, id: ItemId) -> Option<&ScratchNote> {
        self.editing.scratch.get(id)
    }

    /// Opens a new device-local temporary note in a new tab (reusing a blank
    /// tab if one is active) and focuses its body for immediate typing.
    pub fn open_temporary_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.features.temporary_notes || self.is_guest() {
            return;
        }
        self.open_temporary_note_with(String::new(), String::new(), window, cx);
    }

    /// Opens a pre-populated temporary note (e.g. from PWA `share_target`)
    /// that can be edited immediately or saved into a workspace.
    #[cfg(target_arch = "wasm32")]
    pub fn open_shared_capture(
        &mut self,
        title: String,
        body: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_guest() {
            return;
        }
        self.open_temporary_note_with(title, body, window, cx);
    }

    fn open_temporary_note_with(
        &mut self,
        title: String,
        body: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_editor(cx);
        let focused = self.editing.layout.focused;
        if let Some(leader) = self.editing.layout.leader_of(focused) {
            self.editing.layout.focus(leader);
        }
        let now = now_millis();
        let id = next_scratch_id(now);
        let mut note = ScratchNote::new(id, now);
        note.title = title.clone();
        note.body = body;
        self.editing.scratch.insert(note);
        self.persist_scratch_now(cx);

        let open_mode = match self.editing.open_mode {
            OpenMode::Split if self.shell.narrow => OpenMode::Plain,
            mode => mode,
        };
        let initial_mode = match open_mode {
            OpenMode::View => Mode::Rendered,
            mode => mode.mode(),
        };
        let mut tab = Tab::new(SCRATCH_WORKSPACE, id, title);
        tab.mode = initial_mode;
        self.editing.layout.open(tab);
        if open_mode == OpenMode::Split {
            self.ensure_view_pane();
        }
        self.forget_hidden_tabs(cx);
        self.nvim.config_editor = None;
        self.place = Place::Nothing;
        self.sidebar_open = false;
        self.shell.mobile_sheet = crate::shared::shell::MobileSheet::None;
        if self.shell.narrow {
            self.shell.right_open = false;
        }
        let pane = self.editing.layout.focused;
        if let Some(tab) = self.editing.layout.active_tab().cloned() {
            self.ensure_tab(pane, &tab, window, cx);
        }
        self.sync_editor(window, cx);
        self.focus_active(window, cx);
        self.layout_changed(cx);
        cx.notify();
    }

    /// Changes the auto-expiration timer for a temporary note and resets its
    /// countdown from now.
    pub fn set_scratch_ttl(&mut self, id: ItemId, ttl: ScratchTtl, cx: &mut Context<Self>) {
        let Some(note) = self.editing.scratch.get_mut(id) else {
            return;
        };
        note.ttl = ttl;
        note.updated_at_ms = now_millis();
        self.persist_scratch_now(cx);
        cx.notify();
    }

    /// Removes any temporary notes whose TTL has elapsed and closes their tabs.
    pub(crate) fn prune_expired_scratch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editing.pending_scratch_prune {
            return;
        }
        self.editing.pending_scratch_prune = false;
        self.prune_expired_scratch_at(now_millis(), window, cx);
    }

    /// Removes temporary notes expired as of `now_ms` and closes their tabs.
    pub(crate) fn prune_expired_scratch_at(
        &mut self,
        now_ms: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let expired = self.editing.scratch.prune_expired(now_ms);
        if expired.is_empty() {
            return;
        }
        self.persist_scratch_now(cx);
        let closing: Vec<(PaneId, usize)> = self
            .editing
            .layout
            .tabs()
            .into_iter()
            .filter(|(_, _, tab)| {
                tab.document()
                    .is_some_and(|(ws, res)| is_scratch_workspace(ws) && expired.contains(&res))
            })
            .map(|(pane, index, _)| (pane, index))
            .collect();
        for (pane, index) in closing.into_iter().rev() {
            self.close_tab(pane, index, window, cx);
        }
        notify(window, tr("scratch.expired_notice"), cx);
    }

    /// Closes a tab, prompting for confirmation first when closing the last
    /// pane of a non-empty temporary note.
    pub fn request_close_tab(
        &mut self,
        pane: PaneId,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self
            .editing
            .layout
            .pane(pane)
            .and_then(|p| p.tabs.get(index))
            .cloned()
        else {
            return;
        };
        if let Some((workspace, resource)) = tab.document()
            && is_scratch_workspace(workspace)
        {
            if let Some(open) = self.editing.open.get(&(pane, workspace, resource)) {
                let editor = open.editor.clone();
                editor.update(cx, |editor, cx| editor.save_now(cx));
            }
            let elsewhere =
                self.is_open_elsewhere((workspace, resource), Some((pane, workspace, resource)));
            let non_empty = self
                .editing
                .scratch
                .get(resource)
                .is_some_and(|note| !note.is_empty());
            if !elsewhere && non_empty {
                self.confirm_close_scratch(pane, index, resource, window, cx);
                return;
            }
        }
        self.close_tab(pane, index, window, cx);
    }

    fn confirm_close_scratch(
        &mut self,
        pane: PaneId,
        index: usize,
        id: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        let can_save = self.workspace.is_some_and(|ws| self.can_edit_in(ws));
        window.open_dialog(
            cx,
            dialog_part(move |dialog, _, _| {
                let discard_this = this.clone();
                let save_this = this.clone();
                let mut footer = DialogFooter::new().child(
                    DialogClose::new().child(
                        Button::new("scratch-close-cancel")
                            .ghost()
                            .small()
                            .label(tr("common.cancel")),
                    ),
                );
                footer = footer.child(
                    DialogAction::new().child(
                        Button::new("scratch-close-discard")
                            .danger()
                            .small()
                            .label(tr("scratch.discard"))
                            .on_click(move |_, window, cx| {
                                discard_this
                                    .update(cx, |this, cx| {
                                        this.close_scratch_tab_by_id(pane, index, id, window, cx);
                                    })
                                    .ok();
                            }),
                    ),
                );
                if can_save {
                    footer = footer.child(
                        DialogAction::new().child(
                            Button::new("scratch-close-save")
                                .primary()
                                .small()
                                .label(tr("scratch.save_to_workspace"))
                                .on_click(move |_, window, cx| {
                                    save_this
                                        .update(cx, |this, cx| {
                                            this.save_scratch_to_workspace(id, window, cx);
                                        })
                                        .ok();
                                }),
                        ),
                    );
                }
                dialog
                    .title(tr("scratch.close_title"))
                    .child(Label::new(tr("scratch.close_body")))
                    .footer(footer)
            }),
        );
    }

    fn close_scratch_tab_by_id(
        &mut self,
        pane: PaneId,
        index: usize,
        id: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .editing
            .layout
            .pane(pane)
            .and_then(|p| p.tabs.get(index))
            .and_then(Tab::document)
            == Some((SCRATCH_WORKSPACE, id))
        {
            self.close_tab(pane, index, window, cx);
            return;
        }
        if let Some((found_pane, found_index, _)) = self
            .editing
            .layout
            .tabs()
            .into_iter()
            .find(|(_, _, tab)| tab.document() == Some((SCRATCH_WORKSPACE, id)))
        {
            self.close_tab(found_pane, found_index, window, cx);
        }
    }

    /// Saves the active document (or promotes the active temporary note to the
    /// current workspace).
    pub fn save_active_or_scratch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((workspace, resource)) =
            self.editing.layout.active_tab().and_then(Tab::document)
            && is_scratch_workspace(workspace)
        {
            self.save_scratch_to_workspace(resource, window, cx);
            return;
        }
        self.save_editor(cx);
    }

    /// Promotes the temporary note `id` into a real Markdown document in the
    /// active workspace (under the selected folder), replacing its scratch tab
    /// in place.
    pub fn save_scratch_to_workspace(
        &mut self,
        id: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace else {
            notify(window, tr("workbench.create_workspace_first"), cx);
            return;
        };
        if !self.can_edit_in(workspace) {
            notify(window, tr("workbench.read_only_workspace"), cx);
            return;
        }
        // Flush any pending keystrokes from open editors of this scratch note.
        let editors: Vec<_> = self
            .editing
            .open
            .iter()
            .filter(|(key, _)| key.1 == SCRATCH_WORKSPACE && key.2 == id)
            .map(|(_, open)| open.editor.clone())
            .collect();
        for editor in &editors {
            editor.update(cx, |editor, cx| editor.save_now(cx));
        }
        let (raw_title, body) = self
            .editing
            .scratch
            .get(id)
            .map(|note| (note.title.clone(), note.body.clone()))
            .or_else(|| {
                editors.first().map(|editor| {
                    let ed = editor.read(cx);
                    (
                        ed.title_input().read(cx).value().to_string(),
                        ed.body().read(cx).value().to_string(),
                    )
                })
            })
            .unwrap_or_default();
        let trimmed = raw_title.trim();
        let title = if !trimmed.is_empty() {
            trimmed.to_owned()
        } else {
            crate::shared::features::default_extract_title(&body)
        };
        let parent = self.folder;
        let reply = self.backend.create_document(
            workspace,
            title.clone(),
            KIND_MARKDOWN.to_owned(),
            parent,
        );
        settle_in(
            self,
            window,
            cx,
            reply,
            move |this, result, window, cx| match result {
                Ok(new_id) => {
                    let body_clone = body.clone();
                    let title_clone = title.clone();
                    let write = this.backend.set_text(workspace, new_id, body_clone);
                    settle_in(
                        this,
                        window,
                        cx,
                        write,
                        move |this, write_result, window, cx| {
                            if let Err(error) = write_result {
                                notify(window, error, cx);
                                return;
                            }
                            this.editing.scratch.remove(id);
                            this.persist_scratch_now(cx);
                            // Drop live scratch editors and replace every scratch
                            // tab showing `id` with the new workspace document.
                            this.editing
                                .open
                                .retain(|key, _| !(key.1 == SCRATCH_WORKSPACE && key.2 == id));
                            let locations: Vec<(PaneId, usize, Mode)> = this
                                .editing
                                .layout
                                .tabs()
                                .into_iter()
                                .filter(|(_, _, tab)| {
                                    tab.document() == Some((SCRATCH_WORKSPACE, id))
                                })
                                .map(|(pane, idx, tab)| (pane, idx, tab.mode))
                                .collect();
                            for (pane, idx, mode) in &locations {
                                let mut replacement =
                                    Tab::new(workspace, new_id, title_clone.clone());
                                replacement.mode = *mode;
                                this.editing.layout.replace_tab(*pane, *idx, replacement);
                                if let Some(tab) = this
                                    .editing
                                    .layout
                                    .pane(*pane)
                                    .and_then(|p| p.tabs.get(*idx))
                                    .cloned()
                                {
                                    this.ensure_tab(*pane, &tab, window, cx);
                                }
                            }
                            this.sync_editor(window, cx);
                            this.layout_changed(cx);
                            this.send_event("document.created", Some((workspace, new_id)), cx);
                            let docs_reply = this.backend.documents(workspace);
                            let shown_title = display_title(&title_clone);
                            settle_in(
                                this,
                                window,
                                cx,
                                docs_reply,
                                move |this, result, window, cx| {
                                    if this.workspace == Some(workspace)
                                        && let Ok(documents) = result
                                    {
                                        this.documents = documents;
                                    }
                                    notify(
                                        window,
                                        tr_with(
                                            "scratch.saved_to_workspace",
                                            &[("title", &shown_title)],
                                        ),
                                        cx,
                                    );
                                    cx.notify();
                                },
                            );
                        },
                    );
                }
                Err(error) => notify(window, error, cx),
            },
        );
    }
}
