//! The web client's additions to the shared workbench: the members, sharing,
//! and devices sheets, and the trash.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::{Sizable as _, WindowExt as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Transport, WebBackend};
use crate::i18n::{tr, tr_with};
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
}

impl<T: Transport> Default for WebPanels<T> {
    fn default() -> Self {
        Self {
            members: None,
            sharing: None,
            devices: None,
            trash: None,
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
    let panel = cx.new(|cx| MembersPanel::new(backend, workspace, window, cx));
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
    window.open_sheet(cx, move |sheet, _, _| {
        sheet
            .title(name.clone())
            .size(px(440.))
            .child(panel.clone())
    });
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
    let panel = cx.new(|cx| SharingPanel::new(backend, workspace, resource, cx));
    this.extra.sharing = Some(panel.clone());
    let title = tr_with("tree.share_title", &[("name", &title)]);
    window.open_sheet(cx, move |sheet, _, _| {
        sheet
            .title(title.clone())
            .size(px(420.))
            .child(panel.clone())
    });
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
    let title = tr_with(
        "account.sheet_title",
        &[("server", &this.backend.label_text())],
    );
    window.open_sheet(cx, move |sheet, _, _| {
        sheet
            .title(title.clone())
            .size(px(420.))
            .child(panel.clone())
    });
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

/// The Share command for the open document, in its pane's header.
pub fn document_commands<T: Transport>(
    this: &Bench<T>,
    cx: &mut Context<Bench<T>>,
) -> Vec<AnyElement> {
    if this.editor.is_none() {
        return Vec::new();
    }
    vec![
        Button::new("share-document")
            .small()
            .ghost()
            .label(tr("tree.share"))
            .on_click(cx.listener(|this, _, window, cx| open_sharing(this, window, cx)))
            .into_any_element(),
    ]
}

/// The document menu's commands on the web: the document's tags and links.
pub fn document_menu<T: Transport>(this: &WeakEntity<Bench<T>>, menu: PopupMenu) -> PopupMenu {
    let details = this.clone();
    menu.item(
        PopupMenuItem::new(tr("tags.menu")).on_click(move |_, window, cx| {
            details
                .update(cx, |this, cx| {
                    crate::shared::tags::open_details(this, window, cx)
                })
                .ok();
        }),
    )
}

/// The choice of the interface's language: the browser's, or one of the
/// interface's.
pub fn language_choice(store: super::LanguageStore) -> AnyElement {
    use crate::i18n::Language;
    use gpui_kit::component::Selectable as _;
    let current = (store.chosen)();
    let options = std::iter::once((None, tr("language.system"))).chain(
        Language::all()
            .into_iter()
            .map(|language| (Some(language), SharedString::from(language.name()))),
    );
    h_flex()
        .id("language-choice")
        .gap_1()
        .flex_wrap()
        .justify_center()
        .children(options.enumerate().map(|(index, (choice, label))| {
            Button::new(("language-option", index))
                .xsmall()
                .ghost()
                .label(label)
                .selected(current == choice)
                .on_click(move |_, _, cx| {
                    (store.choose)(choice, cx);
                    cx.refresh_windows();
                })
        }))
        .into_any_element()
}

/// The web client's commands in the account menu: its account and devices,
/// and the interface's language.
pub fn account_menu<T: Transport>(
    this: &WeakEntity<Bench<T>>,
    menu: PopupMenu,
    cx: &App,
) -> PopupMenu {
    let account = this.clone();
    let store = this
        .upgrade()
        .and_then(|bench| bench.read(cx).backend.language.get());
    menu.item(
        PopupMenuItem::new(tr("account.menu")).on_click(move |_, window, cx| {
            account
                .update(cx, |this, cx| open_devices(this, window, cx))
                .ok();
        }),
    )
    .when_some(store, |menu, store| {
        menu.item(
            PopupMenuItem::new(tr("language.menu")).on_click(move |_, window, cx| {
                let appearance = cx.new(crate::shared::appearance_view::AppearancePanel::new);
                window.open_sheet(cx, move |sheet, _, _| {
                    sheet
                        .title(tr("language.label"))
                        .size(px(360.))
                        .child(language_choice(store))
                        .child(appearance.clone())
                });
            }),
        )
    })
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
}
