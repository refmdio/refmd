//! The main window of a signed-in account, shared by both clients:
//! workspaces and their documents in the sidebar, the open document beside
//! them, search across documents, and the connection's state. Each client
//! adds its own panels through [`Hooks`].

use crate::shared::theme_parts::{alert_part, dialog_part};
use std::collections::BTreeMap;
use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogAction, DialogClose, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::sidebar::{Sidebar, SidebarGroup};
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_web_api::{KIND_FOLDER, KIND_MARKDOWN};

use super::backend::{Backend, settle, settle_in};
use super::editor::DocumentEditor;
use super::model::{BackendEvent, DocumentItem, ItemId, SearchItem, Status, WorkspaceItem};
use super::sidebar_tree::{KeyboardTree, TreeRow, TreeState};
use super::text::display_title;
use super::theme_parts::{PartName, Themed as _, area_layer, chain, within};
use super::theme_style::States;
use crate::i18n::{tr, tr_with};
use crate::{FocusSearch, NewDocument, NewFolder, NewWorkspace};

pub enum WorkbenchEvent {
    /// The user signed out; the window returns to the sign-in screen.
    SignedOut,
    /// The sign-in expired; the user must sign in again.
    SignInAgain,
}

/// What the name dialog creates.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Creating {
    Workspace,
    Folder,
}

/// What the main area shows when no document is open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Place {
    #[default]
    Nothing,
    /// The folder selected in the tree.
    Folder(ItemId),
    Trash,
}

/// What a client adds to the shared workbench. Every hook has a default that
/// adds nothing.
pub trait Hooks: Backend + super::manage::Manage + Sized {
    /// The state of the client's own panels.
    type Extra: 'static;

    fn extra(window: &mut Window, cx: &mut Context<Workbench<Self>>) -> Self::Extra;

    /// The few frequent commands for the focused document, such as Share,
    /// shown in its pane's header before the document menu.
    fn document_commands(_: &Workbench<Self>, _: &mut Context<Workbench<Self>>) -> Vec<AnyElement> {
        Vec::new()
    }

    /// The commands of the document menu in the focused pane's header, such
    /// as its history or moving it; plugins' tools follow them.
    fn document_menu(
        _: &WeakEntity<Workbench<Self>>,
        menu: PopupMenu,
        _: &mut Window,
        _: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        menu
    }

    /// What shows in place of the open document's editor, such as its
    /// preview, with anything beside it.
    fn document_content(
        _: &Workbench<Self>,
        editor: AnyElement,
        _: &mut Context<Workbench<Self>>,
    ) -> AnyElement {
        editor
    }

    /// What shows beside one pane's document, such as its comments: the
    /// pane's workspace and document, and whether it has focus.
    fn pane_side(
        _: &Workbench<Self>,
        _: (ItemId, ItemId),
        _: bool,
        _: &mut Context<Workbench<Self>>,
    ) -> Option<AnyElement> {
        None
    }

    /// The view of a folder or the trash, when the client has one.
    fn place_view(_: &Workbench<Self>, _: &mut Context<Workbench<Self>>) -> Option<AnyElement> {
        None
    }

    /// More commands for the selected workspace, in the menu beside the
    /// Documents group's New document button, after New folder.
    fn workspace_menu(
        _: &WeakEntity<Workbench<Self>>,
        menu: PopupMenu,
        _: &mut Window,
        _: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        menu
    }

    /// The client's own commands, which the command palette lists beside
    /// the workbench's and plugins' (F-EDIT-4): each with its title.
    fn palette_commands(_: &Workbench<Self>, _: &App) -> Vec<ClientCommand<Self>> {
        Vec::new()
    }

    /// More commands in the status bar, before the account menu.
    fn status_actions(_: &Workbench<Self>, _: &mut Context<Workbench<Self>>) -> Vec<AnyElement> {
        Vec::new()
    }

    /// More commands in the account menu of the status bar, before
    /// Keyboard shortcuts and Sign out.
    fn account_menu(
        _: &WeakEntity<Workbench<Self>>,
        menu: PopupMenu,
        _: &mut Window,
        _: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        menu
    }

    /// More actions the workbench handles.
    fn actions(element: Stateful<Div>, _: &mut Context<Workbench<Self>>) -> Stateful<Div> {
        element
    }

    /// A folder was selected in the tree.
    fn folder_selected(
        _: &mut Workbench<Self>,
        _: ItemId,
        _: &mut Window,
        _: &mut Context<Workbench<Self>>,
    ) {
    }

    /// A document was opened in the editor.
    fn document_opened(_: &mut Workbench<Self>, _: &mut Window, _: &mut Context<Workbench<Self>>) {}

    /// Something changed; the shared lists and editor are refreshed already.
    fn changed(
        _: &mut Workbench<Self>,
        _: &BackendEvent,
        _: &mut Window,
        _: &mut Context<Workbench<Self>>,
    ) {
    }

