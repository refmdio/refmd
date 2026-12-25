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

    struct SidebarPerfBackend {
        documents_list: RefCell<Vec<DocumentItem>>,
        texts: RefCell<std::collections::BTreeMap<ItemId, String>>,
        search_hits: RefCell<Vec<SearchItem>>,
        search_calls: Cell<usize>,
        unindexed: Cell<u64>,
        settings: RefCell<std::collections::BTreeMap<String, String>>,
        setting_writes: RefCell<Vec<(String, String)>>,
        hold_layout_setting: Cell<bool>,
        pending_layout_setting: RefCell<Option<oneshot::Sender<Option<String>>>>,
        fail_set_setting: Cell<bool>,
    }

    impl SidebarPerfBackend {
        fn new() -> Rc<Self> {
            Rc::new(Self {
                documents_list: RefCell::new(Vec::new()),
                texts: RefCell::new(std::collections::BTreeMap::new()),
                search_hits: RefCell::new(Vec::new()),
                search_calls: Cell::new(0),
                unindexed: Cell::new(0),
                settings: RefCell::new(std::collections::BTreeMap::new()),
                setting_writes: RefCell::new(Vec::new()),
                hold_layout_setting: Cell::new(false),
                pending_layout_setting: RefCell::new(None),
                fail_set_setting: Cell::new(false),
            })
        }
    }

    impl Backend for SidebarPerfBackend {
        fn label(&self) -> SharedString {
            "sidebar-perf.example".into()
        }

        fn features(&self) -> Features {
            Features::default()
        }

        fn workspaces(&self) -> Reply<Vec<WorkspaceItem>> {
            Box::pin(futures::future::ready(Ok(vec![ws_item(
                WS_A, "Alpha", true,
            )])))
        }

        fn documents(&self, _: ItemId) -> Reply<Vec<DocumentItem>> {
            Box::pin(futures::future::ready(Ok(self
                .documents_list
                .borrow()
                .clone())))
        }

        fn document_text(&self, _: ItemId, resource: ItemId) -> Reply<String> {
            Box::pin(futures::future::ready(Ok(self
                .texts
                .borrow()
                .get(&resource)
                .cloned()
                .unwrap_or_default())))
        }

        fn search(&self, query: String) -> Reply<Vec<SearchItem>> {
            self.search_calls.set(self.search_calls.get() + 1);
            let q = query.to_lowercase();
            let hits: Vec<SearchItem> = self
                .search_hits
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
        }

        fn unindexed_documents(&self) -> u64 {
            self.unindexed.get()
        }

        fn setting(&self, name: &str) -> Reply<Option<String>> {
            if name == crate::shared::layout::SETTING && self.hold_layout_setting.get() {
                let (tx, rx) = oneshot::channel();
                *self.pending_layout_setting.borrow_mut() = Some(tx);
                return Box::pin(async move { rx.await.map_err(|_| "dropped".to_owned()) });
            }
            Box::pin(futures::future::ready(Ok(self
                .settings
                .borrow()
                .get(name)
                .cloned())))
        }

        fn set_setting(&self, name: &str, value: String) -> Reply<()> {
            if self.fail_set_setting.get()
                && (name == crate::shared::layout::SETTING
                    || name == crate::shared::layout::WORKSPACE_LAYOUTS_SETTING)
            {
                return Box::pin(futures::future::ready(Err("disk write failed".to_owned())));
            }
            self.settings
                .borrow_mut()
                .insert(name.to_owned(), value.clone());
            self.setting_writes
                .borrow_mut()
                .push((name.to_owned(), value));
            Box::pin(futures::future::ready(Ok(())))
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

        fn set_text(&self, _: ItemId, resource: ItemId, text: String) -> Reply<()> {
            self.texts.borrow_mut().insert(resource, text);
            Box::pin(futures::future::ready(Ok(())))
        }

        fn rename(&self, _: ItemId, _: ItemId, _: String) -> Reply<()> {
            Box::pin(futures::future::ready(Ok(())))
        }

        fn take_events(&self) -> Option<LocalBoxStream<'static, BackendEvent>> {
            None
        }
    }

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
        backend.unindexed.set(4);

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
        backend.unindexed.set(2);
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
        backend.unindexed.set(3);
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
}
