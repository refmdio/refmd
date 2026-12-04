//! The main window of a signed-in account: workspaces and their documents in
//! the sidebar, the open document beside them, and search across documents.

use std::collections::BTreeMap;
use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogClose, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::sidebar::{Sidebar, SidebarGroup, SidebarMenu, SidebarMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_engine::document::{KIND_FOLDER, KIND_MARKDOWN};
use refmd_engine::session::{SessionEvent, SyncStatus};
use refmd_engine::{Changes, DocumentSummary, Id, SearchHit, WorkspaceSummary};

use super::account::AccountPanel;
use super::backend::{Backend, describe, now};
use super::editor::{DocumentEditor, EditorEvent};
use super::members::{MembersEvent, MembersPanel};
use super::preview::Preview;
use crate::{FocusSearch, NewDocument, NewFolder, NewWorkspace, TogglePreview};

mod tree_views;
pub use tree_views::Place;

pub enum WorkbenchEvent {
    /// The user signed out; the window returns to the sign-in screen.
    SignedOut,
    /// The sign-in expired; the user must sign in again.
    SignInAgain,
}

/// What the name dialog creates.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Creating {
    Workspace,
    Folder,
}

pub struct Workbench {
    backend: Rc<Backend>,
    status: SyncStatus,
    workspaces: Vec<WorkspaceSummary>,
    workspace: Option<Id>,
    documents: Vec<DocumentSummary>,
    /// The folder new documents go to.
    folder: Option<Id>,
    editor: Option<Entity<DocumentEditor>>,
    /// What the main area shows when no document is open.
    place: Place,
    /// The preview of the open document, while it is shown.
    preview: Option<Entity<Preview>>,
    share: Option<Entity<super::share::SharePanel>>,
    history: Option<Entity<super::history::HistoryPanel>>,
    /// The comments beside the open document, while they are shown.
    comments: Option<Entity<super::comments::CommentsPanel>>,
    folder_name: Entity<InputState>,
    search: Entity<InputState>,
    results: Vec<(SearchHit, SharedString)>,
    name: Entity<InputState>,
    creating: Option<Creating>,
    account: Option<Entity<AccountPanel>>,
    members: Option<Entity<MembersPanel>>,
    focus: FocusHandle,
    _events: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<WorkbenchEvent> for Workbench {}

impl Workbench {
    pub fn new(backend: Rc<Backend>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search documents"));
        let name = cx.new(|cx| InputState::new(window, cx));
        let folder_name = cx.new(|cx| InputState::new(window, cx));
        let subscriptions = vec![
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
            cx.subscribe_in(&folder_name, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    this.rename_folder(window, cx);
                }
            }),
        ];
        let events = backend.take_session_events().map(|mut events| {
            cx.spawn_in(window, async move |this, cx| {
                while let Some(event) = events.recv().await {
                    if this
                        .update_in(cx, |this, window, cx| {
                            this.on_session_event(event, window, cx)
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
        });
        let mut workbench = Self {
            backend,
            status: SyncStatus::Connecting,
            workspaces: Vec::new(),
            workspace: None,
            documents: Vec::new(),
            folder: None,
            editor: None,
            place: Place::Nothing,
            preview: None,
            share: None,
            comments: None,
            history: None,
            folder_name,
            search,
            results: Vec::new(),
            name,
            creating: None,
            account: None,
            members: None,
            focus: cx.focus_handle(),
            _events: events,
            _subscriptions: subscriptions,
        };
        workbench.refresh_lists(cx);
        window.focus(&workbench.focus, cx);
        workbench
    }

    pub fn backend(&self) -> &Rc<Backend> {
        &self.backend
    }

    pub fn workspaces(&self) -> &[WorkspaceSummary] {
        &self.workspaces
    }

    pub fn selected_workspace(&self) -> Option<Id> {
        self.workspace
    }

    pub fn documents(&self) -> &[DocumentSummary] {
        &self.documents
    }

    pub fn editor(&self) -> Option<&Entity<DocumentEditor>> {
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

    pub fn status(&self) -> &SyncStatus {
        &self.status
    }

    fn on_session_event(
        &mut self,
        event: SessionEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SessionEvent::Status(status) => {
                if status == SyncStatus::SignedOut {
                    cx.emit(WorkbenchEvent::SignInAgain);
                }
                self.status = status;
                cx.notify();
            }
            SessionEvent::Changed(changes) => self.apply_changes(&changes, window, cx),
            SessionEvent::Enrollment(_) | SessionEvent::CaughtUp => {}
            SessionEvent::Warning(message) => window.push_notification(message, cx),
            SessionEvent::InvitationAccepted(invitation) => {
                self.prompt_invitation(invitation, window, cx)
            }
            SessionEvent::Rejected(reason) => {
                window.push_notification(
                    format!("The server didn't accept a change ({reason}). It was not saved."),
                    cx,
                );
            }
        }
    }

    /// Refreshes what changes affect.
    pub fn apply_changes(
        &mut self,
        changes: &Changes,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.refresh_lists(cx);
        if (changes.account_messages || !changes.accounts.is_empty())
            && let Some(account) = &self.account
        {
            account.update(cx, |panel, cx| panel.refresh(cx));
        }
        if let Some(members) = &self.members
            && changes.workspaces.contains(&members.read(cx).workspace())
        {
            members.update(cx, |panel, cx| panel.refresh(cx));
        }
        if let Some(editor) = &self.editor {
            let open = {
                let editor = editor.read(cx);
                (editor.workspace(), editor.resource())
            };
            if changes.documents.contains(&open) {
                editor.update(cx, |editor, cx| editor.refresh(window, cx));
                if let Some(preview) = &self.preview {
                    let text = editor.read(cx).body().read(cx).value();
                    preview.update(cx, |preview, cx| preview.set_text(text, cx));
                }
                if let Some(comments) = &self.comments {
                    comments.update(cx, |comments, cx| comments.refresh(cx));
                }
            }
        }
        cx.notify();
    }

    /// Reads the workspace and document lists from the engine again.
    pub fn refresh_lists(&mut self, cx: &mut Context<Self>) {
        let engine = self.backend.engine();
        self.workspaces = engine.workspaces().unwrap_or_default();
        if self
            .workspace
            .is_none_or(|selected| !self.workspaces.iter().any(|w| w.workspace == selected))
        {
            self.workspace = self.workspaces.first().map(|workspace| workspace.workspace);
        }
        self.documents = self
            .workspace
            .and_then(|workspace| engine.documents(workspace).ok())
            .unwrap_or_default();
        drop(engine);
        self.update_results(cx);
        cx.notify();
    }

    fn update_results(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_owned();
        if query.is_empty() {
            self.results.clear();
        } else {
            let names: BTreeMap<Id, SharedString> = self
                .workspaces
                .iter()
                .map(|workspace| (workspace.workspace, workspace_name(workspace)))
                .collect();
            let hits = self.backend.engine().search(&query).unwrap_or_default();
            self.results = hits
                .into_iter()
                .map(|hit| {
                    let name = names.get(&hit.workspace).cloned().unwrap_or_default();
                    (hit, name)
                })
                .collect();
        }
        cx.notify();
    }

    pub fn select_workspace(&mut self, workspace: Id, cx: &mut Context<Self>) {
        if self.workspace != Some(workspace) {
            self.save_editor(cx);
            self.workspace = Some(workspace);
            self.folder = None;
            self.editor = None;
            self.place = Place::Nothing;
        }
        self.refresh_lists(cx);
    }

    fn save_editor(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = &self.editor {
            editor.update(cx, |editor, cx| editor.save_now(cx));
        }
    }

    pub fn open_document(&mut self, resource: Id, window: &mut Window, cx: &mut Context<Self>) {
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
        if document.kind == KIND_FOLDER {
            self.show_folder(resource, window, cx);
            return;
        }
        self.save_editor(cx);
        self.place = Place::Nothing;
        self.preview = None;
        self.comments = None;
        self.folder = document.parent;
        let backend = self.backend.clone();
        let editor = cx.new(|cx| {
            DocumentEditor::new(backend, workspace, resource, &document.title, window, cx)
        });
        let subscription =
            cx.subscribe_in(&editor, window, |this, _, event, window, cx| match event {
                EditorEvent::Saved => this.refresh_lists(cx),
                EditorEvent::Failed(message) => window.push_notification(message.clone(), cx),
            });
        self._subscriptions.push(subscription);
        self.editor = Some(editor);
        cx.notify();
    }

    fn open_hit(&mut self, hit: &SearchHit, window: &mut Window, cx: &mut Context<Self>) {
        self.select_workspace(hit.workspace, cx);
        self.search
            .update(cx, |search, cx| search.set_value("", window, cx));
        self.results.clear();
        self.open_document(hit.resource, window, cx);
        if let Some(editor) = &self.editor {
            editor.update(cx, |editor, cx| {
                editor.body().update(cx, |body, cx| body.focus(window, cx))
            });
        }
    }

    pub fn new_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace else {
            window.push_notification("Create a workspace first.", cx);
            return;
        };
        let created =
            self.backend
                .engine()
                .create_document(workspace, "", KIND_MARKDOWN, self.folder, now());
        match created {
            Ok(resource) => {
                self.backend.changed();
                self.refresh_lists(cx);
                self.open_document(resource, window, cx);
                if let Some(editor) = &self.editor {
                    editor.update(cx, |editor, cx| editor.focus_title(window, cx));
                }
            }
            Err(error) => window.push_notification(describe(&error), cx),
        }
    }

    pub fn new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.is_none() {
            window.push_notification("Create a workspace first.", cx);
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
            Creating::Workspace => ("New Workspace", "Workspace name", "Create Workspace"),
            Creating::Folder => ("New Folder", "Folder name", "Create Folder"),
        };
        let name = self.name.clone();
        let this = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let this = this.clone();
            dialog
                .title(title)
                .w(px(420.))
                .child(
                    v_flex()
                        .gap_2()
                        .child(Label::new(label))
                        .child(Input::new(&name).id("name-input").aria_label(label)),
                )
                .footer(
                    DialogFooter::new()
                        .child(DialogClose::new().trigger(|button| button.label("Cancel")))
                        .child(
                            Button::new("create-named")
                                .primary()
                                .label(action)
                                .on_click(move |_, window, cx| {
                                    this.update(cx, |this, cx| this.commit_name(window, cx))
                                        .ok();
                                }),
                        ),
                )
        });
    }