    /// The client's rendering of Markdown text, such as a document's preview
    /// or a block of rendered editing; `None` draws it without plugins.
    fn markdown_view(
        _backend: &Rc<Self>,
        _text: SharedString,
        _workspace: ItemId,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<AnyView> {
        None
    }

    /// Whether rendered editing draws a block, given as its Markdown, with
    /// [`Hooks::markdown_view`], such as a diagram that a plugin renders.
    fn renders_block(_source: &str) -> bool {
        false
    }

    /// Shows new text in a view from [`Hooks::markdown_view`].
    fn update_markdown_view(_view: &AnyView, _text: SharedString, _cx: &mut App) {}

    /// The client's attachments, for saving and opening files that aren't
    /// images; `None` offers neither.
    fn attachment_source(
        _backend: &Rc<Self>,
    ) -> Option<Rc<dyn super::attachments::AttachmentSource>> {
        None
    }

    /// Saves an attachment's contents, which the user agreed to write
    /// without encryption, where the user chooses.
    fn save_attachment(
        _: &mut Workbench<Self>,
        _name: String,
        _content: Vec<u8>,
        _: &mut Window,
        _: &mut Context<Workbench<Self>>,
    ) {
    }

    /// Opens an attachment's contents in another application, or a new
    /// browser tab.
    fn open_attachment(
        _: &mut Workbench<Self>,
        _name: String,
        _content: Vec<u8>,
        _: &mut Window,
        _: &mut Context<Workbench<Self>>,
    ) -> Result<(), String> {
        Err(tr("attachments.unavailable").to_string())
    }

    /// Whether opening an attachment keeps a copy without encryption on the
    /// device for a while, which the confirmation says.
    fn opening_keeps_copy() -> bool {
        false
    }

    /// Saves a file the user exported, such as with a plugin's format,
    /// where the user chooses.
    fn save_file(
        _: &mut Workbench<Self>,
        _name: String,
        _content: Vec<u8>,
        _: &mut Window,
        _: &mut Context<Workbench<Self>>,
    ) {
    }

    /// Asks the user for a file with one of `extensions` to import, such as
    /// with a plugin's format: its name and contents, or `None`.
    fn open_file(
        _: &mut Workbench<Self>,
        _extensions: Vec<String>,
        _: &mut Window,
        _: &mut Context<Workbench<Self>>,
    ) -> super::plugins::ui::FileReply {
        Box::pin(futures::future::ready(None))
    }
}

/// A command of a client, for the command palette: its title, and what it
/// does.
pub type ClientCommand<B> = (
    SharedString,
    Rc<dyn Fn(&mut Workbench<B>, &mut Window, &mut Context<Workbench<B>>)>,
);

pub struct Workbench<B: Hooks> {
    pub backend: Rc<B>,
    pub status: Status,
    pub workspaces: Vec<WorkspaceItem>,
    pub workspace: Option<ItemId>,
    pub documents: Vec<DocumentItem>,
    /// The folder new documents go to.
    pub folder: Option<ItemId>,
    pub editor: Option<Entity<DocumentEditor<B>>>,
    /// What the main area shows when no document is open.
    pub place: Place,
    pub search: Entity<InputState>,
    pub results: Vec<(SearchItem, SharedString)>,
    /// How many changed documents wait to be indexed, as of the last search;
    /// while any do, the search runs again every second.
    pub unindexed: u64,
    research: Option<Task<()>>,
    name: Entity<InputState>,
    creating: Option<Creating>,
    pub focus: FocusHandle,
    /// The state of the client's own panels.
    pub extra: B::Extra,
    /// The open tabs and panes, commands, and the carets of others.
    pub editing: super::tabs::Editing<B>,
    /// The banner shown while forks are not dismissed.
    pub forks: Entity<super::forks::ForkBanner<B>>,
    /// What plugins show: panes, dialogs, and decorations.
    pub plugins: super::plugins::ui::PluginUi,
    /// The language placeholders were last given in, so that choosing
    /// another language, or the web client learning the browser's after the
    /// workbench opened, shows them in it.
    language: Option<crate::i18n::Language>,
    /// In a narrow window, whether the sidebar is shown in place of the
    /// document (WCAG 1.4.10).
    pub sidebar_open: bool,
    /// Where the keyboard is in the sidebar's trees of workspaces and
    /// documents.
    pub workspace_tree: Entity<TreeState>,
    pub document_tree: Entity<TreeState>,
    /// Whether focus waits to land on a control once the lists arrive, as
    /// when the workbench opens after signing in (WCAG 2.4.3).
    land_pending: bool,
    lists_loaded: bool,
    /// How many invitations wait for this account, shown while it has no
    /// workspace.
    waiting_invitations: u32,
    _events: Option<Task<()>>,
    pub subscriptions: Vec<Subscription>,
    /// The request to join the account shown in a dialog, if any: its
    /// hash, and its view while the dialog holds it.
    pub enrollment_prompt: Option<(
        String,
        WeakEntity<super::enrollment::EnrollmentPromptView<B>>,
    )>,
    /// The request whose prompt the user closed without deciding, which is
    /// not shown again; a newer request is.
    dismissed_prompt: Option<String>,
}

impl<B: Hooks> EventEmitter<WorkbenchEvent> for Workbench<B> {}

impl<B: Hooks> Workbench<B> {
    pub fn new(backend: Rc<B>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr("workbench.search")));
        let name = cx.new(|cx| InputState::new(window, cx));
        let subscriptions = vec![
            // Focus that has nowhere to return, as after a dialog opened from
            // a menu closes, lands on a control of the workbench, so that its
            // shortcuts keep working and a screen reader is not left on the
            // window (WCAG 2.4.3).
            cx.on_focus_lost(window, |this, window, cx| {
                this.land_focus(window, cx);
            }),
            cx.subscribe_in(&search, window, |this, _, event, window, cx| match event {
                InputEvent::Change => this.update_results(cx),
                InputEvent::PressEnter { .. } => {
                    if let Some((hit, _)) = this.results.first().cloned() {
                        this.open_hit(&hit, window, cx);
                    }
                }
                _ => {}
            }),
            cx.subscribe_in(&name, window, |this, _, event, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.commit_name(window, cx);
                }
            }),
        ];
        let events = backend.take_events().map(|mut events| {
            cx.spawn_in(window, async move |this, cx| {
                use futures::StreamExt as _;
                while let Some(event) = events.next().await {
                    if this
                        .update_in(cx, |this, window, cx| this.on_event(event, window, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
        });
        let extra = B::extra(window, cx);
        let forks = cx.new(|cx| super::forks::ForkBanner::new(backend.clone(), cx));
        let mut workbench = Self {
            backend,
            status: Status::Connecting,
            workspaces: Vec::new(),
            workspace: None,
            documents: Vec::new(),
            folder: None,
            editor: None,
            place: Place::Nothing,
            search,
            results: Vec::new(),
            unindexed: 0,
            research: None,
            name,
            creating: None,
            focus: cx.focus_handle(),
            extra,
            editing: Default::default(),
            forks,
            plugins: Default::default(),
            language: None,
            sidebar_open: false,
            workspace_tree: cx.new(|cx| TreeState::new(cx)),
            document_tree: cx.new(|cx| TreeState::new(cx)),
            land_pending: true,
            lists_loaded: false,
            waiting_invitations: 0,
            _events: events,
            subscriptions,
            enrollment_prompt: None,
            dismissed_prompt: None,
        };
        workbench.refresh_lists(cx);
        window.focus(&workbench.focus, cx);
        workbench.start_editing(window, cx);
        let this = cx.entity().downgrade();
        super::links::on_document_link(window, cx, move |workspace, item, window, cx| {
            this.update(cx, |this, cx| this.open_item(workspace, item, window, cx))
                .ok();
        });
        super::attachments::register(window, cx);
        workbench
    }

    pub fn backend(&self) -> &Rc<B> {
        &self.backend
    }

    /// Whether this device may change the documents of `workspace`; a
    /// workspace not listed yet counts as editable until the list arrives.
    pub fn can_edit_in(&self, workspace: ItemId) -> bool {
        self.workspaces
            .iter()
            .find(|item| item.workspace == workspace)
            .is_none_or(|item| item.can_edit)
    }

    /// Whether the open document may be changed on this device.
    pub fn can_edit_open(&self, cx: &App) -> bool {
        self.editor
            .as_ref()
            .is_none_or(|editor| editor.read(cx).editable())
    }

    pub fn workspaces(&self) -> &[WorkspaceItem] {
        &self.workspaces
    }

    pub fn selected_workspace(&self) -> Option<ItemId> {
        self.workspace
    }

    pub fn documents(&self) -> &[DocumentItem] {
        &self.documents
    }

    pub fn editor(&self) -> Option<&Entity<DocumentEditor<B>>> {
        self.editor.as_ref()
    }

    /// The titles of the current search results.
    pub fn result_titles(&self) -> Vec<String> {
        self.results
            .iter()
            .map(|(hit, _)| hit.title.clone())
            .collect()
    }

    pub fn search_input(&self) -> &Entity<InputState> {
        &self.search
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    pub fn place(&self) -> Place {
        self.place
    }

    /// Handles what the backend reports.
    pub fn on_event(&mut self, event: BackendEvent, window: &mut Window, cx: &mut Context<Self>) {
        // A fork is reported with a warning and changes (forks.rs).
        if matches!(
            event,
            BackendEvent::Changed { .. } | BackendEvent::Warning(_)
        ) {
            self.forks.update(cx, |banner, cx| banner.refresh(cx));
        }
        match event {
            BackendEvent::Status(status) => {
                if status == Status::SignedOut {
                    cx.emit(WorkbenchEvent::SignInAgain);
                }
                self.status = status;
                cx.notify();
            }
            BackendEvent::Changed {
                ref documents,
                ref workspaces,
                ..
            } => {
                self.refresh_lists(cx);
                self.documents_changed(documents, window, cx);
                self.close_tabs_of_lost_workspaces(workspaces, window, cx);
                B::changed(self, &event, window, cx);
                cx.notify();
            }
            BackendEvent::Warning(message) => crate::shared::workbench::notify(window, message, cx),
            BackendEvent::Rejected(reason) => crate::shared::workbench::notify(
                window,
                tr_with("workbench.rejected", &[("reason", &reason)]),
                cx,
            ),
            BackendEvent::EnrollmentPrompts(prompts) => {
                self.enrollment_prompts(prompts, window, cx);
            }
            BackendEvent::InvitationAccepted { email, .. } => {
                crate::shared::workbench::notify(
                    window,
                    tr_with("members.invited_added", &[("email", &email)]),
                    cx,
                );
                self.refresh_lists(cx);
            }
        }
    }

    /// Shows the first request to join the account in a dialog, as soon as
    /// it arrives and without any action of the user, and closes the dialog
    /// once its request is no longer open (sync, section 11.2). A window in
    /// the background is brought forward, since GPUI has no system
    /// notifications.
    fn enrollment_prompts(
        &mut self,
        prompts: Vec<super::model::EnrollmentPromptItem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use super::enrollment::{EnrollmentPromptView, PromptEvent};
        use super::theme_parts::protected_dialog;
        // The newest request is the one a person is asking with now: an
        // older one may be left by a new device that gave up and asked
        // again, and stays open until it expires (sync, section 11.2).
        let newest = prompts.into_iter().last();
        // The prompt still shown: its dialog holds its view, so a dialog the
        // user closed has let it go.
        let shown = match self.enrollment_prompt.take() {
            Some((request, view)) => match view.upgrade() {
                Some(view) => Some((request, view)),
                None => {
                    self.dismissed_prompt = Some(request);
                    None
                }
            },
            None => None,
        };
        if let Some((request, view)) = shown {
            match &newest {
                // A denial stays, with its offer to sign out everywhere.
                _ if view.read(cx).denied() => {}
                Some(newest) if newest.request == request => {}
                // A newer request takes the place of the one shown.
                Some(newest) => {
                    let newest = newest.clone();
                    let request = newest.request.clone();
                    view.update(cx, |view, cx| view.show(newest, cx));
                    // The emoji of the newer request are read out.
                    let focus = view.read(cx).emoji_focus.clone();
                    window.defer(cx, move |window, cx| window.focus(&focus, cx));
                    self.enrollment_prompt = Some((request, view.downgrade()));
                    if !window.is_window_active() {
                        window.activate_window();
                    }
                    return;
                }
                // Nothing is open any more.
                None => {
                    window.close_dialog(cx);
                    return;
                }
            }
            self.enrollment_prompt = Some((request, view.downgrade()));
            return;
        }
        let Some(prompt) = newest else {
            return;
        };
        if self.dismissed_prompt.as_deref() == Some(prompt.request.as_str()) {
            return;
        }
        let backend = self.backend.clone();
        let workspaces = self.workspaces.clone();
        let emoji_focus = cx.focus_handle().tab_stop(true);
        let view =
            cx.new(|_| EnrollmentPromptView::new(backend, prompt, workspaces, emoji_focus.clone()));
        let subscription = cx.subscribe_in(&view, window, |this, _, event, window, cx| {
            this.enrollment_prompt = None;
            window.close_dialog(cx);
            if let PromptEvent::SignedOutEverywhere = event {
                cx.emit(WorkbenchEvent::SignInAgain);
            }
        });
        self.subscriptions.push(subscription);
        self.enrollment_prompt = Some((view.read(cx).request().to_owned(), view.downgrade()));
        window.open_dialog(
            cx,
            protected_dialog(move |dialog, _, _| {
                dialog
                    .title(tr("enrollment.title"))
                    .w(px(560.))
                    .child(view.clone())
            }),
        );
        // Focus goes to the emoji, which a screen reader then reads out with
        // what to do with them.
        window.defer(cx, move |window, cx| window.focus(&emoji_focus, cx));
        if !window.is_window_active() {
            window.activate_window();
        }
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
            if this
                .workspace
                .is_none_or(|selected| !this.workspaces.iter().any(|w| w.workspace == selected))
            {
                this.workspace = this.workspaces.first().map(|workspace| workspace.workspace);
            }
            match this.workspace {
                Some(workspace) => {
                    let reply = this.backend.documents(workspace);
                    settle(this, cx, reply, move |this, result, cx| {
                        if this.workspace == Some(workspace) {
                            this.documents = result.unwrap_or_default();
                            cx.notify();
                        }
                    });
                }
                None => this.documents.clear(),
            }
            this.update_results(cx);
            cx.notify();
        });
    }

    fn update_results(&mut self, cx: &mut Context<Self>) {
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
                .map(|workspace| (workspace.workspace, workspace_name(workspace)))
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

    pub fn select_workspace(&mut self, workspace: ItemId, cx: &mut Context<Self>) {
        if self.workspace != Some(workspace) {
            self.save_editor(cx);
            self.workspace = Some(workspace);
            self.folder = None;
            self.place = Place::Nothing;
        }
        self.refresh_lists(cx);
    }

    pub fn save_editor(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = &self.editor {
            editor.update(cx, |editor, cx| editor.save_now(cx));
        }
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
            cx.notify();
            return;
        }
        self.save_editor(cx);
        self.place = Place::Nothing;
        self.folder = document.parent;
        self.sidebar_open = false;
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
        if !self.workspaces.iter().any(|w| w.workspace == workspace) {
            crate::shared::workbench::notify(window, tr("links.unavailable"), cx);
            return;
        }
        self.select_workspace(workspace, cx);
        let reply = self.backend.documents(workspace);
        settle_in(self, window, cx, reply, move |this, result, window, cx| {
            if let Ok(documents) = result {
                this.documents = documents;
            }
            if this.documents.iter().any(|d| d.resource == resource) {
                this.open_document(resource, window, cx);
            } else {
                crate::shared::workbench::notify(window, tr("links.unavailable"), cx);
            }
        });
    }

    fn open_hit(&mut self, hit: &SearchItem, window: &mut Window, cx: &mut Context<Self>) {
        self.select_workspace(hit.workspace, cx);
        self.search
            .update(cx, |search, cx| search.set_value("", window, cx));
        self.results.clear();
        let resource = hit.resource;
        let reply = self.backend.documents(hit.workspace);
        settle_in(self, window, cx, reply, move |this, result, window, cx| {
            if let Ok(documents) = result {
                this.documents = documents;
            }
            this.open_document(resource, window, cx);
            if let Some(editor) = &this.editor {
                editor.update(cx, |editor, cx| {
                    editor.body().update(cx, |body, cx| body.focus(window, cx))
                });
            }
        });
    }

    pub fn new_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace else {
            crate::shared::workbench::notify(window, tr("workbench.create_workspace_first"), cx);
            return;
        };
        if !self.can_edit_in(workspace) {
            crate::shared::workbench::notify(window, tr("workbench.read_only_workspace"), cx);
            return;
        }
        let reply = self.backend.create_document(
            workspace,
            String::new(),
            KIND_MARKDOWN.to_owned(),
            self.folder,
        );
        settle_in(
            self,
            window,
            cx,
            reply,
            move |this, result, window, cx| match result {
                Ok(resource) => {
                    let reply = this.backend.documents(workspace);
                    settle_in(this, window, cx, reply, move |this, result, window, cx| {
                        if let Ok(documents) = result {
                            this.documents = documents;
                        }
                        this.open_document(resource, window, cx);
                        if let Some(editor) = &this.editor {
                            editor.update(cx, |editor, cx| editor.focus_title(window, cx));
                        }
                    });
                }
                Err(error) => crate::shared::workbench::notify(window, error, cx),
            },
        );
    }

    pub fn new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace else {
            crate::shared::workbench::notify(window, tr("workbench.create_workspace_first"), cx);
            return;
        };
        if !self.can_edit_in(workspace) {
            crate::shared::workbench::notify(window, tr("workbench.read_only_workspace"), cx);
            return;
        }
        self.ask_name(Creating::Folder, window, cx);
    }

    pub fn new_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_name(Creating::Workspace, window, cx);
    }

    fn ask_name(&mut self, creating: Creating, window: &mut Window, cx: &mut Context<Self>) {
        self.creating = Some(creating);
        self.name.update(cx, |name, cx| {
            name.set_value("", window, cx);
            name.focus(window, cx);
        });
        let (title, label, action) = match creating {
            Creating::Workspace => (
                tr("workbench.new_workspace"),
                tr("workbench.workspace_name"),
                tr("workbench.create_workspace"),
            ),
            Creating::Folder => (
                tr("workbench.new_folder"),
                tr("tree.folder_name"),
                tr("workbench.create_folder"),
            ),
        };
        let name = self.name.clone();
        let this = cx.entity().downgrade();
        window.open_dialog(
            cx,
            dialog_part(move |dialog, _, _| {
                let this = this.clone();
                // The dialog's own confirmation runs the creation, which closes
                // the dialog once it succeeds and keeps it open with the name
                // otherwise.
                dialog
                    .title(title.clone())
                    .w(px(420.))
                    .on_ok(move |_, window, cx| {
                        this.update(cx, |this, cx| this.commit_name(window, cx))
                            .ok();
                        false
                    })
                    .child(
                        v_flex()
                            .gap_2()
                            .child(Label::new(label.clone()).text_sm())
                            .child(Input::new(&name).id("name-input").aria_label(label.clone())),
                    )
                    .footer(
                        DialogFooter::new()
                            .child(
                                DialogClose::new()
                                    .trigger(|button| button.label(tr("common.cancel"))),
                            )
                            .child(DialogAction::new().child(
                                Button::new("create-named").primary().label(action.clone()),
                            )),
                    )
            }),
        );
    }

    fn commit_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(creating) = self.creating else {
            return;
        };
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            crate::shared::workbench::notify(window, tr("workbench.enter_name"), cx);
            return;
        }
        // Enter both confirms the dialog and submits its field: the second
        // finds nothing being created and does nothing.
        self.creating = None;
        let reply = match creating {
            Creating::Workspace => self.backend.create_workspace(name),
            Creating::Folder => {
                let Some(workspace) = self.workspace else {
                    return;
                };
                self.backend
                    .create_document(workspace, name, KIND_FOLDER.to_owned(), self.folder)
            }
        };
        settle_in(
            self,
            window,
            cx,
            reply,
            move |this, result, window, cx| match result {
                Ok(created) => {
                    match creating {
                        Creating::Workspace => {
                            this.workspace = Some(created);
                            this.editor = None;
                            this.folder = None;
                            this.place = Place::Nothing;
                        }
                        Creating::Folder => this.folder = Some(created),
                    }
                    window.close_dialog(cx);
                    // Focus goes to what was created, in its tree (WCAG
                    // 2.4.3), rather than to the window.
                    let tree = match creating {
                        Creating::Workspace => this.workspace_tree.clone(),
                        Creating::Folder => this.document_tree.clone(),
                    };
                    tree.update(cx, |tree, _| tree.cursor = Some(created));
                    let focus = tree.read(cx).focus.clone();
                    window.focus(&focus, cx);
                    this.refresh_lists(cx);
                }
                Err(error) => {
                    // The dialog stays open with the name, to try again.
                    this.creating = Some(creating);
                    crate::shared::workbench::notify(window, error, cx);
                }
            },
        );
    }

    fn confirm_sign_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let server = self.backend.label();
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            alert_part(move |alert, _, _| {
                let this = this.clone();
                alert
                    .title(tr_with("workbench.sign_out_title", &[("server", &server)]))
                    .description(tr("workbench.sign_out_hint"))
                    .confirm()
                    .ok_text(tr("workbench.sign_out"))
                    .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                    .on_ok(move |_, _, cx| {
                        this.update(cx, |_, cx| cx.emit(WorkbenchEvent::SignedOut))
                            .ok();
                        true
                    })
            }),
        );
    }

    fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |search, cx| search.focus(window, cx));
    }

    /// The name to show for a workspace.
    pub fn workspace_name(&self, workspace: ItemId) -> SharedString {
        self.workspaces
            .iter()
            .find(|summary| summary.workspace == workspace)
            .map(workspace_name)
            .unwrap_or_default()
    }

    /// The rows of the document tree beneath `parent`, each followed by
    /// the rows inside it: folders first, then documents.
    fn tree(
        &self,
        parent: Option<ItemId>,
        selected: Option<ItemId>,
        depth: usize,
        rows: &mut Vec<TreeRow>,
    ) {
        if depth > 32 {
            return;
        }
        let mut entries: Vec<&DocumentItem> = self
            .documents
            .iter()
            .filter(|document| document.parent == parent)
            .collect();
        entries.sort_by_key(|document| !document.is_folder());
        for document in entries {
            let folder = document.is_folder();
            let resource = document.resource;
            let active = if folder {
                self.folder == Some(resource) && selected.is_none()
            } else {
                selected == Some(resource)
            };
            let part = PartName::new("tree-item")
                .attribute("kind", if folder { "folder" } else { "document" })
                .state(States::SELECTED, active);
            rows.push(TreeRow {
                id: resource,
                parent,
                title: display_title(&document.title).into(),
                icon: if folder {
                    IconName::Folder
                } else {
                    IconName::FileText
                },
                folder,
                selected: active,
                theme: Some(within(&chain(&["window", "sidebar", "tree"]), part)),
                detail: None,
            });
            if folder {
                self.tree(Some(resource), selected, depth + 1, rows);
            }
        }
    }

    /// Puts focus on a control where a person can go on: the open
    /// document's text, else the tree of documents, else the workspaces,
    /// else search, so that it is never left on the window alone (WCAG
    /// 2.4.3).
    pub fn land_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.land_pending = false;
        if let Some(editor) = &self.editor {
            let body = editor.read(cx).body().clone();
            body.update(cx, |body, cx| body.focus(window, cx));
        } else if !self.documents.is_empty() && self.workspace.is_some() {
            window.focus(&self.document_tree.read(cx).focus.clone(), cx);
        } else if !self.workspaces.is_empty() {
            window.focus(&self.workspace_tree.read(cx).focus.clone(), cx);
        } else {
            self.search
                .update(cx, |search, cx| search.focus(window, cx));
        }
    }

    fn render_sidebar(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let selected_document = self
            .editor
            .as_ref()
            .map(|editor| editor.read(cx).resource());
        let workspace_rows: Vec<TreeRow> = self
            .workspaces
            .iter()
            .map(|workspace| TreeRow {
                id: workspace.workspace,
                parent: None,
                title: workspace_name(workspace),
                icon: IconName::Inbox,
                folder: false,
                selected: self.workspace == Some(workspace.workspace),
                theme: None,
                detail: workspace.pending.then(|| tr("workbench.not_synced")),
            })
            .collect();
        let mut tree = Vec::new();
        self.tree(None, selected_document, 0, &mut tree);

        let new_workspace = {
            let this = this.clone();
            move |_: &mut Window, _: &mut App| {
                let this = this.clone();
                Button::new("new-workspace")
                    .ghost()
                    .small()
                    .icon(IconName::Plus)
                    .tooltip(tr("workbench.new_workspace"))
                    .accessibility_label(tr("workbench.new_workspace"))
                    .on_click(move |_, window, cx| {
                        this.update(cx, |this, cx| this.new_workspace(window, cx))
                            .ok();
                    })
            }
        };
        // The frequent command stays visible; the others for the workspace
        // are in its menu.
        let editable = self
            .workspace
            .is_none_or(|workspace| self.can_edit_in(workspace));
        let document_actions = {
            let this = this.clone();
            move |_: &mut Window, _: &mut App| {
                let (menu, document) = (this.clone(), this.clone());
                h_flex()
                    .gap_1()
                    // Where documents can't be changed, none are created.
                    .when(editable, |this| {
                        this.child(
                            Button::new("new-document")
                                .ghost()
                                .small()
                                .icon(IconName::Plus)
                                .tooltip_with_action(
                                    tr("workbench.new_document"),
                                    &NewDocument,
                                    None,
                                )
                                .accessibility_label(tr("workbench.new_document"))
                                .on_click(move |_, window, cx| {
                                    document
                                        .update(cx, |this, cx| this.new_document(window, cx))
                                        .ok();
                                }),
                        )
                    })
                    .child(
                        Button::new("workspace-menu")
                            .ghost()
                            .small()
                            .icon(IconName::Ellipsis)
                            .tooltip(tr("workbench.workspace_menu"))
                            .accessibility_label(tr("workbench.workspace_menu"))
                            .dropdown_menu(move |popup, window, cx| {
                                let folder = menu.clone();
                                let popup = if editable {
                                    popup.item(
                                        PopupMenuItem::new(tr("workbench.new_folder")).on_click(
                                            move |_, window, cx| {
                                                folder
                                                    .update(cx, |this, cx| {
                                                        this.new_folder(window, cx)
                                                    })
                                                    .ok();
                                            },
                                        ),
                                    )
                                } else {
                                    popup
                                };
                                B::workspace_menu(&menu, popup, window, cx)
                            }),
                    )
            }
        };

        let mut sidebar = Sidebar::new("sidebar")
            // 16 rem, so that it grows with the text instead of cutting its
            // headings short (WCAG 1.4.4).
            .w(window.rem_size() * 16.)
            .themed(&chain(&["window", "sidebar"]), cx)
            .header(
                div()
                    .w_full()
                    .themed(&chain(&["window", "sidebar", "sidebar-header"]), cx)
                    .child(
                        Input::new(&self.search)
                            .id("search")
                            .small()
                            .cleanable(true)
                            .prefix(Icon::new(IconName::Search).small())
                            .aria_label(tr("workbench.search")),
                    ),
            )
            .child(
                SidebarGroup::new(tr("workbench.workspaces"))
                    .suffix(new_workspace)
                    .child({
                        let this = this.clone();
                        KeyboardTree::new(
                            "workspaces-tree",
                            tr("workbench.workspaces"),
                            &self.workspace_tree,
                            workspace_rows,
                            chain(&["window", "sidebar", "workspace-switcher"]),
                            move |id, _, cx| {
                                this.update(cx, |this, cx| this.select_workspace(id, cx))
                                    .ok();
                            },
                        )
                    }),
            );
        if self.workspace.is_some() {
            sidebar = sidebar.child(
                SidebarGroup::new(tr("workbench.documents"))
                    .suffix(document_actions)
                    .child({
                        let this = this.clone();
                        KeyboardTree::new(
                            "documents-tree",
                            tr("workbench.documents"),
                            &self.document_tree,
                            tree,
                            chain(&["window", "sidebar", "tree"]),
                            move |resource, window, cx| {
                                this.update(cx, |this, cx| {
                                    this.open_document(resource, window, cx)
                                })
                                .ok();
                            },
                        )
                    }),
            );
        }
        // A theme's image is drawn behind the sidebar (themes section 7).
        match area_layer(&chain(&["window", "sidebar"]), window, cx) {
            Some(layer) => div()
                .relative()
                .h_full()
                .flex_none()
                .child(layer)
                .child(sidebar)
                .into_any_element(),
            None => sidebar.into_any_element(),
        }
    }

    fn render_main(&self, cx: &mut Context<Self>) -> AnyElement {
        let query = self.search.read(cx).value();
        if !query.trim().is_empty() {
            return self.render_results(cx);
        }
        if self.place == Place::Nothing && self.editing.layout.active_tab().is_some() {
            let content = B::document_content(self, self.render_panes(cx), cx);
            return v_flex()
                .size_full()
                .child(div().flex_1().min_h_0().child(content))
                .into_any_element();
        }
        if self.place != Place::Nothing
            && let Some(view) = B::place_view(self, cx)
        {
            return view;
        }
        let this = cx.entity().downgrade();
        let (title, description, button): (
            SharedString,
            SharedString,
            Option<(SharedString, bool)>,
        ) = if self.workspaces.is_empty() {
            (
                tr("workbench.no_workspaces"),
                if self.waiting_invitations > 0 {
                    tr("workbench.invited_hint")
                } else {
                    tr("workbench.no_workspaces_hint")
                },
                Some((tr("workbench.new_workspace"), true)),
            )
        } else if self.documents.is_empty() {
            (
                tr("workbench.no_documents"),
                tr("workbench.no_documents_hint"),
                Some((tr("workbench.new_document"), false)),
            )
        } else {
            (
                tr("workbench.select_document"),
                tr("workbench.select_document_hint"),
                None,
            )
        };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .child(
                Label::new(title)
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                div()
                    .id("empty-hint")
                    .role(Role::Status)
                    .aria_label(description.clone())
                    .test_support()
                    .child(Label::new(description).text_color(cx.theme().muted_foreground)),
            )
            .when_some(button, |this_element, (label, workspace)| {
                this_element.child(
                    Button::new("empty-action")
                        .label(label)
                        .icon(IconName::Plus)
                        .on_click(move |_, window, cx| {
                            this.update(cx, |this, cx| {
                                if workspace {
                                    this.new_workspace(window, cx)
                                } else {
                                    this.new_document(window, cx)
                                }
                            })
                            .ok();
                        }),
                )
            })
            .into_any_element()
    }

    fn render_results(&self, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let count = self.results.len();
        v_flex()
            .id("search-results")
            .size_full()
            .p_4()
            .gap_1()
            .overflow_y_scroll()
            .child(
                Label::new(match count {
                    0 => tr("workbench.no_matches").to_string(),
                    n => crate::i18n::count("count.documents", n),
                })
                .text_sm()
                .text_color(cx.theme().muted_foreground),
            )
            .when(self.unindexed > 0, |results| {
                let text = crate::i18n::count("search.indexing", self.unindexed as usize);
                results.child(
                    div()
                        .id("search-indexing")
                        .role(Role::Status)
                        .aria_label(SharedString::from(text.clone()))
                        .test_support()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(text),
                )
            })
            .children(
                self.results
                    .iter()
                    .enumerate()
                    .map(|(index, (hit, workspace))| {
                        let hit = hit.clone();
                        let this = this.clone();
                        let title = display_title(&hit.title);
                        list_row(
                            ("search-result", index),
                            Some(IconName::FileText),
                            title,
                            Some(workspace.clone()),
                            cx,
                        )
                        .on_click(move |_, window, cx| {
                            this.update(cx, |this, cx| this.open_hit(&hit, window, cx))
                                .ok();
                        })
                    }),
            )
            .into_any_element()
    }

    fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (icon, text) = match &self.status {
            Status::Connecting => (IconName::LoaderCircle, tr("status.connecting").to_string()),
            Status::Online => (IconName::CircleCheck, tr("status.synced").to_string()),
            Status::Offline(_) => (IconName::TriangleAlert, tr("status.offline").to_string()),
            Status::SignedOut => (IconName::CircleAlert, tr("status.signed_out").to_string()),
        };
        h_flex()
            .id("status-bar")
            .flex_wrap()
            .px_3()
            .py_1()
            .gap_2()
            .items_center()
            .border_t_1()
            .border_color(cx.theme().border)
            // The same size as the labels of the buttons beside it.
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .themed(&chain(&["window", "status-bar"]), cx)
            .child(Icon::new(icon).small())
            // The status is drawn by its live region, which announces its
            // changes (WCAG 4.1.3) and is its one node, so that a reader
            // moving through the window meets it once. The element around
            // it has no role; it names the status for tests.
            .child(
                div()
                    .id("sync-status")
                    .aria_label(text.clone())
                    .test_support()
                    .flex_1()
                    .min_w(px(120.))
                    // A long state, such as offline, wraps rather than
                    // hiding its end in a narrow window.
                    .child(gpui_kit::component::live_region::LiveRegion::new(
                        "sync-announcement",
                        text,
                    )),
            )
            .children(B::status_actions(self, cx))
            .child(self.render_account_menu(cx))
            .child(
                Button::new("show-commands")
                    .ghost()
                    .small()
                    .icon(IconName::SquareTerminal)
                    .tooltip(tr("workbench.all_commands"))
                    .accessibility_label(tr("workbench.all_commands"))
                    .on_click(cx.listener(|this, _, window, cx| this.show_palette(window, cx))),
            )
    }
}

