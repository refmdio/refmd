//! The web client's additions to the shared workbench: the members, sharing,
//! and devices sheets, the trash, and the open document's comments, history,
//! and attachments.

use crate::shared::theme_parts::{dialog_sheet, focus_sheet, protected_sheet, sheet_part};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::{Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Transport, WebBackend};
use crate::i18n::{tr, tr_with};
use crate::shared::comments::CommentsPanel;
use crate::shared::history::{HistoryEvent, HistoryPanel};
use crate::shared::panels::devices::{AccountEvent, AccountPanel};
use crate::shared::panels::members::{MembersEvent, MembersPanel};
use crate::shared::panels::sharing::SharingPanel;
use crate::shared::panels::trash::{TrashEvent, TrashView};
use crate::shared::workbench::{Place, Workbench, workspace_name};

/// The panels the web client keeps open.
pub struct WebPanels<T: Transport> {
    pub members: Option<Entity<MembersPanel<WebBackend<T>>>>,
    pub sharing: Option<Entity<SharingPanel<WebBackend<T>>>>,
    pub devices: Option<Entity<AccountPanel<WebBackend<T>>>>,
    pub trash: Option<Entity<TrashView<WebBackend<T>>>>,
    /// The comments beside the open document, while they are shown.
    pub comments: Option<Entity<CommentsPanel<WebBackend<T>>>>,
    pub history: Option<Entity<HistoryPanel<WebBackend<T>>>>,
    pub plugins: Option<Entity<crate::shared::plugins::panel::PluginsPanel>>,
}

impl<T: Transport> Default for WebPanels<T> {
    fn default() -> Self {
        Self {
            members: None,
            sharing: None,
            devices: None,
            trash: None,
            comments: None,
            history: None,
            plugins: None,
        }
    }
}

type Bench<T> = Workbench<WebBackend<T>>;

/// Opens the members sheet of the selected workspace.
pub fn open_members<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    let Some(workspace) = this.workspace else {
        return;
    };
    let backend = this.backend.clone();
    let panel = cx.new(|cx| MembersPanel::new(backend.clone(), workspace, window, cx));
    // The plugins the workspace recommends follow its settings.
    let admin = backend.plugin_admin();
    let recommendations = cx.new(|cx| {
        crate::shared::plugins::recommend::RecommendationsPanel::new(
            backend, admin, workspace, window, cx,
        )
    });
    panel.update(cx, |panel, cx| panel.set_extra(recommendations.into(), cx));
    let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
        let MembersEvent::Left = event;
        window.close_sheet(cx);
        this.extra.members = None;
        this.refresh_lists(cx);
    });
    this.subscriptions.push(subscription);
    this.extra.members = Some(panel.clone());
    let name = this
        .workspaces
        .iter()
        .find(|summary| summary.workspace == workspace)
        .map(workspace_name)
        .unwrap_or_default();
    // The members sheet shows safety numbers: a protected part (themes
    // section 8).
    // Each sheet is a dialog named by its title, and takes focus.
    let sheet_focus = cx.focus_handle();
    let content_focus = sheet_focus.clone();
    window.open_sheet(
        cx,
        protected_sheet(move |sheet, _, _| {
            dialog_sheet(sheet, name.clone(), px(440.), &content_focus, panel.clone())
        }),
    );
    focus_sheet(&sheet_focus, window, cx);
}

/// Opens the sharing sheet of the open document.
pub fn open_sharing<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    let Some(editor) = this.editor.clone() else {
        return;
    };
    let (workspace, resource) = {
        let editor = editor.read(cx);
        (editor.workspace(), editor.resource())
    };
    let title = this
        .documents
        .iter()
        .find(|document| document.resource == resource)
        .map(|document| crate::shared::text::display_title(&document.title))
        .unwrap_or_default();
    let backend = this.backend.clone();
    // Publications carry the diagrams the plugins draw, as images.
    let renderer = backend.renderer.borrow().clone();
    let panel =
        cx.new(|cx| SharingPanel::new(backend, workspace, resource, cx).with_renderer(renderer));
    this.extra.sharing = Some(panel.clone());
    let title = tr_with("tree.share_title", &[("name", &title)]);
    let sheet_focus = cx.focus_handle();
    let content_focus = sheet_focus.clone();
    window.open_sheet(
        cx,
        sheet_part(move |sheet, _, _| {
            dialog_sheet(
                sheet,
                title.clone(),
                px(420.),
                &content_focus,
                panel.clone(),
            )
        }),
    );
    focus_sheet(&sheet_focus, window, cx);
}

