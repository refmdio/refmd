//! The appearance section of the preferences, shared by both clients:
//! light, dark, or the system's appearance (requirement F-APP-1), the theme
//! in use, installing themes from a file or an address, and an installed
//! theme's details, updates, and removal (F-APP-4, themes section 9).

mod browser;
mod details;
mod install;
mod settings;
#[cfg(test)]
mod tests;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::InputState;
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::appearance::{Appearance, Mode, ThemeChoice, Update};
use crate::shared::theme_store::InstalledTheme;
use crate::shared::workbench::section_heading;

use browser::open_theme_browser_dialog;
use settings::SettingsForm;

fn mode_label(mode: Mode) -> SharedString {
    match mode {
        Mode::System => tr("appearance.system"),
        Mode::Light => tr("appearance.light"),
        Mode::Dark => tr("appearance.dark"),
    }
}

fn mode_id(mode: Mode) -> &'static str {
    match mode {
        Mode::System => "appearance-system",
        Mode::Light => "appearance-light",
        Mode::Dark => "appearance-dark",
    }
}

/// The choice of light, dark, or the system's appearance.
fn mode_choice(mode: Mode, cx: &App) -> impl IntoElement {
    h_flex().child(
        crate::shared::workbench::segmented("appearance-mode", tr("appearance.label"), cx)
            .children(Mode::ALL.into_iter().map(|option| {
                crate::shared::workbench::segment(
                    mode_id(option),
                    mode_label(option),
                    mode == option,
                    cx,
                )
                .on_click(move |_, window, cx| Appearance::choose_mode(option, Some(window), cx))
            })),
    )
}

/// What the panel reports about the last action.
#[derive(Clone)]
enum Status {
    None,
    Working,
    Done(SharedString),
    Failed(SharedString),
}

/// The appearance section.
pub struct AppearancePanel {
    /// Only light, dark, or the system's appearance, as before sign-in;
    /// themes are chosen and installed in the preferences.
    compact: bool,
    status: Status,
    form: Option<SettingsForm>,
    /// An update found for the installed theme in use.
    update: Option<(String, Update)>,
    /// The address field, made when the panel is first drawn, whether it
    /// shows, and what is wrong with the address typed.
    address: Option<Entity<InputState>>,
    address_open: bool,
    address_error: Option<SharedString>,
    /// Whether the colors below the minimum contrast are listed.
    contrast_open: bool,
    _subscriptions: Vec<Subscription>,
}

impl AppearancePanel {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self {
            compact: false,
            status: Status::None,
            form: None,
            update: None,
            address: None,
            address_open: false,
            address_error: None,
            contrast_open: false,
            _subscriptions: Vec::new(),
        }
    }

    /// The section with only the choice of light, dark, or the system's
    /// appearance.
    #[cfg(any(not(target_arch = "wasm32"), test))]
    pub fn compact(cx: &mut Context<Self>) -> Self {
        Self {
            compact: true,
            ..Self::new(cx)
        }
    }
}

/// The menu of themes: the default and high-contrast themes, the themes
/// GPUI Kit publishes, and the installed ones, the one in use checked.
fn theme_menu(theme: &ThemeChoice, installed: &[InstalledTheme], cx: &App) -> impl IntoElement {
    let current = theme.clone();
    let installed: Vec<(ThemeChoice, SharedString)> = installed
        .iter()
        .map(|installed| {
            (
                ThemeChoice::Installed(installed.id.clone()),
                SharedString::from(installed.name.clone()),
            )
        })
        .collect();
    Button::new("theme-choice")
        .small()
        .outline()
        .label(theme.name(cx))
        .dropdown_caret(true)
        .accessibility_label(tr_with("theme.choice", &[("name", &theme.name(cx))]))
        .dropdown_menu(move |menu, _, _| {
            let item = |choice: ThemeChoice, label: SharedString| {
                PopupMenuItem::new(label)
                    .checked(choice == current)
                    .on_click(move |_, window, cx| {
                        Appearance::choose_theme(choice.clone(), Some(window), cx)
                    })
            };
            let mut menu = menu
                .scrollable(true)
                .max_h(px(420.))
                .item(item(ThemeChoice::Default, tr("theme.default")))
                .item(item(ThemeChoice::HighContrast, tr("theme.high_contrast")))
                .separator();
            for published in crate::shared::theme_builtin::published() {
                menu = menu.item(item(
                    ThemeChoice::Published(published.slug.clone()),
                    SharedString::from(published.name.clone()),
                ));
            }
            if !installed.is_empty() {
                menu = menu.separator();
            }
            for (choice, label) in &installed {
                menu = menu.item(item(choice.clone(), label.clone()));
            }
            menu
        })
}