impl<B: Hooks> Workbench<B> {
    /// The menu of the signed-in account, named by its server: the client's
    /// account commands, the keyboard shortcuts, and signing out.
    fn render_account_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let server = self.backend.label();
        let host = server_host(&server);
        Button::new("account-menu")
            .ghost()
            .small()
            .icon(IconName::CircleUser)
            .label(tr("account.title"))
            .tooltip(server.clone())
            .accessibility_label(tr_with("workbench.account_menu", &[("server", &server)]))
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |popup, window, cx| {
                let (shortcuts, sign_out) = (this.clone(), this.clone());
                // The server the account is on heads the menu.
                let popup = popup.label(tr_with("workbench.signed_in_to", &[("server", &host)]));
                B::account_menu(&this, popup, window, cx)
                    .item(
                        PopupMenuItem::new(tr("workbench.keyboard_shortcuts")).on_click(
                            move |_, window, cx| {
                                shortcuts
                                    .update(cx, |this, cx| this.show_shortcuts(window, cx))
                                    .ok();
                            },
                        ),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::new(tr("workbench.sign_out_ellipsis")).on_click(
                            move |_, window, cx| {
                                sign_out
                                    .update(cx, |this, cx| this.confirm_sign_out(window, cx))
                                    .ok();
                            },
                        ),
                    )
            })
    }
}

