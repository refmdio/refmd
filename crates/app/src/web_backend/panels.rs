//! The web client's additions to the shared workbench: the members, sharing,
//! and devices sheets, the trash, and the open document's comments, history,
//! and attachments.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::{Selectable as _, Sizable as _, WindowExt as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Transport, WebBackend};
use crate::i18n::tr;
use crate::shared::comments::CommentsPanel;
use crate::shared::history::{HistoryEvent, HistoryPanel};
use crate::shared::panels::devices::{AccountEvent, AccountPanel};
use crate::shared::panels::members::{MembersEvent, MembersPanel};
use crate::shared::panels::sharing::SharingPanel;
use crate::shared::panels::trash::{TrashEvent, TrashView};
use crate::shared::workbench::Workbench;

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

use crate::shared::settings_view::SettingsPage;

type Bench<T> = Workbench<WebBackend<T>>;

/// The members panel of a workspace, with the plugins it recommends.
fn members_entity<T: Transport>(
    this: &mut Bench<T>,
    workspace: crate::shared::ItemId,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) -> Entity<MembersPanel<WebBackend<T>>> {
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
        window.close_dialog(cx);
        this.extra.members = None;
        this.refresh_lists(cx);
    });
    this.subscriptions.push(subscription);
    this.extra.members = Some(panel.clone());
    panel
}

/// Opens the selected workspace's dialog at its members.
pub fn open_members<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    this.open_workspace_dialog(Some("members"), window, cx);
}

/// The web client's pages of a workspace's dialog.
pub fn workspace_pages<T: Transport>(
    this: &mut Bench<T>,
    workspace: crate::shared::ItemId,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) -> Vec<SettingsPage> {
    use gpui_kit::assets::IconName as Lucide;
    use gpui_kit::component::Icon;
    let members = members_entity(this, workspace, window, cx);
    let trash = trash_entity(this, workspace, cx);
    let weak = cx.entity().downgrade();
    vec![
        // The members' safety numbers make the page a protected part
        // (themes section 8).
        SettingsPage::view(
            "members",
            Icon::new(Lucide::Users),
            tr("members.page"),
            members,
        )
        .protected(),
        crate::shared::audit::audit_page(this.backend.clone(), workspace, window, cx),
        SettingsPage::view("trash", Icon::new(Lucide::Trash), tr("tree.trash"), trash),
        crate::shared::transfer::transfer_page(&weak),
    ]
}

/// The web client's pages of a document's dialog: sharing it and its
/// history.
pub fn document_pages<T: Transport>(
    this: &mut Bench<T>,
    document: (crate::shared::ItemId, crate::shared::ItemId),
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) -> Vec<SettingsPage> {
    use gpui_kit::assets::IconName as Lucide;
    use gpui_kit::component::Icon;
    let sharing = sharing_entity(this, document, cx);
    let history = history_entity(this, document, window, cx);
    vec![
        SettingsPage::view(
            "share",
            Icon::new(Lucide::Share2),
            tr("sharing.page"),
            sharing,
        ),
        SettingsPage::view(
            "history",
            Icon::new(Lucide::Clock),
            tr("history.title"),
            history,
        ),
    ]
}

/// The sharing panel of a document.
fn sharing_entity<T: Transport>(
    this: &mut Bench<T>,
    (workspace, resource): (crate::shared::ItemId, crate::shared::ItemId),
    cx: &mut Context<Bench<T>>,
) -> Entity<SharingPanel<WebBackend<T>>> {
    let backend = this.backend.clone();
    // Publications carry the diagrams the plugins draw, as images.
    let renderer = backend.renderer.borrow().clone();
    let panel =
        cx.new(|cx| SharingPanel::new(backend, workspace, resource, cx).with_renderer(renderer));
    this.extra.sharing = Some(panel.clone());
    panel
}

/// Opens the open document's dialog at sharing it.
pub fn open_sharing<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    let Some(document) = open_document(this, cx) else {
        return;
    };
    this.open_document_dialog(document, Some("share"), window, cx);
}

/// The workspace and resource of the open document.
fn open_document<T: Transport>(
    this: &Bench<T>,
    cx: &App,
) -> Option<(crate::shared::ItemId, crate::shared::ItemId)> {
    let editor = this.editor.as_ref()?.read(cx);
    Some((editor.workspace(), editor.resource()))
}

/// The account panel, made once: devices and adding a device.
fn devices_entity<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) -> Entity<AccountPanel<WebBackend<T>>> {
    if this.extra.devices.is_none() {
        let backend = this.backend.clone();
        let panel = cx.new(|cx| AccountPanel::new(backend, window, cx));
        let subscription = cx.subscribe_in(&panel, window, |_, _, event, window, cx| {
            let AccountEvent::SignedOutEverywhere = event;
            window.close_dialog(cx);
            cx.emit(crate::shared::workbench::WorkbenchEvent::SignInAgain);
        });
        this.subscriptions.push(subscription);
        this.extra.devices = Some(panel);
    }
    let panel = this.extra.devices.clone().expect("made above");
    panel.update(cx, |panel, cx| panel.refresh(cx));
    panel
}