impl Render for AppearancePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.compact {
            return v_flex()
                .id("appearance-section")
                .test_support()
                .gap_3()
                .child(section_heading("heading-appearance", tr("appearance.label")).text_sm())
                .child(mode_choice(Appearance::mode(cx), cx));
        }
        self.ensure_form(window, cx);
        // The field is made before it is first asked for, outside the menu
        // that asks for it.
        self.address_input(window, cx);
        let mode = Appearance::mode(cx);
        let theme = Appearance::theme(cx);
        let safe = Appearance::safe(cx);
        let installed = Appearance::installed(cx);
        let muted = cx.theme().muted_foreground;
        let selected_installed = match &theme {
            ThemeChoice::Installed(id) => installed
                .iter()
                .find(|installed| &installed.id == id)
                .cloned(),
            _ => None,
        };
        // Base appearance controls at the top, followed by a dedicated Theme
        // section with a card-grid browser dialog and installer.
        v_flex()
            .id("appearance-section")
            .test_support()
            .gap_5()
            .child(
                v_flex()
                    .gap_3()
                    .child(crate::shared::settings_view::setting_row(
                        tr("appearance.mode"),
                        None,
                        mode_choice(mode, cx),
                        cx,
                    ))
                    .child(crate::shared::settings_view::setting_row(
                        tr("appearance.show_ribbon"),
                        Some(tr("appearance.show_ribbon_hint")),
                        Switch::new("show-ribbon")
                            .checked(Appearance::show_ribbon(cx))
                            .accessibility_label(tr("appearance.show_ribbon"))
                            .on_click(|checked, _, cx| Appearance::set_show_ribbon(*checked, cx)),
                        cx,
                    ))
                    .child(crate::shared::settings_view::setting_row(
                        tr("theme.enforce_contrast"),
                        Some(tr("theme.enforce_contrast_hint")),
                        Switch::new("theme-enforce-contrast")
                            .checked(Appearance::enforce_contrast(cx))
                            .accessibility_label(tr("theme.enforce_contrast"))
                            .on_click(|checked, window, cx| {
                                Appearance::set_enforce_contrast(*checked, Some(window), cx)
                            }),
                        cx,
                    )),
            )
            // The theme in use, browsing the card grid, and installing one from
            // a file or an address.
            .child(
                v_flex()
                    .pt_4()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .gap_3()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(muted)
                            .child(tr("theme.label")),
                    )
                    .child(crate::shared::settings_view::setting_row(
                        tr("theme.label"),
                        Some(tr("theme.label_hint")),
                        h_flex()
                            .gap_2()
                            .child(theme_menu(&theme, &installed, cx))
                            .child(
                                Button::new("theme-manage")
                                    .small()
                                    .primary()
                                    .label(tr("theme.manage"))
                                    .on_click(|_, window, cx| {
                                        open_theme_browser_dialog(window, cx)
                                    }),
                            )
                            .child({
                                let (file, address) =
                                    (cx.entity().downgrade(), cx.entity().downgrade());
                                crate::shared::install_ui::install_button(
                                    "theme-install",
                                    matches!(self.status, Status::Working),
                                    move |window, cx| {
                                        file.update(cx, |this, cx| {
                                            this.install_from_file(window, cx)
                                        })
                                        .ok();
                                    },
                                    move |window, cx| {
                                        address
                                            .update(cx, |this, cx| this.show_address(window, cx))
                                            .ok();
                                    },
                                )
                            }),
                        cx,
                    ))
                    .when_some(
                        self.address.clone().filter(|_| self.address_open),
                        |this, input| {
                            this.child(crate::shared::install_ui::address_field(
                                "theme-address",
                                &input,
                                tr("theme.address_label"),
                                self.address_error.clone(),
                                matches!(self.status, Status::Working),
                                |this: &mut Self, window, cx| this.install_from_address(window, cx),
                                |this: &mut Self, _, cx| this.close_address(cx),
                                cx,
                            ))
                        },
                    )
                    .map(|this| match &self.status {
                        Status::None => this,
                        Status::Working => this.child(crate::shared::install_ui::status_line(
                            "theme-status",
                            tr("theme.working"),
                            false,
                            cx,
                        )),
                        Status::Done(text) => this.child(crate::shared::install_ui::status_line(
                            "theme-status",
                            text.clone(),
                            false,
                            cx,
                        )),
                        Status::Failed(text) => this.child(crate::shared::install_ui::status_line(
                            "theme-status",
                            text.clone(),
                            true,
                            cx,
                        )),
                    })
                    .when(safe, |this| {
                        this.child(
                            Label::new(tr("theme.default_in_use"))
                                .text_sm()
                                .text_color(muted),
                        )
                    })
                    .when_some(selected_installed.filter(|_| !safe), |this, installed| {
                        this.child(self.render_details(&installed, cx))
                    })
                    .when_some(
                        match &theme {
                            ThemeChoice::Published(slug) if !safe => {
                                crate::shared::theme_builtin::find(slug)
                            }
                            _ => None,
                        },
                        |this, published| this.child(self.render_published(published, cx)),
                    ),
            )
    }
}
