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
                if self.status == Status::Online {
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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::rc::Rc;

    use futures::channel::oneshot;
    use gpui_kit::{
        AppContext as _, Bounds, TestAppContext, WindowBounds, WindowOptions, px, size,
    };

    use super::{Hooks, Workbench};
    use crate::shared::{DocumentItem, ItemId, SearchItem, WorkspaceItem};

    const WS_A: ItemId = ItemId([0xA1; 16]);
    const WS_B: ItemId = ItemId([0xB2; 16]);

    fn ws_item(id: ItemId, name: &str, personal: bool) -> WorkspaceItem {
        WorkspaceItem {
            workspace: id,
            name: Some(name.into()),
            pending: false,
            can_edit: true,
            personal,
            permissions: refmd_model::Permission::bits_of(&refmd_model::Permission::ALL),
            owned_by_other: false,
            owner_name: None,
        }
    }

    fn doc_item(id: u8, title: &str) -> DocumentItem {
        DocumentItem {
            resource: ItemId([id; 16]),
            title: title.to_owned(),
            kind: refmd_model::KIND_MARKDOWN.to_owned(),
            parent: None,
            trashed: None,
        }
    }

    type PendingDocs = Rc<RefCell<VecDeque<(ItemId, oneshot::Sender<Vec<DocumentItem>>)>>>;
    type PendingSettings =
        Rc<RefCell<std::collections::BTreeMap<String, VecDeque<oneshot::Sender<Option<String>>>>>>;

    struct ControlledBackend {
        inner: Rc<crate::testing::TestBackend>,
        workspaces_list: Vec<WorkspaceItem>,
        hold_requests: Rc<Cell<bool>>,
        doc_calls: Rc<RefCell<Vec<ItemId>>>,
        pending_workspaces: Rc<RefCell<VecDeque<oneshot::Sender<Vec<WorkspaceItem>>>>>,
        pending_docs: PendingDocs,
    }

    impl ControlledBackend {
        fn new() -> Rc<Self> {
            let inner = crate::testing::TestBackend::new();
            inner.set_label("controlled.example");
            let hold_requests = Rc::new(Cell::new(false));
            let workspaces_list = vec![ws_item(WS_A, "Alpha", true), ws_item(WS_B, "Beta", false)];
            let doc_calls = Rc::new(RefCell::new(Vec::new()));
            let pending_workspaces = Rc::new(RefCell::new(VecDeque::new()));
            let pending_docs = Rc::new(RefCell::new(VecDeque::new()));

            let hold_ws = hold_requests.clone();
            let ws_list = workspaces_list.clone();
            let pend_ws = pending_workspaces.clone();
            inner.on_workspaces(move || {
                if !hold_ws.get() {
                    return Box::pin(futures::future::ready(Ok(ws_list.clone())));
                }
                let (tx, rx) = oneshot::channel();
                pend_ws.borrow_mut().push_back(tx);
                Box::pin(async move { rx.await.map_err(|_| "dropped".to_owned()) })
            });

            let hold_d = hold_requests.clone();
            let calls_d = doc_calls.clone();
            let pend_d = pending_docs.clone();
            inner.on_documents(move |workspace| {
                calls_d.borrow_mut().push(workspace);
                if !hold_d.get() {
                    let initial = if workspace == WS_A {
                        vec![doc_item(1, "Boot Alpha")]
                    } else {
                        vec![doc_item(2, "Boot Beta")]
                    };
                    return Box::pin(futures::future::ready(Ok(initial)));
                }
                let (tx, rx) = oneshot::channel();
                pend_d.borrow_mut().push_back((workspace, tx));
                Box::pin(async move { rx.await.map_err(|_| "dropped".to_owned()) })
            });

            Rc::new(Self {
                inner,
                workspaces_list,
                hold_requests,
                doc_calls,
                pending_workspaces,
                pending_docs,
            })
        }
    }

    crate::testing::delegate_backend!(ControlledBackend, inner);

    impl crate::shared::manage::Manage for ControlledBackend {}
    impl crate::shared::comments::Comments for ControlledBackend {}

    impl Hooks for ControlledBackend {
        type Extra = ();

        fn extra(_: &mut gpui_kit::Window, _: &mut gpui_kit::Context<Workbench<Self>>) {}

        fn sharing_view(
            workbench: &mut Workbench<Self>,
            document: (ItemId, ItemId),
            cx: &mut gpui_kit::Context<Workbench<Self>>,
        ) -> Option<gpui_kit::AnyView> {
            Some(workbench.sharing_entity(document, cx).into())
        }
    }

    #[gpui_kit::test]
    fn rapid_workspace_bounce_ignores_stale_reply_and_avoids_duplicate_fetches(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            crate::bind_keys(cx);
        });
        let backend = ControlledBackend::new();
        let (_handle, workbench) = crate::shared::open_test_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Default::default(),
                    size(px(1200.), px(800.)),
                ))),
                ..Default::default()
            },
            cx,
            {
                let backend = backend.clone();
                move |window, cx| cx.new(|cx| Workbench::new(backend, window, cx))
            },
        )
        .expect("open test window");
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| workbench.read(cx).selected_workspace()),
            Some(WS_A)
        );

        // Hold async RPCs so we can interleave rapid B -> A -> B -> A bounces.
        backend.doc_calls.borrow_mut().clear();
        backend.hold_requests.set(true);

        cx.update(|cx| {
            workbench.update(cx, |wb, cx| {
                wb.select_workspace(WS_B, cx);
                wb.select_workspace(WS_A, cx);
                wb.select_workspace(WS_B, cx);
                wb.select_workspace(WS_A, cx);
            });
        });
        cx.run_until_parked();

        // Exactly one `documents()` call per `select_workspace` invocation.
        assert_eq!(
            *backend.doc_calls.borrow(),
            vec![WS_B, WS_A, WS_B, WS_A],
            "each select_workspace must fire exactly one parallel documents() RPC"
        );
        assert_eq!(backend.pending_workspaces.borrow().len(), 4);
        assert_eq!(backend.pending_docs.borrow().len(), 4);

        // Settle all 4 overlapping `workspaces()` replies BEFORE any `documents()`
        // reply finishes; NONE of them may trigger cascading duplicate `documents()` RPCs!
        let ws_list = backend.workspaces_list.clone();
        while let Some(tx) = backend.pending_workspaces.borrow_mut().pop_front() {
            let _ = tx.send(ws_list.clone());
        }
        cx.run_until_parked();
        assert_eq!(
            *backend.doc_calls.borrow(),
            vec![WS_B, WS_A, WS_B, WS_A],
            "overlapping workspaces() completions must not trigger duplicate documents() RPCs"
        );

        // Pop the 4 in-flight `documents()` senders: (WS_B #1), (WS_A #1 stale),
        // (WS_B #2), (WS_A #2 latest).
        let (ws1, tx_b1) = backend.pending_docs.borrow_mut().pop_front().unwrap();
        let (ws2, tx_a_stale) = backend.pending_docs.borrow_mut().pop_front().unwrap();
        let (ws3, tx_b2) = backend.pending_docs.borrow_mut().pop_front().unwrap();
        let (ws4, tx_a_latest) = backend.pending_docs.borrow_mut().pop_front().unwrap();
        assert_eq!((ws1, ws2, ws3, ws4), (WS_B, WS_A, WS_B, WS_A));

        // Deliver the STALE WS_A reply and both WS_B replies out-of-order first.
        let _ = tx_a_stale.send(vec![doc_item(10, "Stale Alpha Gen 2")]);
        let _ = tx_b1.send(vec![doc_item(20, "Stale Beta Gen 1")]);
        let _ = tx_b2.send(vec![doc_item(21, "Stale Beta Gen 3")]);
        cx.run_until_parked();

        assert!(
            !cx.read(|cx| workbench.read(cx).documents_loaded),
            "stale generation reply for WS_A must not prematurely mark documents_loaded"
        );
        assert!(
            cx.read(|cx| workbench.read(cx).documents().is_empty()),
            "stale generation reply for WS_A must not overwrite active documents"
        );

        // Now deliver the latest WS_A generation reply.
        let _ = tx_a_latest.send(vec![doc_item(99, "Fresh Alpha Gen 4")]);
        cx.run_until_parked();

        assert!(cx.read(|cx| workbench.read(cx).documents_loaded));
        let titles: Vec<String> = cx.read(|cx| {
            workbench
                .read(cx)
                .documents()
                .iter()
                .map(|d| d.title.clone())
                .collect()
        });
        assert_eq!(titles, vec!["Fresh Alpha Gen 4".to_owned()]);
        assert_eq!(
            *backend.doc_calls.borrow(),
            vec![WS_B, WS_A, WS_B, WS_A],
            "total documents() RPC count must remain 4 with zero extra fetches"
        );

        // Also verify reverse completion order (`documents(WS_B)` settles BEFORE `workspaces()`):
        backend.doc_calls.borrow_mut().clear();
        cx.update(|cx| workbench.update(cx, |wb, cx| wb.select_workspace(WS_B, cx)));
        cx.run_until_parked();
        let (ws_b, tx_b_docs) = backend.pending_docs.borrow_mut().pop_front().unwrap();
        assert_eq!(ws_b, WS_B);
        let _ = tx_b_docs.send(vec![doc_item(77, "Fast Beta")]);
        cx.run_until_parked();
        let tx_b_ws = backend.pending_workspaces.borrow_mut().pop_front().unwrap();
        let _ = tx_b_ws.send(ws_list);
        cx.run_until_parked();
        assert_eq!(
            *backend.doc_calls.borrow(),
            vec![WS_B],
            "workspaces() settling after documents() must not fire a second documents() RPC"
        );
    }

    struct SidebarPerfBackend {
        inner: Rc<crate::testing::TestBackend>,
        documents_list: Rc<RefCell<Vec<DocumentItem>>>,
        texts: Rc<RefCell<std::collections::BTreeMap<ItemId, String>>>,
        search_hits: Rc<RefCell<Vec<SearchItem>>>,
        search_calls: Rc<Cell<usize>>,
        settings: Rc<RefCell<std::collections::BTreeMap<String, String>>>,
        setting_writes: Rc<RefCell<Vec<(String, String)>>>,
        hold_layout_setting: Rc<Cell<bool>>,
        pending_layout_setting: Rc<RefCell<Option<oneshot::Sender<Option<String>>>>>,
        fail_set_setting: Rc<Cell<bool>>,
    }

    impl SidebarPerfBackend {
        fn new() -> Rc<Self> {
            let inner = crate::testing::TestBackend::new();
            inner.set_label("sidebar-perf.example");
            inner.add_workspace(ws_item(WS_A, "Alpha", true));
            let documents_list = Rc::new(RefCell::new(Vec::new()));
            let texts = Rc::new(RefCell::new(std::collections::BTreeMap::new()));
            let search_hits = Rc::new(RefCell::new(Vec::<SearchItem>::new()));
            let search_calls = Rc::new(Cell::new(0));
            let settings = Rc::new(RefCell::new(std::collections::BTreeMap::new()));
            let setting_writes = Rc::new(RefCell::new(Vec::new()));
            let hold_layout_setting = Rc::new(Cell::new(false));
            let pending_layout_setting = Rc::new(RefCell::new(None));
            let fail_set_setting = Rc::new(Cell::new(false));

            let docs = documents_list.clone();
            inner
                .on_documents(move |_| Box::pin(futures::future::ready(Ok(docs.borrow().clone()))));

            let t = texts.clone();
            inner.on_document_text(move |_, resource| {
                Box::pin(futures::future::ready(Ok(t
                    .borrow()
                    .get(&resource)
                    .cloned()
                    .unwrap_or_default())))
            });

            let calls = search_calls.clone();
            let hits_ref = search_hits.clone();
            inner.on_search(move |query| {
                calls.set(calls.get() + 1);
                let q = query.to_lowercase();
                let hits: Vec<SearchItem> = hits_ref
                    .borrow()
                    .iter()
                    .filter(|hit| {
                        hit.title.to_lowercase().contains(&q)
                            || hit
                                .snippet
                                .as_ref()
                                .is_some_and(|s| s.to_lowercase().contains(&q))
                    })
                    .cloned()
                    .collect();
                Box::pin(futures::future::ready(Ok(hits)))
            });

            let hold = hold_layout_setting.clone();
            let pend = pending_layout_setting.clone();
            let s_get = settings.clone();
            inner.on_setting(move |name| {
                if name == crate::shared::layout::SETTING && hold.get() {
                    let (tx, rx) = oneshot::channel();
                    *pend.borrow_mut() = Some(tx);
                    return Box::pin(async move { rx.await.map_err(|_| "dropped".to_owned()) });
                }
                Box::pin(futures::future::ready(Ok(s_get
                    .borrow()
                    .get(name)
                    .cloned())))
            });

            let fail = fail_set_setting.clone();
            let s_set = settings.clone();
            let writes = setting_writes.clone();
            inner.on_set_setting(move |name, value| {
                if fail.get()
                    && (name == crate::shared::layout::SETTING
                        || name == crate::shared::layout::WORKSPACE_LAYOUTS_SETTING)
                {
                    return Box::pin(futures::future::ready(Err("disk write failed".to_owned())));
                }
                s_set.borrow_mut().insert(name.to_owned(), value.clone());
                writes.borrow_mut().push((name.to_owned(), value));
                Box::pin(futures::future::ready(Ok(())))
            });

            Rc::new(Self {
                inner,
                documents_list,
                texts,
                search_hits,
                search_calls,
                settings,
                setting_writes,
                hold_layout_setting,
                pending_layout_setting,
                fail_set_setting,
            })
        }
    }

    crate::testing::delegate_backend!(SidebarPerfBackend, inner);

    impl crate::shared::manage::Manage for SidebarPerfBackend {}
    impl crate::shared::comments::Comments for SidebarPerfBackend {}
    impl Hooks for SidebarPerfBackend {
        type Extra = ();
        fn extra(_: &mut gpui_kit::Window, _: &mut gpui_kit::Context<Workbench<Self>>) {}
    }

    #[gpui_kit::test]
    fn virtualized_search_renders_visible_200_results_opens_hit_and_cancels_stale_research(
        cx: &mut TestAppContext,
    ) {
        use gpui_kit::test::TestWindowExt as _;

        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            crate::bind_keys(cx);
        });
        let backend = SidebarPerfBackend::new();
        {
            let mut docs = backend.documents_list.borrow_mut();
            let mut texts = backend.texts.borrow_mut();
            let mut hits = backend.search_hits.borrow_mut();
            for i in 0..200u16 {
                let mut bytes = [0u8; 16];
                bytes[0..2].copy_from_slice(&(i + 1).to_be_bytes());
                let id = ItemId(bytes);
                let title = if i == 2 {
                    "Note Special Target 002".to_owned()
                } else {
                    format!("Note Result {i:03}")
                };
                docs.push(DocumentItem {
                    resource: id,
                    title: title.clone(),
                    kind: refmd_model::KIND_MARKDOWN.to_owned(),
                    parent: None,
                    trashed: None,
                });
                texts.insert(id, format!("# {title}\n\nBody content for {i}"));
                hits.push(SearchItem {
                    workspace: WS_A,
                    resource: id,
                    title,
                    snippet: (i % 2 == 0).then(|| format!("Matched snippet line for {i}")),
                    line: (i % 2 == 0).then_some(3),
                });
            }
        }
        backend.inner.unindexed.set(4);

        let (handle, workbench) = crate::shared::open_test_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Default::default(),
                    size(px(1200.), px(720.)),
                ))),
                ..Default::default()
            },
            cx,
            {
                let backend = backend.clone();
                move |window, cx| cx.new(|cx| Workbench::new(backend, window, cx))
            },
        )
        .expect("open test window");
        cx.run_until_parked();

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("view-search", cx);
            window.render_frame(cx);
            workbench.update(cx, |wb, cx| {
                wb.search
                    .update(cx, |inp, cx| inp.set_value("Note", window, cx));
                wb.update_results(cx);
            });
        })
        .unwrap();
        cx.run_until_parked();

        // 200 results loaded, top rows are rendered, far off-screen row 199 is virtualized out.
        assert_eq!(cx.read(|cx| workbench.read(cx).results.len()), 200);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find(("search-result", 0usize)).visible());
            assert!(window.find(("search-result", 2usize)).visible());
            assert!(
                window.try_find(("search-result", 199usize)).is_none(),
                "off-screen search hit 199 must not be mounted before scrolling"
            );
        })
        .unwrap();

        // Scroll down to row 50, then let the 1s `research` timer fire while results
        // are unchanged (`unindexed` drops from 4 -> 2): `search_list` scroll offset
        // MUST NOT reset back to 0!
        cx.update_window(handle, |_, window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.shell.search_list.scroll_to(gpui_kit::ListOffset {
                    item_ix: 50,
                    offset_in_item: px(0.),
                });
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.find(("search-result", 50usize)).visible());
            assert!(window.try_find(("search-result", 0usize)).is_none());
        })
        .unwrap();
        assert_eq!(
            cx.read(|cx| {
                workbench
                    .read(cx)
                    .shell
                    .search_list
                    .logical_scroll_top()
                    .item_ix
            }),
            50
        );
        let calls_before_poll = backend.search_calls.get();
        backend.inner.unindexed.set(2);
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(1200));
        cx.run_until_parked();
        assert!(
            backend.search_calls.get() > calls_before_poll,
            "1s research timer must poll search while unindexed > 0"
        );
        assert_eq!(cx.read(|cx| workbench.read(cx).unindexed), 2);
        assert_eq!(
            cx.read(|cx| {
                workbench
                    .read(cx)
                    .shell
                    .search_list
                    .logical_scroll_top()
                    .item_ix
            }),
            50,
            "unchanged research poll must preserve search_list scroll offset without resetting"
        );

        // Narrowing query updates cached rows and ListState item count cleanly.
        cx.update_window(handle, |_, window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.search
                    .update(cx, |inp, cx| inp.set_value("Special Target", window, cx));
                wb.update_results(cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| workbench.read(cx).results.len()), 1);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find(("search-result", 0usize)).visible());
            assert!(window.try_find(("search-result", 1usize)).is_none());
        })
        .unwrap();

        // Clearing the query cancels the 1s `research` background timer so no extra search runs.
        let calls_before_clear = backend.search_calls.get();
        cx.update_window(handle, |_, window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.search
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                wb.update_results(cx);
            });
        })
        .unwrap();
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(3));
        cx.run_until_parked();
        assert_eq!(
            backend.search_calls.get(),
            calls_before_clear,
            "clearing search query must cancel pending 1s research timer"
        );

        // Search 200 hits again (with unindexed > 0) and click hit #2 to open its document;
        // `open_hit` must call `update_results` so `unindexed`, `research`, and `search_list` reset cleanly.
        backend.inner.unindexed.set(3);
        cx.update_window(handle, |_, window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.search
                    .update(cx, |inp, cx| inp.set_value("Note", window, cx));
                wb.update_results(cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click(("search-result", 2usize), cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();

        assert_eq!(cx.read(|cx| workbench.read(cx).unindexed), 0);
        assert_eq!(
            cx.read(|cx| workbench.read(cx).shell.search_list.item_count()),
            0
        );
        let calls_after_open_hit = backend.search_calls.get();
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(2));
        cx.run_until_parked();
        assert_eq!(
            backend.search_calls.get(),
            calls_after_open_hit,
            "open_hit must cancel pending research timer"
        );

        let mut expected_bytes = [0u8; 16];
        expected_bytes[0..2].copy_from_slice(&3u16.to_be_bytes());
        let expected_doc = ItemId(expected_bytes);
        let opened_doc = cx.read(|cx| workbench.read(cx).editor().map(|ed| ed.read(cx).resource()));
        assert_eq!(opened_doc, Some(expected_doc));
    }

    #[gpui_kit::test]
    fn virtualized_outline_renders_visible_headings_and_jumps_to_clicked_line(
        cx: &mut TestAppContext,
    ) {
        use gpui_kit::test::TestWindowExt as _;

        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            crate::bind_keys(cx);
        });
        let backend = SidebarPerfBackend::new();
        let doc_id = ItemId([0x42; 16]);
        let mut markdown = String::new();
        for i in 0..140usize {
            let hashes = if i % 3 == 0 {
                "#"
            } else if i % 3 == 1 {
                "##"
            } else {
                "###"
            };
            markdown.push_str(&format!(
                "{hashes} Section Heading {i:03}\nParagraph {i}.\n\n"
            ));
        }
        backend.documents_list.borrow_mut().push(DocumentItem {
            resource: doc_id,
            title: "Large Outline Doc".to_owned(),
            kind: refmd_model::KIND_MARKDOWN.to_owned(),
            parent: None,
            trashed: None,
        });
        backend.texts.borrow_mut().insert(doc_id, markdown.clone());

        let (handle, workbench) = crate::shared::open_test_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Default::default(),
                    size(px(1200.), px(720.)),
                ))),
                ..Default::default()
            },
            cx,
            {
                let backend = backend.clone();
                move |window, cx| cx.new(|cx| Workbench::new(backend, window, cx))
            },
        )
        .expect("open test window");
        cx.run_until_parked();

        cx.update_window(handle, |_, window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.set_open_mode(crate::shared::layout::OpenMode::Plain, cx);
                wb.open_document(doc_id, window, cx);
                wb.show_right_view(crate::shared::shell::RightView::Outline, cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("outline").visible());
            assert!(window.find(("outline-heading", 0usize)).visible());
            assert!(window.find(("outline-heading", 3usize)).visible());
            assert!(
                window.try_find(("outline-heading", 139usize)).is_none(),
                "off-screen heading 139 must be virtualized out of the DOM/element tree"
            );
            window.click(("outline-heading", 3usize), cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();

        // Heading 3 is at 0-indexed line 9 (3 lines per section: heading, paragraph, blank).
        let expected_offset = markdown
            .lines()
            .take(9)
            .map(|line| line.len() + 1)
            .sum::<usize>();
        let cursor_offset = cx.read(|cx| {
            workbench
                .read(cx)
                .editor()
                .unwrap()
                .read(cx)
                .cursor_offset(cx)
        });
        assert_eq!(cursor_offset, expected_offset);
    }

    #[gpui_kit::test]
    fn persist_layout_skips_unchanged_layout_and_writes_when_changed(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            crate::bind_keys(cx);
        });
        let backend = SidebarPerfBackend::new();
        let doc_a = doc_item(1, "Alpha");
        let doc_b = doc_item(2, "Beta");
        backend
            .documents_list
            .borrow_mut()
            .extend([doc_a.clone(), doc_b.clone()]);
        backend
            .texts
            .borrow_mut()
            .insert(doc_a.resource, "Alpha body".to_owned());
        backend
            .texts
            .borrow_mut()
            .insert(doc_b.resource, "Beta body".to_owned());

        let (handle, workbench) = crate::shared::open_test_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Default::default(),
                    size(px(1200.), px(720.)),
                ))),
                ..Default::default()
            },
            cx,
            {
                let backend = backend.clone();
                move |window, cx| cx.new(|cx| Workbench::new(backend, window, cx))
            },
        )
        .expect("open test window");
        cx.run_until_parked();
        backend.setting_writes.borrow_mut().clear();

        // 1. Opening Alpha changes layout -> after 300ms debounce, writes ui.layout & ui.workspace_layouts once.
        cx.update_window(handle, |_, window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.set_open_mode(crate::shared::layout::OpenMode::Plain, cx);
                wb.open_document(doc_a.resource, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        backend.setting_writes.borrow_mut().clear();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(350));
        cx.run_until_parked();

        let layout_writes = || -> Vec<String> {
            backend
                .setting_writes
                .borrow()
                .iter()
                .filter(|(k, _)| {
                    k == crate::shared::layout::SETTING
                        || k == crate::shared::layout::WORKSPACE_LAYOUTS_SETTING
                })
                .map(|(k, _)| k.clone())
                .collect()
        };
        assert_eq!(
            layout_writes(),
            vec![
                crate::shared::layout::SETTING.to_owned(),
                crate::shared::layout::WORKSPACE_LAYOUTS_SETTING.to_owned(),
            ]
        );

        // 2. Reopening already-open Alpha produces identical JSON -> zero set_setting writes!
        backend.setting_writes.borrow_mut().clear();
        cx.update_window(handle, |_, window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.open_document(doc_a.resource, window, cx);
                wb.layout_changed(cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(500));
        cx.run_until_parked();
        assert!(
            layout_writes().is_empty(),
            "reopening already-open tab with unchanged layout JSON must skip set_setting"
        );

        // 3. Opening Beta in a new tab changes layout -> writes after debounce.
        cx.update_window(handle, |_, window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.open_in_new_tab(doc_b.resource, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(350));
        cx.run_until_parked();
        assert_eq!(
            layout_writes(),
            vec![
                crate::shared::layout::SETTING.to_owned(),
                crate::shared::layout::WORKSPACE_LAYOUTS_SETTING.to_owned(),
            ]
        );

        // 4. Cold-booting a second Workbench from those stored settings and reopening Beta skips redundant writes!
        backend.setting_writes.borrow_mut().clear();
        let (handle2, workbench2) = crate::shared::open_test_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Default::default(),
                    size(px(1200.), px(720.)),
                ))),
                ..Default::default()
            },
            cx,
            {
                let backend = backend.clone();
                move |window, cx| cx.new(|cx| Workbench::new(backend, window, cx))
            },
        )
        .expect("open second test window");
        cx.run_until_parked();
        backend.setting_writes.borrow_mut().clear();

        cx.update_window(handle2, |_, window, cx| {
            workbench2.update(cx, |wb, cx| {
                wb.set_open_mode(crate::shared::layout::OpenMode::Plain, cx);
                wb.open_document(doc_b.resource, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(500));
        cx.run_until_parked();
        assert!(
            layout_writes().is_empty(),
            "reopening restored active tab after cold boot must skip redundant layout writes"
        );

        // 5. Failed `set_setting` rolls back `last_saved_*` so the next layout save retries and succeeds.
        backend.fail_set_setting.set(true);
        cx.update_window(handle2, |_, window, cx| {
            workbench2.update(cx, |wb, cx| {
                wb.close_tab(wb.editing.layout.focused, 1, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(350));
        cx.run_until_parked();
        assert!(
            layout_writes().is_empty(),
            "failed set_setting must not record successful write"
        );
        assert!(
            cx.read(|cx| workbench2.read(cx).editing.last_saved_layout.is_none()),
            "failed set_setting must clear last_saved_layout so retries are not skipped"
        );

        backend.fail_set_setting.set(false);
        cx.update_window(handle2, |_, _, cx| {
            workbench2.update(cx, |wb, cx| wb.layout_changed(cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(350));
        cx.run_until_parked();
        assert_eq!(
            layout_writes(),
            vec![
                crate::shared::layout::SETTING.to_owned(),
                crate::shared::layout::WORKSPACE_LAYOUTS_SETTING.to_owned(),
            ],
            "retry after set_setting failure must persist both layout settings"
        );

        // 6. Early tab opened BEFORE `setting("layout")` settles (even if `check_open_documents`
        // runs before `layout_loaded`) is persisted once `layout_loaded` becomes true!
        backend.setting_writes.borrow_mut().clear();
        backend.hold_layout_setting.set(true);
        let (handle3, workbench3) = crate::shared::open_test_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Default::default(),
                    size(px(1200.), px(720.)),
                ))),
                ..Default::default()
            },
            cx,
            {
                let backend = backend.clone();
                move |window, cx| cx.new(|cx| Workbench::new(backend, window, cx))
            },
        )
        .expect("open third test window");
        cx.run_until_parked();

        // While `setting("layout")` is still in flight (`layout_loaded == false`),
        // open `doc_b` in a new tab and run `check_open_documents` (as `BackendEvent::Changed` would).
        cx.update_window(handle3, |_, window, cx| {
            workbench3.update(cx, |wb, cx| {
                wb.set_open_mode(crate::shared::layout::OpenMode::Plain, cx);
                wb.open_document(doc_a.resource, window, cx);
                wb.open_in_new_tab(doc_b.resource, window, cx);
                wb.check_open_documents(window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert!(
            layout_writes().is_empty(),
            "nothing must be written before layout_loaded becomes true"
        );

        // Now deliver the delayed `setting("layout")` reply from storage.
        let tx = backend
            .pending_layout_setting
            .borrow_mut()
            .take()
            .expect("pending layout setting request");
        let _ = tx.send(None);
        backend.hold_layout_setting.set(false);
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(350));
        cx.run_until_parked();

        let expected_early_json = cx.read(|cx| workbench3.read(cx).editing.layout.to_json());
        assert_eq!(
            backend
                .settings
                .borrow()
                .get(crate::shared::layout::SETTING),
            Some(&expected_early_json),
            "early-opened tabs before layout_loaded must be persisted once layout_loaded completes"
        );
    }

    struct AsyncStartupBackend {
        inner: Rc<crate::testing::TestBackend>,
        workspaces_list: Vec<WorkspaceItem>,
        doc_calls: Rc<RefCell<Vec<ItemId>>>,
        pending_workspaces: Rc<RefCell<VecDeque<oneshot::Sender<Vec<WorkspaceItem>>>>>,
        pending_docs: PendingDocs,
        pending_settings: PendingSettings,
    }

    impl AsyncStartupBackend {
        fn new() -> Rc<Self> {
            let inner = crate::testing::TestBackend::new();
            inner.set_label("async-startup.example");
            let doc_calls = Rc::new(RefCell::new(Vec::new()));
            let pending_workspaces = Rc::new(RefCell::new(VecDeque::new()));
            let pending_docs = Rc::new(RefCell::new(VecDeque::new()));
            let pending_settings = Rc::new(RefCell::new(std::collections::BTreeMap::<
                String,
                VecDeque<oneshot::Sender<Option<String>>>,
            >::new()));

            let pw = pending_workspaces.clone();
            inner.on_workspaces(move || {
                let (tx, rx) = oneshot::channel();
                pw.borrow_mut().push_back(tx);
                Box::pin(async move { rx.await.map_err(|_| "dropped".to_owned()) })
            });

            let calls = doc_calls.clone();
            let pd = pending_docs.clone();
            inner.on_documents(move |workspace| {
                calls.borrow_mut().push(workspace);
                let (tx, rx) = oneshot::channel();
                pd.borrow_mut().push_back((workspace, tx));
                Box::pin(async move { rx.await.map_err(|_| "dropped".to_owned()) })
            });

            inner.on_document_text(|_, resource| {
                Box::pin(futures::future::ready(Ok(format!(
                    "# Body of {}",
                    resource.encode()
                ))))
            });

            let ps = pending_settings.clone();
            inner.on_setting(move |name| {
                let (tx, rx) = oneshot::channel();
                ps.borrow_mut()
                    .entry(name.to_owned())
                    .or_default()
                    .push_back(tx);
                Box::pin(async move { rx.await.map_err(|_| "dropped".to_owned()) })
            });

            let workspaces_list = vec![ws_item(WS_A, "Alpha", true), ws_item(WS_B, "Beta", false)];
            Rc::new(Self {
                inner,
                workspaces_list,
                doc_calls,
                pending_workspaces,
                pending_docs,
                pending_settings,
            })
        }
    }

    crate::testing::delegate_backend!(AsyncStartupBackend, inner);

    impl crate::shared::manage::Manage for AsyncStartupBackend {}
    impl crate::shared::comments::Comments for AsyncStartupBackend {}
    impl Hooks for AsyncStartupBackend {
        type Extra = ();
        fn extra(_: &mut gpui_kit::Window, _: &mut gpui_kit::Context<Workbench<Self>>) {}
    }

    #[gpui_kit::test]
    fn start_editing_dispatches_settings_in_parallel_and_restores_deterministically(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            crate::bind_keys(cx);
        });
        let backend = AsyncStartupBackend::new();
        let (_handle, workbench) = crate::shared::open_test_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Default::default(),
                    size(px(1200.), px(720.)),
                ))),
                ..Default::default()
            },
            cx,
            {
                let backend = backend.clone();
                move |window, cx| cx.new(|cx| Workbench::new(backend, window, cx))
            },
        )
        .expect("open test window");
        cx.run_until_parked();

        // All three startup editing settings PLUS synced feature settings and
        // Neovim settings MUST already be in flight simultaneously before ANY
        // one of them resolves (no sequential round-trip waterfalls!).
        {
            let pending = backend.pending_settings.borrow();
            for key in [
                crate::shared::scratch::SETTING,
                crate::shared::layout::WORKSPACE_LAYOUTS_SETTING,
                crate::shared::layout::SETTING,
                "features",
                "core_plugins",
                "features_config",
                "nvim_init_lua",
                "nvim_plugins",
                "nvim_relative_line_numbers",
                "nvim_mode",
            ] {
                assert!(
                    pending.contains_key(key),
                    "startup setting {key:?} must be dispatched in parallel up front"
                );
            }
        }

        // Prepare stored scratch note + WS_B remembered layout + WS_A active layout
        // carrying the scratch tab.
        let now_ms = crate::shared::text::now_millis();
        let scratch_id = crate::shared::scratch::next_scratch_id(now_ms);
        let mut scratch_note = crate::shared::scratch::ScratchNote::new(scratch_id, now_ms);
        scratch_note.title = "Quick Scratch".to_owned();
        scratch_note.body = "Scratch body".to_owned();
        let mut scratch_store = crate::shared::scratch::ScratchStore::default();
        scratch_store.insert(scratch_note);
        let scratch_json = scratch_store.to_json();

        let doc_a = doc_item(1, "Alpha Note");
        let doc_b = doc_item(2, "Beta Note");
        let mut layout_b = crate::shared::layout::Layout::default();
        layout_b.open(crate::shared::layout::Tab::new(
            WS_B,
            doc_b.resource,
            &doc_b.title,
        ));
        let mut ws_map = std::collections::BTreeMap::new();
        ws_map.insert(WS_B, layout_b);
        let ws_layouts_json = crate::shared::layout::workspace_layouts_to_json(&ws_map);

        let mut active_layout = crate::shared::layout::Layout::default();
        active_layout.open(crate::shared::layout::Tab::new(
            WS_A,
            doc_a.resource,
            &doc_a.title,
        ));
        active_layout.open(crate::shared::layout::Tab::new(
            crate::shared::scratch::SCRATCH_WORKSPACE,
            scratch_id,
            "Quick Scratch",
        ));
        let active_layout_json = active_layout.to_json();

        // Settle workspaces + WS_A documents first.
        while let Some(ws_tx) = backend.pending_workspaces.borrow_mut().pop_front() {
            let _ = ws_tx.send(backend.workspaces_list.clone());
        }
        cx.run_until_parked();
        let (doc_ws, doc_tx) = backend.pending_docs.borrow_mut().pop_front().unwrap();
        assert_eq!(doc_ws, WS_A);
        let _ = doc_tx.send(vec![doc_a.clone()]);
        cx.run_until_parked();

        // Resolve the 3 parallel settings in REVERSE order (`layout` FIRST,
        // `workspace_layouts` SECOND, `scratch` LAST) to prove deterministic
        // merge order (`scratch` -> `workspace_layouts` -> `layout`).
        let pop_setting = |key: &str| -> oneshot::Sender<Option<String>> {
            backend
                .pending_settings
                .borrow_mut()
                .get_mut(key)
                .and_then(VecDeque::pop_front)
                .unwrap_or_else(|| panic!("missing pending setting {key}"))
        };
        let _ = pop_setting(crate::shared::layout::SETTING).send(Some(active_layout_json.clone()));
        cx.run_until_parked();
        let _ = pop_setting(crate::shared::layout::WORKSPACE_LAYOUTS_SETTING)
            .send(Some(ws_layouts_json.clone()));
        cx.run_until_parked();
        let _ = pop_setting(crate::shared::scratch::SETTING).send(Some(scratch_json));
        cx.run_until_parked();

        cx.read(|cx| {
            let wb = workbench.read(cx);
            assert!(
                wb.editing.scratch.contains(scratch_id),
                "scratch note must be merged before layout filters scratch tabs"
            );
            assert!(
                wb.saved_workspace_layout(WS_B).is_some(),
                "remembered workspace layout for WS_B must be restored"
            );
            let open_resources: Vec<ItemId> = wb
                .layout()
                .tabs()
                .into_iter()
                .filter_map(|(_, _, t)| t.document().map(|(_, r)| r))
                .collect();
            assert_eq!(
                open_resources,
                vec![doc_a.resource, scratch_id],
                "both WS_A tab and carried scratch tab must be restored deterministically"
            );
            assert_eq!(
                wb.editing.last_saved_layout.as_deref(),
                Some(active_layout_json.as_str())
            );
        });
    }

    #[gpui_kit::test]
    fn deep_linked_document_route_loads_target_workspace_once_without_waterfall(
        cx: &mut TestAppContext,
    ) {
        use gpui_kit::test::TestWindowExt as _;

        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            crate::bind_keys(cx);
        });
        let backend = AsyncStartupBackend::new();
        let target_doc = doc_item(42, "Deep Linked Beta Doc");

        let (handle, workbench) = crate::shared::open_test_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Default::default(),
                    size(px(1200.), px(720.)),
                ))),
                ..Default::default()
            },
            cx,
            {
                let backend = backend.clone();
                move |window, cx| {
                    cx.new(|cx| {
                        let mut wb = Workbench::new(backend, window, cx);
                        wb.set_initial_route(
                            super::super::AppRoute::Document {
                                workspace: WS_B,
                                resource: target_doc.resource,
                            },
                            window,
                            cx,
                        );
                        wb
                    })
                }
            },
        )
        .expect("open test window");
        cx.run_until_parked();

        // 1. Settle `workspaces()`: `refresh_lists_inner` must pick `WS_B` directly
        // (NEVER loading `WS_A`'s documents!).
        while let Some(ws_tx) = backend.pending_workspaces.borrow_mut().pop_front() {
            let _ = ws_tx.send(backend.workspaces_list.clone());
        }
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.run_until_parked();

        assert_eq!(
            *backend.doc_calls.borrow(),
            vec![WS_B],
            "deep-linked route to WS_B must skip WS_A and issue only ONE documents(WS_B) RPC while loading"
        );

        // 2. Deliver `documents(WS_B)` and render: `target_doc` opens immediately
        // with its authoritative title from `this.documents` (ZERO extra `documents()` RPCs
        // from `open_item_with_mode` or `DocumentEditor::sync_title`!).
        let (doc_ws, doc_tx) = backend.pending_docs.borrow_mut().pop_front().unwrap();
        assert_eq!(doc_ws, WS_B);
        let _ = doc_tx.send(vec![target_doc.clone()]);
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.run_until_parked();

        assert_eq!(
            *backend.doc_calls.borrow(),
            vec![WS_B],
            "opening deep-linked document after documents(WS_B) arrives must fire ZERO duplicate documents() RPCs"
        );
        let opened = cx.read(|cx| {
            let wb = workbench.read(cx);
            (
                wb.selected_workspace(),
                wb.editor().map(|e| {
                    (
                        e.read(cx).resource(),
                        e.read(cx).title_input().read(cx).value().to_string(),
                    )
                }),
            )
        });
        assert_eq!(
            opened,
            (
                Some(WS_B),
                Some((target_doc.resource, "Deep Linked Beta Doc".to_owned()))
            )
        );
    }

    #[gpui_kit::test]
    fn closed_share_popover_clears_panel_and_skips_background_refresh_rpcs(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            crate::bind_keys(cx);
        });
        let backend = ControlledBackend::new();
        let (handle, workbench) = crate::shared::open_test_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Default::default(),
                    size(px(1200.), px(720.)),
                ))),
                ..Default::default()
            },
            cx,
            {
                let backend = backend.clone();
                move |window, cx| cx.new(|cx| Workbench::new(backend, window, cx))
            },
        )
        .expect("open test window");
        cx.run_until_parked();

        let doc = ItemId([1; 16]);
        cx.update_window(handle, |_, window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.open_document(doc, window, cx);
                wb.open_share((WS_A, doc), cx);
                assert!(wb.shell.share_open);
                assert!(wb.share_panel().is_some());
                wb.close_share(cx);
                assert!(!wb.shell.share_open);
                assert!(
                    wb.share_panel().is_none(),
                    "closing share popover must drop cached SharingPanel so document edits fire zero share RPCs"
                );

                // Closing the active tab or switching to Graph view also closes
                // the Share popover immediately even without Popover on_open_change.
                wb.open_share((WS_A, doc), cx);
                assert!(wb.shell.share_open);
                assert!(wb.share_panel().is_some());
                wb.open_graph_view(crate::shared::graph::GraphScope::Workspace, window, cx);
                assert!(
                    !wb.shell.share_open && wb.share_panel().is_none(),
                    "switching to Graph view must close Share popover and clear SharingPanel"
                );

                wb.open_document(doc, window, cx);
                wb.open_share((WS_A, doc), cx);
                assert!(wb.shell.share_open && wb.share_panel().is_some());
                let focused = wb.editing.layout.focused;
                wb.close_tab(focused, 0, window, cx);
                assert!(
                    !wb.shell.share_open && wb.share_panel().is_none(),
                    "closing the active tab must close Share popover and clear SharingPanel"
                );

                // On narrow/mobile viewports, `share_target` opens a tracked
                // dialog instead of stranding `shell.share_open = true`, and
                // closing the dialog releases `SharingPanel`.
                wb.open_document(doc, window, cx);
                wb.shell.narrow = true;
                wb.share_target(window, cx);
                assert!(
                    !wb.shell.share_open,
                    "narrow share_target must not strand desktop share_open=true"
                );
                assert!(
                    wb.share_dialog_open() && wb.share_panel().is_some(),
                    "mobile Share dialog must track open state and retain SharingPanel while open"
                );
            });
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(handle, |_, window, cx| {
            use gpui_kit::component::WindowExt as _;
            window.close_all_dialogs(cx);
        })
        .unwrap();
        cx.run_until_parked();

        cx.read(|cx| {
            let wb = workbench.read(cx);
            assert!(
                !wb.share_dialog_open() && wb.share_panel().is_none(),
                "closing mobile Share dialog must clear share_dialog_view and drop SharingPanel"
            );
        });
    }

    #[gpui_kit::test]
    fn load_workspace_documents_error_preserves_existing_documents_and_open_tabs(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            crate::bind_keys(cx);
        });
        let backend = crate::testing::TestBackend::new();
        let doc_id = ItemId([1; 16]);
        backend.add_workspace(ws_item(WS_A, "Workspace A", true));
        backend.add_document(WS_A, doc_item(1, "Keep Me"), "Hello");

        let fail_docs = Rc::new(Cell::new(false));
        let fail_docs_hook = fail_docs.clone();
        let backend_for_hook = backend.clone();
        backend.on_documents(move |ws| {
            if fail_docs_hook.get() {
                return Box::pin(futures::future::ready(Err("database busy".to_owned())));
            }
            let docs = backend_for_hook
                .documents
                .borrow()
                .get(&ws)
                .cloned()
                .unwrap_or_default();
            Box::pin(futures::future::ready(Ok(docs)))
        });

        let (handle, workbench) = {
            let backend = backend.clone();
            crate::shared::open_test_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        Default::default(),
                        size(px(1000.), px(700.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| Workbench::new(backend, window, cx)),
            )
            .expect("open test window")
        };
        cx.run_until_parked();

        cx.update_window(handle, |_, window, cx| {
            workbench.update(cx, |wb, cx| {
                wb.open_document(doc_id, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();

        assert_eq!(cx.read(|cx| workbench.read(cx).documents.len()), 1);
        assert!(cx.read(|cx| workbench.read(cx).editor().is_some()));

        // Now simulate a transient backend error when refreshing the document list
        // while a check for deleted open documents is pending.
        fail_docs.set(true);
        cx.update_window(handle, |_, _, cx| {
            workbench.update(cx, |wb, cx| {
                wb.pending_open_docs_check = true;
                wb.load_workspace_documents(WS_A, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();

        cx.read(|cx| {
            let wb = workbench.read(cx);
            assert_eq!(
                wb.documents.len(),
                1,
                "existing documents must not be wiped when backend.documents() fails"
            );
            assert_eq!(wb.documents[0].resource, doc_id);
            assert!(
                wb.editor().is_some(),
                "open tab must not be closed when backend.documents() fails"
            );
            assert_eq!(wb.editor().unwrap().read(cx).resource(), doc_id);
        });
    }
}
