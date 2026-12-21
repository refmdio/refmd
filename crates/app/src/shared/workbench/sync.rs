//! Backend event handling, workspace/document list refreshing, search, and workspace switching for [`Workbench`].

use std::collections::BTreeMap;

use gpui_kit::*;

use super::{
    Hooks, Place, Workbench, WorkbenchEvent, default_workspace, notify, workspace_display_name,
};
use crate::i18n::tr_with;
use crate::shared::backend::settle;
use crate::shared::model::{BackendEvent, ItemId, Status};

impl<B: Hooks> Workbench<B> {
    /// Handles what the backend reports.
    pub fn on_event(&mut self, event: BackendEvent, window: &mut Window, cx: &mut Context<Self>) {
        let doc_only_live = matches!(
            &event,
            BackendEvent::Changed {
                workspaces,
                documents,
                account: false,
            } if workspaces.is_empty()
                && !documents.is_empty()
                && documents.iter().all(|(ws, doc)| {
                    self.workspace == Some(*ws)
                        && self.documents.iter().any(|d| d.resource == *doc)
                })
        );
        // A fork is reported with a warning and workspace/account changes (forks.rs).
        if !doc_only_live
            && matches!(
                event,
                BackendEvent::Changed { .. } | BackendEvent::Warning(_)
            )
        {
            self.forks.update(cx, |banner, cx| banner.refresh(cx));
        }
        match event {
            BackendEvent::Status(status) => {
                if status == Status::Revoked {
                    cx.emit(WorkbenchEvent::SignedOut);
                } else if status == Status::SignedOut {
                    cx.emit(WorkbenchEvent::SignInAgain);
                }
                self.status = status;
                if self.status == Status::Online {
                    self.try_claim_pending_handle(window, cx);
                }
                cx.notify();
            }
            BackendEvent::Changed {
                ref documents,
                ref workspaces,
                account,
                ..
            } => {
                self.sync_revision = self.sync_revision.wrapping_add(1);
                if doc_only_live {
                    // Live remote typing: pull only the changed document body right
                    // away and coalesce sidebar/title/tab-list checks so the single-
                    // threaded engine worker isn't flooded per keystroke batch.
                    self.documents_changed(documents, false, window, cx);
                    self.schedule_list_refresh(window, cx);
                } else {
                    self.list_refresh = None;
                    self.refresh_lists(cx);
                    self.documents_changed(documents, true, window, cx);
                    self.close_tabs_of_lost_workspaces(workspaces, window, cx);
                    if account {
                        self.load_synced_settings(window, cx);
                    }
                }
                B::changed(self, &event, window, cx);
                cx.notify();
            }
            BackendEvent::Warning(message) => notify(window, message, cx),
            BackendEvent::Rejected(reason) => notify(
                window,
                tr_with("workbench.rejected", &[("reason", &reason)]),
                cx,
            ),
            BackendEvent::EnrollmentPrompts(prompts) => {
                self.enrollment_prompts(prompts, window, cx);
            }
            BackendEvent::InvitationAccepted { email, .. } => {
                notify(
                    window,
                    tr_with("members.invited_added", &[("email", &email)]),
                    cx,
                );
                self.refresh_lists(cx);
            }
        }
    }