    fn commit_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(creating) = self.creating else {
            return;
        };
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            window.push_notification("Enter a name.", cx);
            return;
        }
        let result = match creating {
            Creating::Workspace => {
                self.backend
                    .engine()
                    .create_workspace(&name, now())
                    .map(|workspace| {
                        self.workspace = Some(workspace);
                        self.editor = None;
                        self.folder = None;
                    })
            }
            Creating::Folder => {
                let workspace = self.workspace.expect("a workspace is selected");
                self.backend
                    .engine()
                    .create_document(workspace, &name, KIND_FOLDER, self.folder, now())
                    .map(|folder| self.folder = Some(folder))
            }
        };
        match result {
            Ok(()) => {
                self.creating = None;
                window.close_dialog(cx);
                window.focus(&self.focus, cx);
                self.backend.changed();
                self.refresh_lists(cx);
            }
            Err(error) => window.push_notification(describe(&error), cx),
        }
    }

    fn confirm_sign_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let server = self.backend.label().to_owned();
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .title(format!("Sign out of {server}?"))
                .description(
                    "This device's copy of your notes and its keys are deleted. Changes not yet sent are lost.",
                )
                .confirm()
                .ok_text("Sign Out")
                .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    this.update(cx, |_, cx| cx.emit(WorkbenchEvent::SignedOut)).ok();
                    true
                })
        });
    }

    /// Asks whether to add an invited address's new account, after the
    /// member compared its safety number; "Not Now" leaves it waiting in the
    /// members sheet.
    pub fn prompt_invitation(
        &mut self,
        invitation: refmd_engine::AcceptedInvitation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let code = self
            .backend
            .engine()
            .safety_number(invitation.account)
            .unwrap_or_else(|| "unavailable".to_owned());
        let workspace = self
            .workspaces
            .iter()
            .find(|summary| summary.workspace == invitation.workspace)
            .map(workspace_name)
            .unwrap_or_default();
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            let invitation = invitation.clone();
            alert
                .title(format!("{} joined RefMD", invitation.email))
                .description(format!(
                    "Add them to {workspace}? First compare this safety number with them in person or on a call: {code}"
                ))
                .confirm()
                .ok_text("Add to Workspace")
                .cancel_text("Not Now")
                .on_ok(move |_, window, cx| {
                    let invitation = invitation.clone();
                    this.update(cx, |this, cx| {
                        let result = this.backend.engine().settle_invitation(&invitation, true, now());
                        match result {
                            Ok(()) => {
                                this.backend.changed();
                                this.refresh_lists(cx);
                            }
                            Err(error) => window.push_notification(describe(&error), cx),
                        }
                    })
                    .ok();
                    true
                })
        });
    }

    /// The members panel, once opened.
    pub fn members_panel(&self) -> Option<&Entity<MembersPanel>> {
        self.members.as_ref()
    }

    /// Opens the members sheet of the selected workspace.
    pub fn open_members(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace else {
            return;
        };
        let reuse = self
            .members
            .as_ref()
            .filter(|panel| panel.read(cx).workspace() == workspace)
            .cloned();
        let panel = match reuse {
            Some(panel) => panel,
            None => {
                let backend = self.backend.clone();
                let panel = cx.new(|cx| MembersPanel::new(backend, workspace, window, cx));
                let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
                    let MembersEvent::Left = event;
                    window.close_sheet(cx);
                    this.members = None;
                    this.refresh_lists(cx);
                });
                self._subscriptions.push(subscription);
                self.members = Some(panel.clone());
                panel
            }
        };
        panel.update(cx, |panel, cx| panel.refresh(cx));
        let name = self
            .workspaces
            .iter()
            .find(|summary| summary.workspace == workspace)
            .map(workspace_name)
            .unwrap_or_default();
        window.open_sheet(cx, move |sheet, _, _| {
            sheet
                .title(name.clone())
                .size(px(440.))
                .child(panel.clone())
        });
    }

    /// The account panel, once opened.
    pub fn account_panel(&self) -> Option<&Entity<AccountPanel>> {
        self.account.as_ref()
    }

    /// Opens the account sheet: devices and adding a device.
    pub fn open_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let panel = self
            .account
            .get_or_insert_with(|| cx.new(|cx| AccountPanel::new(backend, window, cx)))
            .clone();
        panel.update(cx, |panel, cx| panel.refresh(cx));
        let title = format!("Account on {}", self.backend.label());
        window.open_sheet(cx, move |sheet, _, _| {
            sheet
                .title(title.clone())
                .size(px(420.))
                .child(panel.clone())
        });
    }

    /// The preview of the open document, while it is shown.
    pub fn preview(&self) -> Option<&Entity<Preview>> {
        self.preview.as_ref()
    }

    /// The comments panel, while it is shown.
    pub fn comments_panel(&self) -> Option<&Entity<super::comments::CommentsPanel>> {
        self.comments.as_ref()
    }

    /// Shows or hides the comments beside the open document.
    pub fn toggle_comments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.clone() else {
            return;
        };
        if self.comments.take().is_none() {
            let backend = self.backend.clone();
            self.comments = Some(
                cx.new(|cx| super::comments::CommentsPanel::new(backend, &editor, window, cx)),
            );
        }
        cx.notify();
    }

    /// Asks for a file and attaches it to the open document at the cursor.
    pub fn attach_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.is_none() {
            return;
        }
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Attach".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |this, window, cx| this.attach_path(&path, window, cx))
                .ok();
        })
        .detach();
    }

    /// Attaches a file to the open document at the cursor.
    pub fn attach_path(
        &mut self,
        path: &std::path::Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.editor.clone() else {
            return;
        };
        let data = match std::fs::read(path) {
            Ok(data) => data,
            Err(error) => {
                window.push_notification(format!("Couldn't read the file: {error}."), cx);
                return;
            }
        };
        let (workspace, resource) = {
            let editor = editor.read(cx);
            (editor.workspace(), editor.resource())
        };
        let attached = self
            .backend
            .engine()
            .add_attachment(workspace, resource, &data, now());
        match attached {
            Ok(attachment) => {
                let link = super::attach::markdown_link(path, attachment);
                editor.update(cx, |editor, cx| editor.insert_at_cursor(&link, window, cx));
                self.backend.changed();
            }
            Err(refmd_engine::Error::Refused("too_large")) => {
                window.push_notification("Files up to 100 MB can be attached.", cx)
            }
            Err(error) => window.push_notification(describe(&error), cx),
        }
    }

    /// The history panel, once opened.
    pub fn history_panel(&self) -> Option<&Entity<super::history::HistoryPanel>> {
        self.history.as_ref()
    }

    /// Opens the history of the open document.
    pub fn open_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.clone() else {
            return;
        };
        self.save_editor(cx);
        let (workspace, resource) = {
            let editor = editor.read(cx);
            (editor.workspace(), editor.resource())
        };
        let backend = self.backend.clone();
        let panel =
            cx.new(|cx| super::history::HistoryPanel::new(backend, workspace, resource, cx));
        let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
            let super::history::HistoryEvent::Restored = event;
            if let Some(editor) = &this.editor {
                editor.update(cx, |editor, cx| editor.refresh(window, cx));
            }
            window.close_sheet(cx);
        });
        self._subscriptions.push(subscription);
        self.history = Some(panel.clone());
        window.open_sheet(cx, move |sheet, _, _| {
            sheet.title("History").size(px(440.)).child(panel.clone())
        });
    }

    /// Switches the open document between its text and its preview.
    pub fn toggle_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.clone() else {
            return;
        };
        if self.preview.take().is_some() {
            editor.update(cx, |editor, cx| {
                editor.body().update(cx, |body, cx| body.focus(window, cx))
            });
        } else {
            self.save_editor(cx);
            let text = editor.read(cx).body().read(cx).value();
            let images = super::preview::AttachmentImages::new(
                self.backend.shared_engine(),
                self.backend.api(),
                editor.read(cx).workspace(),
            );
            self.preview = Some(cx.new(|cx| Preview::new(text, cx).with_images(images)));
        }
        cx.notify();
    }

    fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |search, cx| search.focus(window, cx));
    }

    /// The document tree beneath `parent`: folders first, then documents.
    fn tree(
        &self,
        parent: Option<Id>,
        selected: Option<Id>,
        this: &WeakEntity<Self>,
        depth: usize,
    ) -> Vec<SidebarMenuItem> {
        if depth > 32 {
            return Vec::new();
        }
        let mut entries: Vec<&DocumentSummary> = self
            .documents
            .iter()
            .filter(|document| document.parent == parent)
            .collect();
        entries.sort_by_key(|document| document.kind != KIND_FOLDER);
        entries
            .into_iter()
            .map(|document| {
                let folder = document.kind == KIND_FOLDER;
                let title = display_title(&document.title);
                let resource = document.resource;
                let handle = this.clone();
                let mut item = SidebarMenuItem::new(title.clone())
                    .icon(if folder {
                        IconName::Folder
                    } else {
                        IconName::FileText
                    })
                    .accessibility_label(title)
                    .active(if folder {
                        self.folder == Some(resource) && selected.is_none()
                    } else {
                        selected == Some(resource)
                    })
                    .on_click(move |_, window, cx| {
                        handle
                            .update(cx, |this, cx| this.open_document(resource, window, cx))
                            .ok();
                    });
                if folder {
                    let children = self.tree(Some(resource), selected, this, depth + 1);
                    if !children.is_empty() {
                        item = item.children(children).default_open(true);
                    }
                }
                item
            })
            .collect()
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let selected_document = self
            .editor
            .as_ref()
            .map(|editor| editor.read(cx).resource());
        let workspace_items: Vec<SidebarMenuItem> = self
            .workspaces
            .iter()
            .map(|workspace| {
                let id = workspace.workspace;
                let this = this.clone();
                let name = workspace_name(workspace);
                let mut item = SidebarMenuItem::new(name.clone())
                    .icon(IconName::Inbox)
                    .accessibility_label(name)
                    .active(self.workspace == Some(id))
                    .on_click(move |_, _, cx| {
                        this.update(cx, |this, cx| this.select_workspace(id, cx))
                            .ok();
                    });
                if workspace.pending {
                    item = item.suffix(|_, cx| {
                        Label::new("Not synced")
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                    });
                }
                item
            })
            .collect();

        let tree = self.tree(None, selected_document, &this, 0);

        let new_workspace = {
            let this = this.clone();
            move |_: &mut Window, _: &mut App| {
                let this = this.clone();
                Button::new("new-workspace")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Plus)
                    .tooltip("New Workspace")
                    .accessibility_label("New Workspace")
                    .on_click(move |_, window, cx| {
                        this.update(cx, |this, cx| this.new_workspace(window, cx))
                            .ok();
                    })
            }
        };
        let document_actions = {
            let this = this.clone();
            move |_: &mut Window, _: &mut App| {
                let (folder, document, members, trash) =
                    (this.clone(), this.clone(), this.clone(), this.clone());
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("open-trash")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Delete)
                            .tooltip("Trash")
                            .accessibility_label("Trash")
                            .on_click(move |_, _, cx| {
                                trash.update(cx, |this, cx| this.show_trash(cx)).ok();
                            }),
                    )
                    .child(
                        Button::new("open-members")
                            .ghost()
                            .xsmall()
                            .icon(IconName::User)
                            .tooltip("Members")
                            .accessibility_label("Members")
                            .on_click(move |_, window, cx| {
                                members
                                    .update(cx, |this, cx| this.open_members(window, cx))
                                    .ok();
                            }),
                    )
                    .child(
                        Button::new("new-folder")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Folder)
                            .tooltip_with_action("New Folder", &NewFolder, None)
                            .accessibility_label("New Folder")
                            .on_click(move |_, window, cx| {
                                folder
                                    .update(cx, |this, cx| this.new_folder(window, cx))
                                    .ok();
                            }),
                    )
                    .child(
                        Button::new("new-document")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Plus)
                            .tooltip_with_action("New Document", &NewDocument, None)
                            .accessibility_label("New Document")
                            .on_click(move |_, window, cx| {
                                document
                                    .update(cx, |this, cx| this.new_document(window, cx))
                                    .ok();
                            }),
                    )
            }
        };

        let mut sidebar = Sidebar::new("sidebar")
            .header(
                div().w_full().child(
                    Input::new(&self.search)
                        .id("search")
                        .small()
                        .cleanable(true)
                        .prefix(Icon::new(IconName::Search).small())
                        .aria_label("Search documents"),
                ),
            )
            .child(
                SidebarGroup::new("Workspaces")
                    .suffix(new_workspace)
                    .child(SidebarMenu::new().children(workspace_items)),
            );
        if self.workspace.is_some() {
            sidebar = sidebar.child(
                SidebarGroup::new("Documents")
                    .suffix(document_actions)
                    .child(SidebarMenu::new().children(tree)),
            );
        }
        sidebar
    }

    fn render_main(&self, cx: &mut Context<Self>) -> AnyElement {
        let query = self.search.read(cx).value();
        if !query.trim().is_empty() {
            return self.render_results(cx);
        }
        if let Some(editor) = &self.editor {
            let content = match &self.preview {
                Some(preview) => preview.clone().into_any_element(),
                None => editor.clone().into_any_element(),
            };
            return v_flex()
                .size_full()
                .child(self.render_document_bar(cx))
                .child(
                    h_flex()
                        .flex_1()
                        .min_h_0()
                        .items_start()
                        .child(div().flex_1().min_w_0().h_full().child(content))
                        .when_some(self.comments.clone(), |this, comments| this.child(comments)),
                )
                .into_any_element();
        }
        match self.place {
            Place::Folder(folder) if self.documents.iter().any(|d| d.resource == folder) => {
                return self.render_folder(folder, cx);
            }
            Place::Trash => return self.render_trash(cx),
            _ => {}
        }
        let this = cx.entity().downgrade();
        let (title, description, button): (&str, &str, Option<(&str, bool)>) =
            if self.workspaces.is_empty() {
                (
                    "No workspaces yet",
                    "A workspace holds the documents you share with the same people.",
                    Some(("New Workspace", true)),
                )
            } else if self.documents.is_empty() {
                (
                    "No documents yet",
                    "Documents you and other members create appear here.",
                    Some(("New Document", false)),
                )
            } else {
                (
                    "Select a document",
                    "Choose a document in the sidebar to open it.",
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
            .child(Label::new(description).text_color(cx.theme().muted_foreground))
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
                    0 => "No documents match.".to_owned(),
                    1 => "1 document".to_owned(),
                    n => format!("{n} documents"),
                })
                .text_sm()
                .text_color(cx.theme().muted_foreground),
            )
            .children(
                self.results
                    .iter()
                    .enumerate()
                    .map(|(index, (hit, workspace))| {
                        let hit = hit.clone();
                        let this = this.clone();
                        let title = display_title(&hit.title);
                        Button::new(("search-result", index))
                            .ghost()
                            .w_full()
                            .justify_start()
                            .icon(IconName::FileText)
                            .label(title)
                            .tooltip(workspace.clone())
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
            SyncStatus::Connecting => (IconName::LoaderCircle, "Connecting".to_owned()),
            SyncStatus::Online => (IconName::CircleCheck, "Synced".to_owned()),
            SyncStatus::Offline(_) => (
                IconName::TriangleAlert,
                "Offline. Changes are saved on this device and sent when the connection returns."
                    .to_owned(),
            ),
            SyncStatus::SignedOut => (
                IconName::CircleAlert,
                "Signed out. Sign in again to sync.".to_owned(),
            ),
        };
        h_flex()
            .id("status-bar")
            .px_3()
            .py_1()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(Icon::new(icon).xsmall())
            .child(
                div()
                    .id("sync-status")
                    .role(Role::Status)
                    .aria_label(text.clone())
                    .test_support()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(text),
            )
            .child(div().truncate().child(self.backend.label().to_owned()))
            .child(
                Button::new("open-account")
                    .ghost()
                    .xsmall()
                    .label("Account")
                    .on_click(cx.listener(|this, _, window, cx| this.open_account(window, cx))),
            )
            .child(
                Button::new("sign-out")
                    .ghost()
                    .xsmall()
                    .label("Sign Out")
                    .on_click(cx.listener(|this, _, window, cx| this.confirm_sign_out(window, cx))),
            )
    }
}

fn workspace_name(workspace: &WorkspaceSummary) -> SharedString {
    workspace
        .name
        .clone()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "Unnamed workspace".to_owned())
        .into()
}

fn display_title(title: &str) -> SharedString {
    if title.trim().is_empty() {
        "Untitled".into()
    } else {
        title.to_owned().into()
    }
}

impl Focusable for Workbench {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Workbench {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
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
            )
            .on_action(
                cx.listener(|this, _: &TogglePreview, window, cx| this.toggle_preview(window, cx)),
            )
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_sidebar(cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(div().flex_1().min_h_0().child(self.render_main(cx)))
                    .child(self.render_status(cx)),
            )
    }
}
