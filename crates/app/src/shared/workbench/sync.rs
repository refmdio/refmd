//! Backend event handling, workspace/document list refreshing, search, and workspace switching for [`Workbench`].

use std::collections::BTreeMap;

use gpui_kit::*;

use super::{
    Hooks, Place, Workbench, WorkbenchEvent, default_workspace, notifications, notify,
    workspace_display_name,
};
use crate::i18n::{tr, tr_with};
use crate::shared::backend::{settle, settle_in};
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
                if self.status == Status::Connecting {
                    self.sync_caught_up = false;
                } else if self.status == Status::Online {
                    self.try_claim_pending_handle(window, cx);
                    if !self.is_guest() {
                        self.refresh_invitations(cx);
                    }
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
                    if !self.is_guest() && (account || !workspaces.is_empty()) {
                        self.refresh_notifications(cx);
                    }
                    if account {
                        self.load_synced_settings(window, cx);
                        if !self.is_guest() {
                            self.refresh_invitations(cx);
                        }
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
            BackendEvent::CaughtUp => {
                self.sync_caught_up = true;
                if self.workspaces.is_empty() {
                    self.refresh_lists(cx);
                }
                cx.notify();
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

    /// Starts loading `workspace`'s document list immediately and tracks its
    /// generation so concurrent layout materialization and workspace-list
    /// refreshes can share the single in-flight fetch without duplicate RPCs.
    pub(crate) fn load_workspace_documents(
        &mut self,
        workspace: ItemId,
        cx: &mut Context<Self>,
    ) -> u64 {
        self.documents_load_gen = self.documents_load_gen.wrapping_add(1);
        let load_gen = self.documents_load_gen;
        self.documents_load_in_flight = Some((workspace, load_gen));
        let reply = self.backend.documents(workspace);
        settle(self, cx, reply, move |this, result, cx| {
            if this.documents_load_in_flight == Some((workspace, load_gen)) {
                this.documents_load_in_flight = None;
            }
            if this.workspace == Some(workspace) && this.documents_load_gen == load_gen {
                let Ok(documents) = result else {
                    cx.notify();
                    return;
                };
                this.set_documents(documents);
                this.documents_loaded = true;
                let rendered_views: Vec<_> = this
                    .editing
                    .open
                    .iter()
                    .filter(|(key, _)| key.1 == workspace)
                    .filter_map(|(_, open)| open.rendered.clone())
                    .collect();
                for rendered in rendered_views {
                    rendered.read(cx).set_workspace_docs(&this.documents);
                }
                let has_pending_item = this
                    .pending_item_open
                    .is_some_and(|(ws, _, _)| ws == workspace);
                if this.pending_open_docs_check || has_pending_item {
                    let entity = cx.entity();
                    let handle = this.window_handle;
                    #[cfg(feature = "perf-harness")]
                    let guard = crate::perf::track::begin_async();
                    cx.spawn(async move |_, cx| {
                        #[cfg(feature = "perf-harness")]
                        let _guard = guard;
                        let _ = handle.update(cx, |_, window, cx| {
                            entity.update(cx, |this, cx| {
                                this.flush_pending_open_docs_check(window, cx);
                                this.flush_pending_item_open(window, cx);
                            });
                        });
                    })
                    .detach();
                }
                cx.notify();
            }
        });
        load_gen
    }

    /// Reads the account's notifications, updates the unread count, and
    /// delivers platform notifications for newly arrived unread items even
    /// while the notifications dialog is closed.
    pub(crate) fn refresh_notifications(&mut self, cx: &mut Context<Self>) {
        if self.is_guest() {
            return;
        }
        let reply = self.backend.notifications();
        settle(self, cx, reply, |this, result, cx| {
            let Ok(items) = result else {
                return;
            };
            if this.notifications_initialized {
                for item in &items {
                    if !item.read && this.seen_notification_ids.insert(item.id.clone()) {
                        let body = notifications::describe_notification(item);
                        this.backend.send_platform_notification("RefMD", &body);
                    }
                }
            } else {
                for item in &items {
                    this.seen_notification_ids.insert(item.id.clone());
                }
                this.notifications_initialized = true;
            }
            let next_unread = items.iter().filter(|item| !item.read).count();
            let changed = this.unread_notification_count != next_unread;
            this.unread_notification_count = next_unread;
            if let Some(panel) = this
                .notifications_panel
                .as_ref()
                .and_then(WeakEntity::upgrade)
            {
                panel.update(cx, |panel, cx| panel.refresh(cx));
            }
            if changed {
                cx.notify();
            }
        });
    }

    /// Reads pending incoming workspace invitations (Stage-1 federated + email
    /// invitations + channel waiting count), delivers platform notifications
    /// when new invitations arrive in real time, and refreshes any open
    /// notifications dialog.
    pub(crate) fn refresh_invitations(&mut self, cx: &mut Context<Self>) {
        if self.is_guest() {
            return;
        }
        let was_connected = self.backend.connected();
        let waiting = self.backend.waiting_invitations();
        let federated = self.backend.federated_invites();
        let received = self.backend.received_invitations();
        let combined = Box::pin(async move {
            let (w, f, r) = futures::future::join3(waiting, federated, received).await;
            Ok((w.unwrap_or(0), f.unwrap_or_default(), r.unwrap_or_default()))
        });
        settle(self, cx, combined, move |this, result, cx| {
            let Ok((waiting_count, federated_invites, received_invitations)) = result else {
                return;
            };
            let mut notified_email_item = false;
            if was_connected {
                if this.online_invitations_initialized {
                    for inv in &federated_invites {
                        if this.seen_invitation_keys.insert(format!("fed:{}", inv.id)) {
                            let body =
                                notifications::describe_federated_invite(inv, &this.workspaces);
                            this.backend.send_platform_notification("RefMD", &body);
                        }
                    }
                    for inv in &received_invitations {
                        if this
                            .seen_invitation_keys
                            .insert(format!("email:{}", inv.id))
                        {
                            let body =
                                notifications::describe_received_invitation(inv, &this.workspaces);
                            this.backend.send_platform_notification("RefMD", &body);
                            notified_email_item = true;
                        }
                    }
                } else {
                    for inv in &federated_invites {
                        this.seen_invitation_keys.insert(format!("fed:{}", inv.id));
                    }
                    for inv in &received_invitations {
                        this.seen_invitation_keys
                            .insert(format!("email:{}", inv.id));
                    }
                    this.online_invitations_initialized = true;
                }
            }
            if this.waiting_invitations_initialized {
                if waiting_count > this.seen_waiting_invitations
                    && received_invitations.is_empty()
                    && !notified_email_item
                {
                    let delta = (waiting_count - this.seen_waiting_invitations) as usize;
                    let body = crate::i18n::count("notifications.invitations_waiting", delta);
                    this.backend.send_platform_notification("RefMD", &body);
                }
            } else {
                this.waiting_invitations_initialized = true;
            }
            this.seen_waiting_invitations = waiting_count;
            let changed = this.waiting_invitations != waiting_count
                || this.federated_invites != federated_invites
                || this.received_invitations != received_invitations;
            this.waiting_invitations = waiting_count;
            if was_connected || !federated_invites.is_empty() {
                this.federated_invites = federated_invites;
            }
            if was_connected || !received_invitations.is_empty() {
                this.received_invitations = received_invitations;
            }
            if let Some(panel) = this
                .notifications_panel
                .as_ref()
                .and_then(WeakEntity::upgrade)
            {
                panel.update(cx, |panel, cx| panel.refresh(cx));
            }
            if changed {
                cx.notify();
            }
        });
    }

    /// Accepts a pending Stage-1 federated workspace invitation from the
    /// sidebar, workspace switcher, or empty screen.
    pub fn accept_federated_invitation(
        &mut self,
        id: String,
        invite: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.invitation_busy.is_some() || !self.backend.connected() {
            return;
        }
        self.invitation_busy = Some(id.clone());
        cx.notify();
        let reply = self.backend.accept_federated_invite(id.clone(), invite);
        settle_in(self, window, cx, reply, move |this, result, window, cx| {
            this.invitation_busy = None;
            match result {
                Ok(workspace) => {
                    this.federated_invites.retain(|inv| inv.id != id);
                    notify(window, tr("invitations.accepted"), cx);
                    if let Some(account) = &this.panels.account {
                        account.update(cx, |panel, _| panel.mark_needs_refresh());
                    }
                    this.pending_accepted_workspace = Some(workspace);
                    if this.workspaces.iter().any(|w| w.workspace == workspace) {
                        this.pending_accepted_workspace = None;
                        this.select_workspace_in(workspace, window, cx);
                    }
                    this.refresh_invitations(cx);
                    this.refresh_lists(cx);
                }
                Err(error) => {
                    notify(window, error, cx);
                    cx.notify();
                }
            }
        });
    }

    /// Declines a pending Stage-1 federated workspace invitation.
    pub fn decline_federated_invitation(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.invitation_busy.is_some() || !self.backend.connected() {
            return;
        }
        self.invitation_busy = Some(id.clone());
        cx.notify();
        let reply = self.backend.decline_federated_invite(id.clone());
        settle_in(self, window, cx, reply, move |this, result, window, cx| {
            this.invitation_busy = None;
            match result {
                Ok(()) => {
                    this.federated_invites.retain(|inv| inv.id != id);
                    notify(window, tr("invitations.declined"), cx);
                    if let Some(account) = &this.panels.account {
                        account.update(cx, |panel, _| panel.mark_needs_refresh());
                    }
                    this.refresh_invitations(cx);
                    cx.notify();
                }
                Err(error) => {
                    notify(window, error, cx);
                    cx.notify();
                }
            }
        });
    }

    /// Declines a pending email workspace invitation received by this account.
    pub fn decline_received_invitation(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.invitation_busy.is_some() || !self.backend.connected() {
            return;
        }
        self.invitation_busy = Some(id.clone());
        cx.notify();
        let reply = self.backend.decline_invitation(id.clone());
        settle_in(self, window, cx, reply, move |this, result, window, cx| {
            this.invitation_busy = None;
            match result {
                Ok(()) => {
                    this.received_invitations.retain(|inv| inv.id != id);
                    this.waiting_invitations = this.waiting_invitations.saturating_sub(1);
                    notify(window, tr("invitations.declined"), cx);
                    if let Some(account) = &this.panels.account {
                        account.update(cx, |panel, _| panel.mark_needs_refresh());
                    }
                    this.refresh_invitations(cx);
                    cx.notify();
                }
                Err(error) => {
                    notify(window, error, cx);
                    cx.notify();
                }
            }
        });
    }

    /// Reads the workspace and document lists again.
    pub fn refresh_lists(&mut self, cx: &mut Context<Self>) {
        self.refresh_lists_inner(None, true, cx);
    }

    fn refresh_lists_inner(
        &mut self,
        prefetched_docs: Option<(ItemId, u64)>,
        reload_known_plugins: bool,
        cx: &mut Context<Self>,
    ) {
        let reply = self.backend.workspaces();
        settle(self, cx, reply, move |this, result, cx| {
            let Ok(workspaces) = result else {
                return;
            };
            this.workspaces = workspaces;
            this.lists_loaded = true;
            // Without a workspace, check whether invitations wait for this account.
            if this.workspaces.is_empty() && !this.is_guest() {
                this.refresh_invitations(cx);
            }
            let accepted_workspace = this
                .pending_accepted_workspace
                .filter(|ws| this.workspaces.iter().any(|w| w.workspace == *ws));
            if accepted_workspace.is_some() {
                this.pending_accepted_workspace = None;
                this.workspace_chosen = true;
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
            let route_workspace = previous
                .is_none()
                .then(|| {
                    this.pending_route
                        .as_ref()
                        .and_then(super::AppRoute::workspace)
                        .filter(|ws| this.workspaces.iter().any(|w| w.workspace == *ws))
                })
                .flatten();
            let needs_default = accepted_workspace.is_some()
                || previous.is_none_or(|selected| {
                    !this.workspaces.iter().any(|w| w.workspace == selected)
                });
            let preferred = accepted_workspace
                .or(route_workspace)
                .or_else(|| default_workspace(&this.workspaces));
            if route_workspace.is_some() {
                this.workspace_chosen = true;
            }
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
            // Load E2EE-synced shared plugins for known workspaces (skipping
            // already-cached workspaces during a local workspace switch).
            let ws_ids: Vec<ItemId> = this.workspaces.iter().map(|w| w.workspace).collect();
            for ws_id in ws_ids {
                if reload_known_plugins || !this.workspace_plugins.contains_key(&ws_id) {
                    this.load_workspace_plugins(ws_id, cx);
                }
            }
            match this.workspace {
                Some(workspace) => {
                    let already_covered = if let Some((prefetched_ws, load_gen)) = prefetched_docs
                        && this.workspace == previous
                    {
                        prefetched_ws != workspace
                            || (this.documents_load_gen >= load_gen
                                && (this
                                    .documents_load_in_flight
                                    .is_some_and(|(ws, _)| ws == workspace)
                                    || this.documents_loaded))
                    } else {
                        false
                    };
                    if !already_covered {
                        this.load_workspace_documents(workspace, cx);
                    }
                }
                None => {
                    this.clear_documents();
                    this.documents_loaded = true;
                }
            }
            this.update_results(cx);
            cx.notify();
        });
    }

    pub(crate) fn update_results(&mut self, cx: &mut Context<Self>) {
        self.search_gen = self.search_gen.wrapping_add(1);
        let search_gen = self.search_gen;
        let had_research = self.research.take().is_some();
        let raw_query = self.search.read(cx).value();
        let query = raw_query.trim().to_owned();
        if query.is_empty() {
            if !self.results.is_empty() || self.unindexed != 0 || had_research {
                self.results.clear();
                self.results_gen = self.results_gen.wrapping_add(1);
                self.unindexed = 0;
                *self.shell.search_rows_cache.borrow_mut() = None;
                self.shell.search_list.reset(0);
                cx.notify();
            }
            return;
        }
        let expected_query = query.clone();
        let reply = self.backend.search(query);
        settle(self, cx, reply, move |this, result, cx| {
            let current_raw = this.search.read(cx).value();
            if this.search_gen != search_gen || current_raw.trim() != expected_query {
                return;
            }
            // While documents wait to be indexed, results may be incomplete;
            // the search runs again as indexing goes on.
            let prev_unindexed = this.unindexed;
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
            let new_results: Vec<(crate::shared::model::SearchItem, SharedString)> = result
                .unwrap_or_default()
                .into_iter()
                .map(|hit| {
                    let name = names.get(&hit.workspace).cloned().unwrap_or_default();
                    (hit, name)
                })
                .collect();
            if this.results != new_results {
                this.results = new_results;
                this.results_gen = this.results_gen.wrapping_add(1);
                let _ = this.ensure_search_rows(&current_raw, this.shell.narrow);
                cx.notify();
            } else if this.unindexed != prev_unindexed {
                cx.notify();
            }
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
        self.clear_documents();
        self.documents_loaded = false;
        self.documents_load_in_flight = None;
        self.pending_open_docs_check = false;
        self.folder = None;
        self.place = Place::Nothing;
        self.link_preview = None;
        self.pending_open = None;
        self.pending_item_open = None;
        self.pending_plugin_attach = None;
        self.pending_plugin_wikilink = None;
        self.nvim.config_editor = None;
        self.document_tree.update(cx, |tree, _| tree.cursor = None);
        self.shell.sharing = None;
        self.shell.share_open = false;
        self.shell.share_aside = false;
        self.share_dialog_view = None;
        self.panels.share = None;
        self.shell.details = None;
        self.shell.details_body = None;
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
        let load_gen = self.load_workspace_documents(workspace, cx);
        self.refresh_lists_inner(Some((workspace, load_gen)), false, cx);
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