/// The part of a server's address to show in the status bar: its host and
/// port, without the scheme.
pub fn server_host(server: &str) -> SharedString {
    let rest = server.split_once("://").map_or(server, |(_, rest)| rest);
    rest.trim_end_matches('/').to_owned().into()
}

/// The name to show for a workspace.
pub fn workspace_name(workspace: &WorkspaceItem) -> SharedString {
    workspace
        .name
        .clone()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| tr("common.unnamed_workspace").to_string())
        .into()
}

impl<B: Hooks> Focusable for Workbench<B> {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl<B: Hooks> Render for Workbench<B> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Once the lists arrive, focus moves from the window to a control
        // (WCAG 2.4.3), unless something took it meanwhile.
        if self.land_pending && self.lists_loaded {
            if self.focus.is_focused(window) {
                self.land_focus(window, cx);
            } else {
                self.land_pending = false;
            }
        }
        let language = crate::i18n::current();
        if self.language != Some(language) {
            self.language = Some(language);
            self.search.update(cx, |search, cx| {
                search.set_placeholder(tr("workbench.search"), window, cx)
            });
        }
        // The theme's own colors again, once no protected surface is shown.
        super::theme_parts::release_protected_controls(window, cx);
        let element = v_flex()
            .id("workbench")
            .track_focus(&self.focus)
            .key_context("Workbench")
            .on_action(
                cx.listener(|this, _: &NewDocument, window, cx| this.new_document(window, cx)),
            )
            .on_action(cx.listener(|this, _: &NewFolder, window, cx| this.new_folder(window, cx)))
            .on_action(
                cx.listener(|this, _: &NewWorkspace, window, cx| this.new_workspace(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &FocusSearch, window, cx| this.focus_search(window, cx)),
            );
        // In a window narrower than 48 rem, the sidebar's 16 and 32 for the
        // document, as at 320 CSS pixels or with text at 200%, the sidebar
        // and the document take turns (WCAG 1.4.10, 1.4.4).
        let narrow = window.bounds().size.width < window.rem_size() * 48.;
        let main = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(announcer(cx))
            .child(div().flex_1().min_h_0().child(self.render_main(cx)))
            .child(self.render_status(cx));
        let element = B::actions(element, cx)
            .size_full()
            .relative()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .themed(&chain(&["window"]), cx)
            .children(area_layer(&chain(&["window"]), window, cx))
            // The warning that history has forked spans the window above
            // everything else, which the window's own rules cannot rearrange,
            // so that no other part can squeeze or cover it (themes section 8).
            .child(self.forks.clone());
        if !narrow {
            return element.child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.render_sidebar(window, cx))
                    .child(main),
            );
        }
        let open = self.sidebar_open;
        element.child(
            v_flex()
                .w_full()
                .child(
                    h_flex()
                        .px_2()
                        .py_1()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(
                            Button::new("toggle-sidebar")
                                .ghost()
                                .small()
                                .icon(if open {
                                    IconName::ChevronLeft
                                } else {
                                    IconName::PanelLeftOpen
                                })
                                .label(if open {
                                    tr("workbench.back_to_document")
                                } else {
                                    tr("workbench.documents")
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.sidebar_open = !this.sidebar_open;
                                    cx.notify();
                                })),
                        ),
                )
                .child(if open {
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(self.render_sidebar(window, cx))
                        .into_any_element()
                } else {
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .flex()
                        .child(main)
                        .into_any_element()
                })
                .flex_1()
                .min_h_0(),
        )
    }
}

