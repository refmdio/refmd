//! The web client's main view of a signed-in account: workspaces and their
//! documents in the sidebar, the open document beside them, and search. It
//! reads and changes the account through the engine worker.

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
use refmd_engine::web::messages::{Call, Document, Hit, Reply, Status, Workspace};

use super::bridge::Bridge;
use super::editor::{EditorEvent, WebEditor};
use crate::{FocusSearch, NewDocument, NewFolder, NewWorkspace};

pub enum WorkbenchEvent {
    /// The user chose to sign out.
    SignOut,
}

/// What the name dialog creates.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Creating {
    Workspace,
    Folder,
}

pub struct WebWorkbench {
    bridge: Rc<Bridge>,
    status: Status,
    workspaces: Vec<Workspace>,
    workspace: Option<String>,
    documents: Vec<Document>,
    /// The folder new documents go to.
    folder: Option<String>,
    editor: Option<Entity<WebEditor>>,
    search: Entity<InputState>,
    results: Vec<(Hit, SharedString)>,
    name: Entity<InputState>,
    creating: Option<Creating>,
    focus: FocusHandle,
    _lists: Option<Task<()>>,
    _search: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<WorkbenchEvent> for WebWorkbench {}

impl WebWorkbench {
    pub fn new(bridge: Rc<Bridge>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search documents"));
        let name = cx.new(|cx| InputState::new(window, cx));
        let subscriptions = vec![
            cx.subscribe_in(&search, window, |this, _, event, window, cx| match event {
                InputEvent::Change => this.update_results(window, cx),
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
        let mut workbench = Self {
            bridge,
            status: Status::Connecting,
            workspaces: Vec::new(),
            workspace: None,
            documents: Vec::new(),
            folder: None,
            editor: None,
            search,
            results: Vec::new(),
            name,
            creating: None,
            focus: cx.focus_handle(),
            _lists: None,
            _search: None,
            _subscriptions: subscriptions,
        };
        workbench.refresh_lists(window, cx);
        window.focus(&workbench.focus, cx);
        workbench
    }

    /// Shows the connection state.
    pub fn set_status(&mut self, status: Status, cx: &mut Context<Self>) {
        self.status = status;
        cx.notify();
    }

    /// Refreshes the lists, and the open document if it changed.
    pub fn apply_changes(
        &mut self,
        documents: &[(String, String)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.refresh_lists(window, cx);
        if let (Some(editor), Some(workspace)) = (&self.editor, &self.workspace) {
            let resource = editor.read(cx).resource().to_owned();
            if documents.iter().any(|(changed_workspace, changed)| {
                changed_workspace == workspace && *changed == resource
            }) {
                editor.update(cx, |editor, cx| editor.refresh(window, cx));
            }
        }
    }

    /// Reads the workspace and document lists from the engine again.
    pub fn refresh_lists(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let workspaces = self.bridge.call(Call::Workspaces);
        let bridge = self.bridge.clone();
        self._lists = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(Reply::Workspaces { workspaces }) = workspaces.await else {
                return;
            };
            let Ok(selected) = this.update(cx, |this, cx| {
                this.workspaces = workspaces;
                if this
                    .workspace
                    .as_ref()
                    .is_none_or(|selected| !this.workspaces.iter().any(|w| &w.id == selected))
                {
                    this.workspace = this
                        .workspaces
                        .first()
                        .map(|workspace| workspace.id.clone());
                }
                cx.notify();
                this.workspace.clone()
            }) else {
                return;
            };
            let documents = match selected {
                Some(workspace) => match bridge.call(Call::Documents { workspace }).await {
                    Ok(Reply::Documents { documents }) => documents,
                    _ => Vec::new(),
                },
                None => Vec::new(),
            };
            this.update_in(cx, |this, window, cx| {
                this.documents = documents;
                this.update_results(window, cx);
                cx.notify();
            })
            .ok();
        }));
    }

    fn update_results(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_owned();
        if query.is_empty() {
            self.results.clear();
            self._search = None;
            cx.notify();
            return;
        }
        let request = self.bridge.call(Call::Search { query });
        self._search = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(Reply::Hits { hits }) = request.await else {
                return;
            };
            this.update(cx, |this, cx| {
                let names: BTreeMap<&str, SharedString> = this
                    .workspaces
                    .iter()
                    .map(|workspace| (workspace.id.as_str(), workspace_name(workspace)))
                    .collect();
                this.results = hits
                    .into_iter()
                    .map(|hit| {
                        let name = names
                            .get(hit.workspace.as_str())
                            .cloned()
                            .unwrap_or_default();
                        (hit, name)
                    })
                    .collect();
                cx.notify();
            })
            .ok();
        }));
    }

    fn select_workspace(&mut self, workspace: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.as_ref() != Some(&workspace) {
            self.save_editor(window, cx);
            self.workspace = Some(workspace);
            self.folder = None;
            self.editor = None;
            self.documents.clear();
        }
        self.refresh_lists(window, cx);
    }

    fn save_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = &self.editor {
            editor.update(cx, |editor, cx| editor.save_now(window, cx));
        }
    }

    fn open_document(&mut self, resource: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        let Some(document) = self.documents.iter().find(|d| d.id == resource).cloned() else {
            return;
        };
        if document.kind == KIND_FOLDER {
            self.folder = Some(document.id);
            cx.notify();
            return;
        }
        self.open_editor(
            workspace,
            document.id,
            &document.title,
            document.parent,
            window,
            cx,
        );
    }

    fn open_editor(
        &mut self,
        workspace: String,
        resource: String,
        title: &str,
        parent: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_editor(window, cx);
        self.folder = parent;
        let bridge = self.bridge.clone();
        let editor = cx.new(|cx| WebEditor::new(bridge, workspace, resource, title, window, cx));
        let subscription =
            cx.subscribe_in(&editor, window, |this, _, event, window, cx| match event {
                EditorEvent::Saved => this.refresh_lists(window, cx),
                EditorEvent::Failed(message) => window.push_notification(message.clone(), cx),
            });
        self._subscriptions.push(subscription);
        self.editor = Some(editor);
        cx.notify();
    }

    fn open_hit(&mut self, hit: &Hit, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |search, cx| search.set_value("", window, cx));
        self.results.clear();
        self.workspace = Some(hit.workspace.clone());
        self.open_editor(
            hit.workspace.clone(),
            hit.resource.clone(),
            &hit.title,
            None,
            window,
            cx,
        );
        if let Some(editor) = &self.editor {
            editor.update(cx, |editor, cx| {
                editor.body().update(cx, |body, cx| body.focus(window, cx))
            });
        }
        self.refresh_lists(window, cx);
    }

    fn new_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.clone() else {
            window.push_notification("Create a workspace first.", cx);
            return;
        };
        let request = self.bridge.call(Call::CreateDocument {
            workspace: workspace.clone(),
            title: String::new(),
            kind: KIND_MARKDOWN.to_owned(),
            parent: self.folder.clone(),
        });
        let parent = self.folder.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(Reply::Created { id }) => {
                    this.open_editor(workspace, id, "", parent, window, cx);
                    if let Some(editor) = &this.editor {
                        editor.update(cx, |editor, cx| editor.focus_title(window, cx));
                    }
                    this.refresh_lists(window, cx);
                }
                Ok(_) => {}
                Err(error) => window.push_notification(failure(&error), cx),
            })
            .ok();
        })
        .detach();
    }

    fn new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.is_none() {
            window.push_notification("Create a workspace first.", cx);
            return;
        }
        self.ask_name(Creating::Folder, window, cx);
    }

    fn new_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        let request = match creating {
            Creating::Workspace => self.bridge.call(Call::CreateWorkspace { name }),
            Creating::Folder => {
                let Some(workspace) = self.workspace.clone() else {
                    return;
                };
                self.bridge.call(Call::CreateDocument {
                    workspace,
                    title: name,
                    kind: KIND_FOLDER.to_owned(),
                    parent: self.folder.clone(),
                })
            }
        };
        self.creating = None;
        window.close_dialog(cx);
        window.focus(&self.focus, cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(Reply::Created { id }) => {
                    match creating {
                        Creating::Workspace => {
                            this.workspace = Some(id);
                            this.editor = None;
                            this.folder = None;
                            this.documents.clear();
                        }
                        Creating::Folder => this.folder = Some(id),
                    }
                    this.refresh_lists(window, cx);
                }
                Ok(_) => {}
                Err(error) => window.push_notification(failure(&error), cx),
            })
            .ok();
        })
        .detach();
    }

    fn confirm_sign_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .title("Sign out?")
                .description(
                    "This browser's copy of your notes and its keys are deleted. Changes not yet sent are lost.",
                )
                .confirm()
                .ok_text("Sign Out")
                .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    this.update(cx, |_, cx| cx.emit(WorkbenchEvent::SignOut)).ok();
                    true
                })
        });
    }

    fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |search, cx| search.focus(window, cx));
    }

    /// The document tree beneath `parent`: folders first, then documents.
    fn tree(
        &self,
        parent: Option<&str>,
        selected: Option<&str>,
        this: &WeakEntity<Self>,
        depth: usize,
    ) -> Vec<SidebarMenuItem> {
        if depth > 32 {
            return Vec::new();
        }
        let mut entries: Vec<&Document> = self
            .documents
            .iter()
            .filter(|document| document.parent.as_deref() == parent)
            .collect();
        entries.sort_by_key(|document| document.kind != KIND_FOLDER);
        entries
            .into_iter()
            .map(|document| {
                let folder = document.kind == KIND_FOLDER;
                let title = display_title(&document.title);
                let resource = document.id.clone();
                let handle = this.clone();
                let mut item = SidebarMenuItem::new(title.clone())
                    .icon(if folder {
                        IconName::Folder
                    } else {
                        IconName::FileText
                    })
                    .accessibility_label(title)
                    .active(if folder {
                        self.folder.as_deref() == Some(resource.as_str()) && selected.is_none()
                    } else {
                        selected == Some(resource.as_str())
                    })
                    .on_click({
                        let resource = resource.clone();
                        move |_, window, cx| {
                            handle
                                .update(cx, |this, cx| this.open_document(&resource, window, cx))
                                .ok();
                        }
                    });
                if folder {
                    let children = self.tree(Some(&resource), selected, this, depth + 1);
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
            .map(|editor| editor.read(cx).resource().to_owned());
        let workspace_items: Vec<SidebarMenuItem> = self
            .workspaces
            .iter()
            .map(|workspace| {
                let id = workspace.id.clone();
                let this = this.clone();
                let name = workspace_name(workspace);
                let mut item = SidebarMenuItem::new(name.clone())
                    .icon(IconName::Inbox)
                    .accessibility_label(name)
                    .active(self.workspace.as_ref() == Some(&id))
                    .on_click(move |_, window, cx| {
                        let id = id.clone();
                        this.update(cx, |this, cx| this.select_workspace(id, window, cx))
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

        let tree = self.tree(None, selected_document.as_deref(), &this, 0);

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
                let (folder, document) = (this.clone(), this.clone());
                h_flex()
                    .gap_1()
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
            return editor.clone().into_any_element();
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
            .when_some(button, |element, (label, workspace)| {
                element.child(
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
            .children(self.results.iter().map(|(hit, workspace)| {
                let id =
                    SharedString::from(format!("search-result-{}-{}", hit.workspace, hit.resource));
                let hit = hit.clone();
                let this = this.clone();
                let title = display_title(&hit.title);
                Button::new(id)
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
            }))
            .into_any_element()
    }

    fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (icon, text) = match &self.status {
            Status::Connecting => (IconName::LoaderCircle, "Connecting".to_owned()),
            Status::Online => (IconName::CircleCheck, "Synced".to_owned()),
            Status::Offline { .. } => (
                IconName::TriangleAlert,
                "Offline. Changes are saved in this browser and sent when the connection returns."
                    .to_owned(),
            ),
            Status::SignedOut => (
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
            .child(
                Button::new("sign-out")
                    .ghost()
                    .xsmall()
                    .label("Sign Out")
                    .on_click(cx.listener(|this, _, window, cx| this.confirm_sign_out(window, cx))),
            )
    }
}

/// A message for the user about a failed request.
pub fn failure(error: &str) -> String {
    format!("Something went wrong: {error}.")
}

fn workspace_name(workspace: &Workspace) -> SharedString {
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

impl Focusable for WebWorkbench {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for WebWorkbench {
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