/// Opens the devices sheet of the account.
pub fn open_devices<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    let backend = this.backend.clone();
    let panel = cx.new(|cx| AccountPanel::new(backend, window, cx));
    let subscription = cx.subscribe_in(&panel, window, |_, _, event, window, cx| {
        let AccountEvent::SignedOutEverywhere = event;
        window.close_sheet(cx);
        cx.emit(crate::shared::workbench::WorkbenchEvent::SignInAgain);
    });
    this.subscriptions.push(subscription);
    this.extra.devices = Some(panel.clone());
    let host = crate::shared::workbench::server_host(&this.backend.label_text());
    let title = tr_with("account.sheet_title", &[("server", &host)]);
    let sheet_focus = cx.focus_handle();
    let content_focus = sheet_focus.clone();
    window.open_sheet(
        cx,
        protected_sheet(move |sheet, _, _| {
            dialog_sheet(
                sheet,
                title.clone(),
                px(420.),
                &content_focus,
                panel.clone(),
            )
        }),
    );
    focus_sheet(&sheet_focus, window, cx);
}

/// Shows the trash of the selected workspace.
pub fn show_trash<T: Transport>(this: &mut Bench<T>, cx: &mut Context<Bench<T>>) {
    let Some(workspace) = this.workspace else {
        return;
    };
    this.save_editor(cx);
    this.editor = None;
    this.place = Place::Trash;
    let backend = this.backend.clone();
    let view = cx.new(|cx| TrashView::new(backend, workspace, cx));
    let subscription = cx.subscribe(&view, |this, _, event, cx| {
        let TrashEvent::Changed = event;
        this.refresh_lists(cx);
    });
    this.subscriptions.push(subscription);
    this.extra.trash = Some(view);
    this.refresh_lists(cx);
    cx.notify();
}

/// The web client's commands in the workspace menu.
pub fn workspace_menu<T: Transport>(this: &WeakEntity<Bench<T>>, menu: PopupMenu) -> PopupMenu {
    let (members, trash) = (this.clone(), this.clone());
    menu.item(
        PopupMenuItem::new(tr("members.menu")).on_click(move |_, window, cx| {
            members
                .update(cx, |this, cx| open_members(this, window, cx))
                .ok();
        }),
    )
    .item(crate::shared::audit::audit_menu_item(this))
    .separator()
    .item(crate::shared::transfer::import_menu_item(this))
    .item(crate::shared::transfer::export_menu_item(this))
    .separator()
    .item(
        PopupMenuItem::new(tr("tree.trash")).on_click(move |_, _, cx| {
            trash.update(cx, |this, cx| show_trash(this, cx)).ok();
        }),
    )
}

/// The Share and Comments commands for the open document, in its pane's
/// header.
pub fn document_commands<T: Transport>(
    this: &Bench<T>,
    cx: &mut Context<Bench<T>>,
) -> Vec<AnyElement> {
    if this.editor.is_none() {
        return Vec::new();
    }
    let comments = this.extra.comments.is_some();
    vec![
        Button::new("share-document")
            .small()
            .ghost()
            .icon(gpui_kit::component::Icon::new(
                gpui_kit::assets::IconName::Share2,
            ))
            .tooltip(tr("tree.share"))
            .accessibility_label(tr("tree.share"))
            .on_click(cx.listener(|this, _, window, cx| open_sharing(this, window, cx)))
            .into_any_element(),
        Button::new("toggle-comments")
            .small()
            .ghost()
            .icon(gpui_kit::component::Icon::new(
                gpui_kit::assets::IconName::MessageSquare,
            ))
            .tooltip(tr("comments.title"))
            .accessibility_label(tr("comments.title"))
            .selected(comments)
            .toggled(comments)
            .on_click(cx.listener(|this, _, window, cx| toggle_comments(this, window, cx)))
            .into_any_element(),
    ]
}

/// The document menu's commands on the web, as on the desktop: the
/// document's tags and links, attaching a file, its history, moving it, and
/// moving it to the trash; only its history where it may not be changed.
pub fn document_menu<T: Transport>(
    this: &WeakEntity<Bench<T>>,
    menu: PopupMenu,
    editable: bool,
) -> PopupMenu {
    let item = |label: SharedString,
                action: fn(&mut Bench<T>, &mut Window, &mut Context<Bench<T>>)| {
        let this = this.clone();
        PopupMenuItem::new(label).on_click(move |_, window, cx| {
            this.update(cx, |this, cx| action(this, window, cx)).ok();
        })
    };
    if !editable {
        return menu.item(item(tr("history.menu"), open_history));
    }
    menu.item(item(tr("tags.menu"), crate::shared::tags::open_details))
        .item(item(tr("tree.attach_menu"), attach_file))
        .item(item(tr("history.menu"), open_history))
        .item(item(
            tr("tree.move_menu"),
            crate::shared::moving::choose_move_target,
        ))
        .item(item(
            tr("tree.move_to_trash"),
            crate::shared::moving::trash_target,
        ))
}