/// The message a notification showed last, and how many have been shown,
/// for the live region that announces them (WCAG 4.1.3).
#[derive(Default)]
struct Announcement(SharedString, u64);

impl Global for Announcement {}

/// Shows a message in a notification and announces it to assistive
/// technology, which GPUI Kit's notifications do not do themselves.
pub fn notify(window: &mut Window, message: impl Into<SharedString>, cx: &mut App) {
    let message = message.into();
    window.push_notification(message.clone(), cx);
    let shown = cx.try_global::<Announcement>().map_or(0, |last| last.1) + 1;
    cx.set_global(Announcement(message, shown));
}

/// The live region that announces the last notification; each one has its
/// own node, so that a message shown again is announced again.
pub fn announcer(cx: &App) -> AnyElement {
    let (text, shown) = cx
        .try_global::<Announcement>()
        .map(|last| (last.0.clone(), last.1))
        .unwrap_or_default();
    // Before the first notification there is nothing to announce, and no
    // empty status for a reader to meet.
    if text.is_empty() {
        return div().into_any_element();
    }
    gpui_kit::component::live_region::LiveRegion::new(
        ElementId::NamedInteger("announcement".into(), shown),
        text,
    )
    .absolute()
    .size_0()
    .overflow_hidden()
    .into_any_element()
}