/// Opens the account in the settings.
pub fn open_devices<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    this.open_settings(Some("account"), window, cx);
}

/// The trash of a workspace.
fn trash_entity<T: Transport>(
    this: &mut Bench<T>,
    workspace: crate::shared::ItemId,
    cx: &mut Context<Bench<T>>,
) -> Entity<TrashView<WebBackend<T>>> {
    let backend = this.backend.clone();
    let view = cx.new(|cx| TrashView::new(backend, workspace, cx));
    let subscription = cx.subscribe(&view, |this, _, event, cx| {
        let TrashEvent::Changed = event;
        this.refresh_lists(cx);
    });
    this.subscriptions.push(subscription);
    this.extra.trash = Some(view.clone());
    view
}

/// Opens the selected workspace's dialog at its trash.
pub fn show_trash<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    this.open_workspace_dialog(Some("trash"), window, cx);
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

/// The history panel of a document.
fn history_entity<T: Transport>(
    this: &mut Bench<T>,
    (workspace, resource): (crate::shared::ItemId, crate::shared::ItemId),
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) -> Entity<HistoryPanel<WebBackend<T>>> {
    this.save_editor(cx);
    let backend = this.backend.clone();
    let panel = cx.new(|cx| HistoryPanel::new(backend, workspace, resource, cx));
    let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
        let HistoryEvent::Restored = event;
        if let Some(editor) = &this.editor {
            editor.update(cx, |editor, cx| editor.refresh(window, cx));
        }
        window.close_dialog(cx);
    });
    this.subscriptions.push(subscription);
    this.extra.history = Some(panel.clone());
    panel
}

/// Opens the open document's dialog at its history.
pub fn open_history<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    let Some(document) = open_document(this, cx) else {
        return;
    };
    this.open_document_dialog(document, Some("history"), window, cx);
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
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let store = self.store;
        crate::shared::workbench::language_menu((store.chosen)(), move |choice, _, cx| {
            (store.choose)(choice, cx);
            cx.refresh_windows();
        })
    }
}

/// The web client's pages of the settings: the account, the language and
/// appearance, and the plugins, where the browser runs them.
pub fn settings_pages<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) -> Vec<SettingsPage> {
    use gpui_kit::assets::IconName as Lucide;
    use gpui_kit::component::Icon;
    let account = devices_entity(this, window, cx);
    let mut pages = vec![
        SettingsPage::view(
            "account",
            Icon::new(Lucide::CircleUser),
            tr("account.title"),
            account,
        )
        .protected(),
    ];
    let appearance = cx.new(crate::shared::appearance_view::AppearancePanel::new);
    let store = this.backend.language.get();
    pages.push(SettingsPage::new(
        "appearance",
        Icon::new(Lucide::Palette),
        tr("settings.appearance"),
        move |_, cx| {
            v_flex()
                .gap_4()
                .when_some(store, |this, store| {
                    this.child(crate::shared::settings_view::setting_row(
                        tr("language.label"),
                        Some(tr("settings.language_hint")),
                        language_choice(store),
                        cx,
                    ))
                })
                .child(appearance.clone())
                .into_any_element()
        },
    ));
    if let Some(plugins) = plugins_entity(this, window, cx) {
        pages.push(
            SettingsPage::view(
                "plugins",
                Icon::new(Lucide::Puzzle),
                tr("plugins.title"),
                plugins,
            )
            .protected(),
        );
    }
    pages
}

/// Opens the language and appearance in the settings.
pub fn open_language<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    this.open_settings(Some("appearance"), window, cx);
}

/// The plugins panel, made once, where the browser runs plugins.
fn plugins_entity<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) -> Option<Entity<crate::shared::plugins::panel::PluginsPanel>> {
    use crate::shared::plugins::panel::{PluginsEvent, PluginsPanel};
    if this.extra.plugins.is_none() {
        let admin = this.backend.plugin_admin()?;
        let panel = cx.new(|cx| PluginsPanel::new(admin, window, cx));
        let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
            let PluginsEvent::RunCommand { plugin, command } = event;
            this.run_plugin_command(plugin, command, window, cx);
        });
        this.subscriptions.push(subscription);
        this.extra.plugins = Some(panel);
    }
    let panel = this.extra.plugins.clone()?;
    panel.update(cx, |panel, cx| panel.refresh(window, cx));
    Some(panel)
}

/// Opens the plugins in the settings: the installed plugins, what each may
/// do, and installing plugins from files and addresses.
pub fn open_plugins<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    this.open_settings(Some("plugins"), window, cx);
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
