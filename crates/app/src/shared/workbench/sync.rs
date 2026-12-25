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
                this.set_documents(result.unwrap_or_default());
                this.documents_loaded = true;
                if this.pending_open_docs_check {
                    let entity = cx.entity();
                    let handle = this.window_handle;
                    cx.spawn(async move |_, cx| {
                        let _ = handle.update(cx, |_, window, cx| {
                            entity.update(cx, |this, cx| {
                                this.flush_pending_open_docs_check(window, cx);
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
        let query = self.search.read(cx).value().trim().to_owned();
        if query.is_empty() {
            if !self.results.is_empty() || self.unindexed != 0 || self.research.is_some() {
                self.results.clear();
                self.unindexed = 0;
                self.research = None;
                cx.notify();
            }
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
        self.clear_documents();
        self.documents_loaded = false;
        self.documents_load_in_flight = None;
        self.pending_open_docs_check = false;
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
    use futures::stream::LocalBoxStream;
    use gpui_kit::{
        AppContext as _, Bounds, SharedString, TestAppContext, WindowBounds, WindowOptions, px,
        size,
    };

    use super::{Hooks, Workbench};
    use crate::shared::{
        Backend, BackendEvent, DocumentItem, Features, ItemId, Reply, SearchItem, WorkspaceItem,
    };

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

    struct ControlledBackend {
        hold_requests: Cell<bool>,
        workspaces_list: Vec<WorkspaceItem>,
        doc_calls: RefCell<Vec<ItemId>>,
        pending_workspaces: RefCell<VecDeque<oneshot::Sender<Vec<WorkspaceItem>>>>,
        pending_docs: RefCell<VecDeque<(ItemId, oneshot::Sender<Vec<DocumentItem>>)>>,
    }

    impl ControlledBackend {
        fn new() -> Rc<Self> {
            Rc::new(Self {
                hold_requests: Cell::new(false),
                workspaces_list: vec![ws_item(WS_A, "Alpha", true), ws_item(WS_B, "Beta", false)],
                doc_calls: RefCell::new(Vec::new()),
                pending_workspaces: RefCell::new(VecDeque::new()),
                pending_docs: RefCell::new(VecDeque::new()),
            })
        }
    }

    impl Backend for ControlledBackend {
        fn label(&self) -> SharedString {
            "controlled.example".into()
        }

        fn features(&self) -> Features {
            Features::default()
        }

        fn workspaces(&self) -> Reply<Vec<WorkspaceItem>> {
            if !self.hold_requests.get() {
                return Box::pin(futures::future::ready(Ok(self.workspaces_list.clone())));
            }
            let (tx, rx) = oneshot::channel();
            self.pending_workspaces.borrow_mut().push_back(tx);
            Box::pin(async move { rx.await.map_err(|_| "dropped".to_owned()) })
        }

        fn documents(&self, workspace: ItemId) -> Reply<Vec<DocumentItem>> {
            self.doc_calls.borrow_mut().push(workspace);
            if !self.hold_requests.get() {
                let initial = if workspace == WS_A {
                    vec![doc_item(1, "Boot Alpha")]
                } else {
                    vec![doc_item(2, "Boot Beta")]
                };
                return Box::pin(futures::future::ready(Ok(initial)));
            }
            let (tx, rx) = oneshot::channel();
            self.pending_docs.borrow_mut().push_back((workspace, tx));
            Box::pin(async move { rx.await.map_err(|_| "dropped".to_owned()) })
        }

        fn document_text(&self, _: ItemId, _: ItemId) -> Reply<String> {
            Box::pin(futures::future::ready(Ok(String::new())))
        }

        fn search(&self, _: String) -> Reply<Vec<SearchItem>> {
            Box::pin(futures::future::ready(Ok(Vec::new())))
        }

        fn create_workspace(&self, _: String) -> Reply<ItemId> {
            Box::pin(futures::future::ready(Ok(WS_A)))
        }

        fn create_document(
            &self,
            _: ItemId,
            _: String,
            _: String,
            _: Option<ItemId>,
        ) -> Reply<ItemId> {
            Box::pin(futures::future::ready(Ok(ItemId([9; 16]))))
        }

        fn set_text(&self, _: ItemId, _: ItemId, _: String) -> Reply<()> {
            Box::pin(futures::future::ready(Ok(())))
        }

        fn rename(&self, _: ItemId, _: ItemId, _: String) -> Reply<()> {
            Box::pin(futures::future::ready(Ok(())))
        }

        fn take_events(&self) -> Option<LocalBoxStream<'static, BackendEvent>> {
            None
        }
    }

    impl crate::shared::manage::Manage for ControlledBackend {}
    impl crate::shared::comments::Comments for ControlledBackend {}

    impl Hooks for ControlledBackend {
        type Extra = ();

        fn extra(_: &mut gpui_kit::Window, _: &mut gpui_kit::Context<Workbench<Self>>) {}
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
}