/// A row of a list the user picks from, such as search results or members:
/// a quiet full-width button whose content starts at the leading edge, with
/// an optional icon and a muted detail at the trailing edge. Its accessible
/// name carries both texts.
pub fn list_row(
    id: impl Into<ElementId>,
    icon: Option<IconName>,
    label: impl Into<SharedString>,
    detail: Option<SharedString>,
    cx: &App,
) -> Button {
    let label: SharedString = label.into();
    let name: SharedString = match &detail {
        Some(detail) => format!("{label}, {detail}").into(),
        None => label.clone(),
    };
    let muted = cx.theme().muted_foreground;
    Button::new(id)
        .ghost()
        .w_full()
        .accessibility_label(name)
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .items_center()
                .when_some(icon, |this, icon| {
                    this.child(Icon::new(icon).small().text_color(muted))
                })
                .child(div().flex_1().min_w_0().truncate().child(label))
                .when_some(detail, |this, detail| {
                    this.child(div().flex_none().text_xs().text_color(muted).child(detail))
                }),
        )
}

/// A segmented control: a group of mutually exclusive choices drawn as one
/// track, such as the language or the appearance, or a pane's view. Add
/// the choices with [`segment`].
pub fn segmented(id: impl Into<ElementId>, label: SharedString, cx: &App) -> Stateful<Div> {
    h_flex()
        .id(id)
        .role(Role::Group)
        .aria_label(label)
        .flex_wrap()
        .gap_0p5()
        .p_0p5()
        .rounded(cx.theme().radius)
        .bg(cx.theme().muted)
}

/// One choice of a [`segmented`] control.
pub fn segment(id: impl Into<ElementId>, label: impl Into<SharedString>, selected: bool) -> Button {
    use gpui_kit::component::Selectable as _;
    Button::new(id)
        .ghost()
        .small()
        .label(label.into())
        .selected(selected)
        .toggled(selected)
}

/// The heading of a section of a panel, sheet, or screen, which assistive
/// technology lists and navigates by (WCAG 1.3.1, 2.4.6).
pub fn section_heading(id: &'static str, text: SharedString) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Heading)
        .aria_level(2)
        .aria_label(text.clone())
        .font_weight(FontWeight::SEMIBOLD)
        .child(Label::new(text))
}
