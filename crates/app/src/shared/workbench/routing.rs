//! Route synchronization, wikilink navigation, and document opening for [`Workbench`].

use gpui_kit::component::WindowExt as _;
use gpui_kit::*;

#[cfg(target_arch = "wasm32")]
use super::WorkbenchEvent;
use super::{AppRoute, Hooks, Place, Workbench, notify};
use crate::i18n::tr;
use crate::shared::backend::settle_in;
use crate::shared::model::{ItemId, SearchItem};

impl<B: Hooks> Workbench<B> {
    pub fn open_wikilink_target(
        &mut self,
        target: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace else {
            return;
        };
        let title_part = target.split('#').next().unwrap_or(target).trim();
        if title_part.is_empty() {
            return;
        }
        let found = self
            .documents
            .iter()
            .find(|doc| !doc.is_folder() && doc.title == title_part)
            .or_else(|| {
                self.documents
                    .iter()
                    .find(|doc| !doc.is_folder() && doc.title.eq_ignore_ascii_case(title_part))
            });
        if let Some(doc) = found {
            self.open_item(workspace, doc.resource, window, cx);
        } else {
            window.push_notification(tr("links.unavailable"), cx);
        }
    }

    /// Opens `resource` as soon as the workspace's document list has loaded.
    pub fn open_initial_document(
        &mut self,
        resource: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.is_some() && self.documents.iter().any(|doc| doc.resource == resource) {
            self.pending_open = None;
            self.open_document(resource, window, cx);
        } else {
            self.pending_open = Some(resource);
        }
    }

    /// Sets a deep-linked initial route (from the browser URL) to open once
    /// the workspace list has loaded.
    #[cfg(any(target_arch = "wasm32", test))]
    pub fn set_initial_route(
        &mut self,
        route: AppRoute,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(route, AppRoute::Home) {
            return;
        }
        self.last_emitted_route = Some(route.clone());
        match route {
            AppRoute::Settings(page) => {
                self.open_settings(page.as_deref(), window, cx);
            }
            other => {
                self.pending_route = Some(other);
            }
        }
    }

    /// Applies a route from browser Back / Forward (`popstate`) without
    /// pushing a duplicate history entry.
    #[cfg(target_arch = "wasm32")]
    pub fn navigate_route(&mut self, route: AppRoute, window: &mut Window, cx: &mut Context<Self>) {
        self.last_emitted_route = Some(route.clone());
        match route {
            AppRoute::Settings(page) => {
                if let Some(view) = self.settings_view.as_ref().and_then(WeakEntity::upgrade) {
                    if let Some(id) = page.as_deref() {
                        view.update(cx, |view, cx| view.select(id, cx));
                    }
                } else {
                    self.open_settings(page.as_deref(), window, cx);
                }
            }
            AppRoute::Document {
                workspace,
                resource,
            } => {
                if self
                    .settings_view
                    .take()
                    .and_then(|v| v.upgrade())
                    .is_some()
                {
                    window.close_all_dialogs(cx);
                }
                self.open_item(workspace, resource, window, cx);
            }
            AppRoute::Workspace(workspace) => {
                if self
                    .settings_view
                    .take()
                    .and_then(|v| v.upgrade())
                    .is_some()
                {
                    window.close_all_dialogs(cx);
                }
                if self.workspaces.iter().any(|w| w.workspace == workspace)
                    && self.workspace != Some(workspace)
                {
                    self.select_workspace_in(workspace, window, cx);
                }
            }
            AppRoute::Home => {
                if self
                    .settings_view
                    .take()
                    .and_then(|v| v.upgrade())
                    .is_some()
                {
                    window.close_all_dialogs(cx);
                }
            }
        }
    }

    fn current_route(&self, cx: &App) -> AppRoute {
        if let Some(view) = self.settings_view.as_ref().and_then(WeakEntity::upgrade) {
            let page = view.read(cx).selected().map(str::to_owned);
            return AppRoute::Settings(page);
        }
        if let Some((workspace, resource)) = self
            .editing
            .layout
            .active_tab()
            .and_then(crate::shared::layout::Tab::document)
            .filter(|(ws, _)| !crate::shared::scratch::is_scratch_workspace(*ws))
        {
            return AppRoute::Document {
                workspace,
                resource,
            };
        }
        if let Some(workspace) = self.workspace {
            return AppRoute::Workspace(workspace);
        }
        AppRoute::Home
    }

    pub(super) fn apply_pending_route(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspaces.is_empty() {
            return;
        }
        let Some(route) = self.pending_route.clone() else {
            return;
        };
        let syncing = self.is_syncing();
        match route {
            AppRoute::Document {
                workspace,
                resource,
            } => {
                if !self.workspaces.iter().any(|w| w.workspace == workspace) {
                    if !syncing {
                        self.pending_route = None;
                    }
                    return;
                }
                if syncing {
                    if self.workspace != Some(workspace) {
                        self.select_workspace_in(workspace, window, cx);
                        return;
                    }
                    if !self.documents_loaded
                        || !self.documents.iter().any(|d| d.resource == resource)
                    {
                        return;
                    }
                }
                self.pending_route = None;
                self.open_item(workspace, resource, window, cx);
            }
            AppRoute::Workspace(workspace) => {
                if !self.workspaces.iter().any(|w| w.workspace == workspace) {
                    if !syncing {
                        self.pending_route = None;
                    }
                    return;
                }
                self.pending_route = None;
                if self.workspace != Some(workspace) {
                    self.select_workspace_in(workspace, window, cx);
                } else {
                    self.workspace_chosen = true;
                    if !self.documents_loaded
                        && self
                            .documents_load_in_flight
                            .is_none_or(|(ws, _)| ws != workspace)
                    {
                        self.load_workspace_documents(workspace, cx);
                    }
                    self.materialize_workspace_layout(window, cx);
                }
            }
            AppRoute::Settings(page) => {
                self.pending_route = None;
                self.open_settings(page.as_deref(), window, cx);
            }
            AppRoute::Home => {
                self.pending_route = None;
            }
        }
    }