/// The comments of a document show beside the pane that has it open and has
/// focus.
pub fn pane_side<T: Transport>(
    this: &Bench<T>,
    (workspace, resource): (crate::shared::ItemId, crate::shared::ItemId),
    focused: bool,
    cx: &mut Context<Bench<T>>,
) -> Option<AnyElement> {
    let comments = this.extra.comments.clone()?;
    let shown = {
        let comments = comments.read(cx);
        (workspace, resource) == (comments.workspace(), comments.resource())
    };
    (focused && shown).then(|| comments.into_any_element())
}

/// Shows or hides the comments beside the open document.
pub fn toggle_comments<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    let Some(editor) = this.editor.clone() else {
        return;
    };
    // The comments show in the right sidebar.
    if this.extra.comments.take().is_none() {
        let backend = this.backend.clone();
        this.extra.comments = Some(cx.new(|cx| CommentsPanel::new(backend, &editor, window, cx)));
        this.show_right_view(crate::shared::shell::RightView::Client, cx);
    } else if this.shell.right == crate::shared::shell::RightView::Client {
        this.shell.right = crate::shared::shell::RightView::Outline;
    }
    cx.notify();
}

/// Lets the user pick a file and attaches it to the open document at the
/// cursor.
pub fn attach_file<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    let Some(editor) = this.editor.clone() else {
        return;
    };
    let (workspace, resource) = {
        let editor = editor.read(cx);
        (editor.workspace(), editor.resource())
    };
    let reply = this.backend.attach_file(workspace, resource);
    cx.spawn_in(window, async move |_, cx| {
        let result = reply.await;
        cx.update(|window, cx| match result {
            Ok(Some(link)) => {
                editor.update(cx, |editor, cx| {
                    editor.insert_attachment_link(&link, window, cx)
                });
            }
            Ok(None) => {}
            Err(error) => crate::shared::workbench::notify(window, error, cx),
        })
        .ok();
    })
    .detach();
}

/// Opens the history of the open document in a sheet.
pub fn open_history<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    let Some(editor) = this.editor.clone() else {
        return;
    };
    this.save_editor(cx);
    let (workspace, resource) = {
        let editor = editor.read(cx);
        (editor.workspace(), editor.resource())
    };
    let backend = this.backend.clone();
    let panel = cx.new(|cx| HistoryPanel::new(backend, workspace, resource, cx));
    let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
        let HistoryEvent::Restored = event;
        if let Some(editor) = &this.editor {
            editor.update(cx, |editor, cx| editor.refresh(window, cx));
        }
        window.close_sheet(cx);
    });
    this.subscriptions.push(subscription);
    this.extra.history = Some(panel.clone());
    let sheet_focus = cx.focus_handle();
    let content_focus = sheet_focus.clone();
    window.open_sheet(
        cx,
        sheet_part(move |sheet, _, _| {
            dialog_sheet(
                sheet,
                tr("history.title"),
                px(440.),
                &content_focus,
                panel.clone(),
            )
        }),
    );
    focus_sheet(&sheet_focus, window, cx);
}

/// The choice of the interface's language: the browser's, or one of the
/// interface's.
pub fn language_choice(store: super::LanguageStore) -> AnyElement {
    LanguageChoice { store }.into_any_element()
}

#[derive(IntoElement)]
struct LanguageChoice {
    store: super::LanguageStore,
}

impl RenderOnce for LanguageChoice {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        use crate::i18n::Language;
        let store = self.store;
        let current = (store.chosen)();
        let options = std::iter::once((None, tr("language.system"))).chain(
            Language::all()
                .into_iter()
                .map(|language| (Some(language), SharedString::from(language.name()))),
        );
        // The track takes the width of its choices, where the screen puts
        // it.
        h_flex().justify_center().child(
            crate::shared::workbench::segmented("language-choice", tr("language.label"), cx)
                .children(options.enumerate().map(|(index, (choice, label))| {
                    crate::shared::workbench::segment(
                        ("language-option", index),
                        label,
                        current == choice,
                    )
                    .on_click(move |_, _, cx| {
                        (store.choose)(choice, cx);
                        cx.refresh_windows();
                    })
                })),
        )
    }
}

