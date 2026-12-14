//! Web-only workbench additions beyond [`crate::shared::workbench::SharedPanels`]:
//! guest display-name popover, browser file attachment picker, browser language
//! selector, and web settings pages.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Transport, WebBackend};
use crate::i18n::{tr, tr_with};
use crate::shared::settings_view::SettingsPage;
use crate::shared::workbench::Workbench;

type Bench<T> = Workbench<WebBackend<T>>;

/// Web-only workbench state beyond [`crate::shared::workbench::SharedPanels`].
pub struct WebPanels<T: Transport> {
    pub guest_name: Option<Entity<InputState>>,
    _guest_name_sub: Option<Subscription>,
    _marker: std::marker::PhantomData<T>,
}

impl<T: Transport> Default for WebPanels<T> {
    fn default() -> Self {
        Self {
            guest_name: None,
            _guest_name_sub: None,
            _marker: std::marker::PhantomData,
        }
    }
}

pub fn extra<T: Transport>(_window: &mut Window, _cx: &mut Context<Bench<T>>) -> WebPanels<T> {
    WebPanels::default()
}

impl<T: Transport> WebPanels<T> {
    /// Prepares the guest's display-name field, saving on Enter or blur.
    pub fn init_guest_name(
        &mut self,
        initial: String,
        window: &mut Window,
        cx: &mut Context<Bench<T>>,
    ) {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("guest.your_name"))
                .default_value(initial)
        });
        let sub = cx.subscribe_in(&input, window, |this, input, event, window, cx| {
            if !matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                return;
            }
            let name = input.read(cx).value().trim().to_owned();
            let current = this
                .backend
                .guest()
                .and_then(|guest| guest.display_name)
                .unwrap_or_default();
            if current == name {
                return;
            }
            let reply = this.backend.set_guest_display_name(name.clone());
            cx.spawn_in(window, async move |this, cx| {
                let result = reply.await;
                this.update_in(cx, |_, window, cx| match result {
                    Ok(()) => {
                        if !name.is_empty() {
                            window
                                .push_notification(tr_with("guest.named", &[("name", &name)]), cx);
                        }
                        cx.notify();
                    }
                    Err(error) => window.push_notification(error, cx),
                })
                .ok();
            })
            .detach();
        });
        self.guest_name = Some(input);
        self._guest_name_sub = Some(sub);
    }
}

/// Opens the notifications dialog on the web client.
pub fn open_notifications<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    crate::shared::notifications::open_notifications_dialog(
        this,
        |_| {},
        |this, window, cx| this.open_account(window, cx),
        window,
        cx,
    );
}

/// Bell button in the web client's status bar.
pub fn status_actions<T: Transport>(
    _workbench: &Bench<T>,
    cx: &mut Context<Bench<T>>,
) -> Vec<AnyElement> {
    vec![
        Button::new("open-notifications")
            .ghost()
            .small()
            .icon(gpui_kit::component::IconName::Bell)
            .label(tr("notifications.title"))
            .on_click(cx.listener(|this, _, window, cx| open_notifications(this, window, cx)))
            .into_any_element(),
    ]
}

/// The guest display-name popover and Comments command for a share link.
pub fn guest_document_commands<T: Transport>(
    this: &Bench<T>,
    cx: &mut Context<Bench<T>>,
) -> Vec<AnyElement> {
    let mut commands = Vec::new();
    if let (Some(guest), Some(name_input)) = (this.backend.guest(), this.extra.guest_name.clone()) {
        let level_text = if guest.revoked {
            tr("guest.turned_off")
        } else {
            match guest.level {
                refmd_web_api::ShareLevel::View => tr("guest.view_only"),
                refmd_web_api::ShareLevel::Comment => tr("guest.can_comment"),
                refmd_web_api::ShareLevel::Edit => tr("guest.can_edit"),
            }
        };
        let display_name = guest.display_name.clone().unwrap_or_default();
        let trigger = Button::new("guest-name-trigger")
            .ghost()
            .small()
            .icon(gpui_kit::component::Icon::new(
                gpui_kit::assets::IconName::User,
            ))
            .when(!display_name.is_empty(), |btn| btn.label(display_name))
            .tooltip(tr("guest.your_name"))
            .accessibility_label(tr("guest.your_name"));
        commands.push(
            Popover::new("guest-name-popover")
                .anchor(Anchor::TopRight)
                .trigger(trigger)
                .content(move |_, _, cx| {
                    v_flex()
                        .w(rems(15.))
                        .gap_2()
                        .child(
                            Label::new(level_text.clone())
                                .text_xs()
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(Input::new(&name_input).small())
                })
                .into_any_element(),
        );
    }
    if this.editor.is_some() {
        commands.push(this.comments_toggle_button(cx));
    }
    commands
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
    let account = this.account_entity(window, cx);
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
    if let Some(plugins) = this.plugins_entity(window, cx) {
        pages.push(
            SettingsPage::view(
                "plugins",
                Icon::new(Lucide::Puzzle),
                tr("plugins.personal_title"),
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