    pub(super) fn sync_route(&mut self, cx: &mut Context<Self>) {
        if self.is_guest()
            || self.pending_route.is_some()
            || self.pending_item_open.is_some()
            || (self.is_syncing() && !self.workspace_chosen)
        {
            return;
        }
        let route = self.current_route(cx);
        if self.last_emitted_route.as_ref() == Some(&route) {
            return;
        }
        #[cfg(target_arch = "wasm32")]
        let replace = self.last_emitted_route.is_none();
        self.last_emitted_route = Some(route.clone());
        #[cfg(target_arch = "wasm32")]
        cx.emit(WorkbenchEvent::RouteChanged { route, replace });
        #[cfg(not(target_arch = "wasm32"))]
        let _ = (route, cx);
    }

    pub fn open_document(&mut self, resource: ItemId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace else {
            return;
        };
        let Some(document) = self
            .documents
            .iter()
            .find(|d| d.resource == resource)
            .cloned()
        else {
            return;
        };
        if document.is_folder() {
            self.folder = Some(resource);
            B::folder_selected(self, resource, window, cx);
            if let Some(workspace) = self.workspace {
                self.notify_folder_opened(workspace, resource, window, cx);
            }
            cx.notify();
            return;
        }
        self.materialize_workspace_layout(window, cx);
        self.save_editor(cx);
        self.place = Place::Nothing;
        self.folder = document.parent;
        self.sidebar_open = false;
        self.shell.mobile_sheet = crate::shared::shell::MobileSheet::None;
        if self.shell.narrow {
            self.shell.right_open = false;
        }
        self.open_tab(workspace, resource, &document.title, window, cx);
    }

    /// Opens a document of one of the user's workspaces that a link names.
    pub fn open_item(
        &mut self,
        workspace: ItemId,
        resource: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_item_with_mode(workspace, resource, false, window, cx);
    }

    /// Opens a document of one of the user's workspaces in a new tab (or
    /// focuses its existing tab if already open).
    pub fn open_item_in_new_tab(
        &mut self,
        workspace: ItemId,
        resource: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_item_with_mode(workspace, resource, true, window, cx);
    }

    fn open_item_with_mode(
        &mut self,
        workspace: ItemId,
        resource: ItemId,
        new_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.workspaces.iter().any(|w| w.workspace == workspace) {
            notify(window, tr("links.unavailable"), cx);
            return;
        }
        if self.workspace == Some(workspace) && self.documents_loaded {
            self.pending_item_open = None;
            self.finish_open_item(workspace, resource, new_tab, window, cx);
            return;
        }
        if self.workspace != Some(workspace) {
            self.select_workspace_in(workspace, window, cx);
        } else {
            self.workspace_chosen = true;
            if self
                .documents_load_in_flight
                .is_none_or(|(ws, _)| ws != workspace)
            {
                self.load_workspace_documents(workspace, cx);
            }
        }
        if self.workspace == Some(workspace) && self.documents_loaded {
            self.pending_item_open = None;
            self.finish_open_item(workspace, resource, new_tab, window, cx);
        } else {
            self.pending_item_open = Some((workspace, resource, new_tab));
        }
    }

    pub(crate) fn flush_pending_item_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((workspace, resource, new_tab)) = self.pending_item_open else {
            return;
        };
        if self.workspace != Some(workspace) {
            self.pending_item_open = None;
            return;
        }
        if !self.documents_loaded {
            return;
        }
        self.pending_item_open = None;
        self.finish_open_item(workspace, resource, new_tab, window, cx);
        self.sync_route(cx);
    }

    fn finish_open_item(
        &mut self,
        workspace: ItemId,
        resource: ItemId,
        new_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace != Some(workspace) {
            return;
        }
        if self.documents.iter().any(|d| d.resource == resource) {
            if new_tab {
                self.open_in_new_tab(resource, window, cx);
            } else {
                self.open_document(resource, window, cx);
            }
        } else {
            notify(window, tr("links.unavailable"), cx);
        }
    }

    pub(crate) fn open_hit(
        &mut self,
        hit: &SearchItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = hit.workspace;
        self.select_workspace_in(workspace, window, cx);
        self.search
            .update(cx, |search, cx| search.set_value("", window, cx));
        self.update_results(cx);
        let resource = hit.resource;
        let reply = self.backend.documents(workspace);
        settle_in(self, window, cx, reply, move |this, result, window, cx| {
            if this.workspace != Some(workspace) {
                return;
            }
            if let Ok(documents) = result {
                this.documents = documents;
            }
            this.open_in_new_tab(resource, window, cx);
            if let Some(editor) = &this.editor {
                editor.update(cx, |editor, cx| {
                    editor.body().update(cx, |body, cx| body.focus(window, cx))
                });
            }
        });
    }
}