/// The web client's commands in the account menu: its account and devices,
/// and the interface's language.
pub fn account_menu<T: Transport>(
    this: &WeakEntity<Bench<T>>,
    menu: PopupMenu,
    cx: &App,
) -> PopupMenu {
    let (account, plugins) = (this.clone(), this.clone());
    let store = this
        .upgrade()
        .and_then(|bench| bench.read(cx).backend.language.get());
    let has_plugins = this
        .upgrade()
        .is_some_and(|bench| bench.read(cx).backend.plugin_admin().is_some());
    menu.item(
        PopupMenuItem::new(tr("account.menu")).on_click(move |_, window, cx| {
            account
                .update(cx, |this, cx| open_devices(this, window, cx))
                .ok();
        }),
    )
    .when_some(store, |menu, store| {
        menu.item(
            PopupMenuItem::new(tr("language.menu"))
                .on_click(move |_, window, cx| open_language(store, window, cx)),
        )
    })
    .when(has_plugins, |menu| {
        menu.item(
            PopupMenuItem::new(tr("plugins.menu")).on_click(move |_, window, cx| {
                plugins
                    .update(cx, |this, cx| open_plugins(this, window, cx))
                    .ok();
            }),
        )
    })
}

/// Opens the sheet of the interface's language and appearance.
pub fn open_language(store: super::LanguageStore, window: &mut Window, cx: &mut App) {
    let appearance = cx.new(crate::shared::appearance_view::AppearancePanel::new);
    let sheet_focus = cx.focus_handle();
    let content_focus = sheet_focus.clone();
    window.open_sheet(
        cx,
        sheet_part(move |sheet, _, _| {
            dialog_sheet(
                sheet,
                tr("language.label"),
                px(360.),
                &content_focus,
                v_flex()
                    .gap_3()
                    .child(language_choice(store))
                    .child(appearance.clone()),
            )
        }),
    );
    focus_sheet(&sheet_focus, window, cx);
}

/// Opens the plugins sheet: the installed plugins, what each may do, and
/// installing plugins from files and addresses.
pub fn open_plugins<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    use crate::shared::plugins::panel::{PluginsEvent, PluginsPanel};
    if this.extra.plugins.is_none() {
        let Some(admin) = this.backend.plugin_admin() else {
            return;
        };
        let panel = cx.new(|cx| PluginsPanel::new(admin, window, cx));
        let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
            let PluginsEvent::RunCommand { plugin, command } = event;
            this.run_plugin_command(plugin, command, window, cx);
        });
        this.subscriptions.push(subscription);
        this.extra.plugins = Some(panel);
    }
    let Some(panel) = this.extra.plugins.clone() else {
        return;
    };
    panel.update(cx, |panel, cx| panel.refresh(window, cx));
    let sheet_focus = cx.focus_handle();
    let content_focus = sheet_focus.clone();
    window.open_sheet(
        cx,
        protected_sheet(move |sheet, _, _| {
            dialog_sheet(
                sheet,
                tr("plugins.title"),
                px(480.),
                &content_focus,
                panel.clone(),
            )
        }),
    );
    focus_sheet(&sheet_focus, window, cx);
}

/// The trash, while it is shown.
pub fn place_view<T: Transport>(this: &Bench<T>, _: &mut Context<Bench<T>>) -> Option<AnyElement> {
    match this.place {
        Place::Trash => this.extra.trash.clone().map(|view| view.into_any_element()),
        _ => None,
    }
}

/// Refreshes the open panels after a change.
pub fn changed<T: Transport>(this: &mut Bench<T>, cx: &mut Context<Bench<T>>) {
    if let Some(panel) = &this.extra.members {
        panel.update(cx, |panel, cx| panel.refresh(cx));
    }
    if let Some(panel) = &this.extra.sharing {
        panel.update(cx, |panel, cx| panel.refresh(cx));
    }
    if let Some(panel) = &this.extra.devices {
        panel.update(cx, |panel, cx| panel.refresh(cx));
    }
    if let Some(view) = &this.extra.trash {
        view.update(cx, |view, cx| view.refresh(cx));
    }
    if let Some(panel) = &this.extra.comments {
        panel.update(cx, |panel, cx| panel.refresh(cx));
    }
}