    /// Coalesces sidebar and open-tab metadata checks after live document edits
    /// so remote renames or trash markers still settle without blocking typing.
    fn schedule_list_refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.list_refresh = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(500))
                .await;
            this.update_in(cx, |this, window, cx| {
                this.list_refresh = None;
                this.refresh_lists(cx);
                this.check_open_documents(window, cx);
            })
            .ok();
        }));
    }

    /// Reads the workspace and document lists again.
    pub fn refresh_lists(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.workspaces();
        settle(self, cx, reply, |this, result, cx| {
            let Ok(workspaces) = result else {
                return;
            };
            this.workspaces = workspaces;
            this.lists_loaded = true;
            // Without a workspace, say whether one is about to come.
            if this.workspaces.is_empty() {
                let reply = this.backend.waiting_invitations();
                settle(this, cx, reply, |this, result, cx| {
                    this.waiting_invitations = result.unwrap_or(0);
                    cx.notify();
                });
            }
            // A role or a device's scope may have changed what may be edited.
            this.sync_editability(cx);
            if let Some((_, weak)) = &this.enrollment_prompt
                && let Some(view) = weak.upgrade()
            {
                let workspaces = this.workspaces.clone();
                view.update(cx, |view, cx| view.set_workspaces(workspaces, cx));
            }
            let previous = this.workspace;
            let needs_default = previous
                .is_none_or(|selected| !this.workspaces.iter().any(|w| w.workspace == selected));
            let preferred = default_workspace(&this.workspaces);
            if needs_default || (!this.workspace_chosen && preferred != previous) {
                if previous.is_some() {
                    let save_previous = !needs_default;
                    this.transition_workspace(preferred, save_previous, cx);
                } else {
                    this.workspace = preferred;
                    if let Some(ws) = preferred
                        && this.editing.layout.is_empty()
                        && let Some(mut saved) = this.editing.workspace_layouts.get(&ws).cloned()
                    {
                        saved.retain_workspace(ws);
                        if !saved.is_empty() {
                            this.editing.layout = saved;
                            this.editing.pending_layout_sync = true;
                        }
                    }
                    this.apply_active_workspace_plugins(cx);
                }
            }
            // Load E2EE-synced shared plugins for all known workspaces so active
            // workspace switching and new-workspace recommendations stay fresh.
            let ws_ids: Vec<ItemId> = this.workspaces.iter().map(|w| w.workspace).collect();
            for ws_id in ws_ids {
                this.load_workspace_plugins(ws_id, cx);
            }
            match this.workspace {
                Some(workspace) => {
                    let reply = this.backend.documents(workspace);
                    settle(this, cx, reply, move |this, result, cx| {
                        if this.workspace == Some(workspace) {
                            this.documents = result.unwrap_or_default();
                            this.documents_loaded = true;
                            cx.notify();
                        }
                    });
                }
                None => {
                    this.documents.clear();
                    this.documents_loaded = true;
                }
            }
            this.update_results(cx);
            cx.notify();
        });
    }

    pub(super) fn update_results(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_owned();
        if query.is_empty() {
            self.results.clear();
            self.unindexed = 0;
            self.research = None;
            cx.notify();
            return;
        }
        let reply = self.backend.search(query);
        settle(self, cx, reply, |this, result, cx| {
            // While documents wait to be indexed, results may be incomplete;
            // the search runs again as indexing goes on.
            this.unindexed = this.backend.unindexed_documents();
            this.research = (this.unindexed > 0).then(|| {
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(1))
                        .await;
                    this.update(cx, |this, cx| this.update_results(cx)).ok();
                })
            });
            let names: BTreeMap<ItemId, SharedString> = this
                .workspaces
                .iter()
                .map(|workspace| {
                    (
                        workspace.workspace,
                        workspace_display_name(workspace, &this.workspaces),
                    )
                })
                .collect();
            this.results = result
                .unwrap_or_default()
                .into_iter()
                .map(|hit| {
                    let name = names.get(&hit.workspace).cloned().unwrap_or_default();
                    (hit, name)
                })
                .collect();
            cx.notify();
        });
    }

    /// Tears down open state from the previous workspace, optionally remembers
    /// its tab layout, and switches to `next` (restoring `next`'s remembered
    /// tab layout, or starting from a clean empty tab).
    pub(crate) fn transition_workspace(
        &mut self,
        next: Option<ItemId>,
        save_previous: bool,
        cx: &mut Context<Self>,
    ) {
        let previous = self.workspace;
        if previous == next {
            return;
        }
        self.switch_workspace_layout(previous, next, save_previous, cx);
        self.workspace = next;
        self.layout_changed(cx);
        self.documents.clear();
        self.documents_loaded = false;
        self.folder = None;
        self.place = Place::Nothing;
        self.link_preview = None;
        self.pending_open = None;
        self.pending_plugin_attach = None;
        self.pending_plugin_wikilink = None;
        self.nvim.config_editor = None;
        self.document_tree.update(cx, |tree, _| tree.cursor = None);
        self.shell.sharing = None;
        self.shell.share_open = false;
        self.shell.share_aside = false;
        self.panels.share = None;
        self.shell.details = None;
        self.shell.comments = None;
        self.shell.renaming = None;
        self.shell.drop = None;
        self.shell.mobile_sheet = crate::shared::shell::MobileSheet::None;
        self.clear_plugin_workspace_state(next);
        self.apply_active_workspace_plugins(cx);
        let own = self.own_views();
        if self.shell.left == crate::shared::shell::LeftView::Plugin
            && !self.shell.left_plugin.as_ref().is_some_and(|(p, v)| {
                own.iter()
                    .any(|item| item.left && item.plugin == *p && item.id == *v)
            })
        {
            self.shell.left = crate::shared::shell::LeftView::Files;
            self.shell.left_plugin = None;
        }
        if self.shell.right == crate::shared::shell::RightView::Plugin
            && !self.shell.right_plugin.as_ref().is_some_and(|(p, v)| {
                own.iter()
                    .any(|item| item.sidebar && item.plugin == *p && item.id == *v)
            })
        {
            self.shell.right = crate::shared::shell::RightView::Outline;
            self.shell.right_plugin = None;
        }
        cx.notify();
    }

    pub fn select_workspace(&mut self, workspace: ItemId, cx: &mut Context<Self>) {
        self.workspace_chosen = true;
        if self.workspace != Some(workspace) {
            self.transition_workspace(Some(workspace), true, cx);
        }
        self.refresh_lists(cx);
    }

    /// Switches to `workspace` and immediately materializes its remembered tab
    /// layout, window title, and keyboard focus.
    pub fn select_workspace_in(
        &mut self,
        workspace: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let switched = self.workspace != Some(workspace);
        self.select_workspace(workspace, cx);
        if switched {
            self.materialize_workspace_layout(window, cx);
            self.focus_active(window, cx);
        }
    }

    pub fn save_editor(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = &self.editor {
            editor.update(cx, |editor, cx| editor.save_now(cx));
        }
    }
}
