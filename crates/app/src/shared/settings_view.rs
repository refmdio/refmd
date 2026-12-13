//! Dialogs of pages: one large dialog with its pages listed on the left
//! and the chosen page beside them. The settings are one, with the account,
//! the appearance, the plugins, and the keyboard shortcuts; a workspace's
//! members, audit log, trash, and transfers are another, so that what
//! belongs together is shown alike. The clients add their pages.

use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::theme_parts::{
    dialog_part, dialog_part_then, protect_controls, protected_surface, release_protected_page,
};
use super::workbench::{Hooks, Workbench};
use crate::i18n::{tr, tr_with};

type Content = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

/// A page of a dialog of pages, such as the settings.
#[derive(Clone)]
pub struct SettingsPage {
    pub id: SharedString,
    pub icon: Icon,
    pub label: SharedString,
    /// Optional sidebar section heading rendered above a group of pages
    /// (for example, plugin settings panels below the built-in pages).
    section: Option<SharedString>,
    /// Whether the page is drawn as a protected surface (themes section 8),
    /// as the account's and the plugins' permissions are.
    protected: bool,
    content: Content,
}

impl SettingsPage {
    pub fn new(
        id: impl Into<SharedString>,
        icon: impl Into<Icon>,
        label: impl Into<SharedString>,
        content: impl Fn(&mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            icon: icon.into(),
            label: label.into(),
            section: None,
            protected: false,
            content: Rc::new(content),
        }
    }

    /// Places this page under a sidebar section heading in [`PagedView`].
    pub fn in_section(mut self, section: impl Into<SharedString>) -> Self {
        self.section = Some(section.into());
        self
    }

    /// Draws the page as a protected surface, in the theme's colors raised
    /// to the minimum contrast while it is shown.
    pub fn protected(mut self) -> Self {
        self.protected = true;
        self
    }

    /// A page that shows one view.
    pub fn view(
        id: impl Into<SharedString>,
        icon: impl Into<Icon>,
        label: impl Into<SharedString>,
        view: impl Into<AnyView>,
    ) -> Self {
        let view: AnyView = view.into();
        Self::new(id, icon, label, move |_, _| view.clone().into_any_element())
    }
}

/// A setting: its name and what it does at the start, its control at the
/// end.
pub fn setting_row(
    name: impl Into<SharedString>,
    description: Option<SharedString>,
    control: impl IntoElement,
    cx: &App,
) -> AnyElement {
    h_flex()
        .w_full()
        .gap_4()
        .items_center()
        .justify_between()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(div().text_sm().child(name.into()))
                .when_some(description, |this, description| {
                    this.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(description),
                    )
                }),
        )
        .child(div().flex_none().child(control))
        .into_any_element()
}

/// Clamps a preferred dialog width so it never overflows narrow mobile viewports.
pub fn clamp_dialog_width(preferred: Pixels, window: &Window) -> Pixels {
    preferred.min((window.viewport_size().width - px(24.)).max(px(280.)))
}

/// The pages of a dialog and the one shown.
pub struct PagedView {
    /// What the list of pages is named, and the heading above it, if any.
    label: SharedString,
    group: Option<SharedString>,
    pages: Vec<SettingsPage>,
    selected: usize,
    /// In narrow (mobile) viewports, whether the page list is shown instead of
    /// the selected page's detail view.
    mobile_list: bool,
    focus: FocusHandle,
}

impl PagedView {
    pub fn new(
        label: SharedString,
        group: Option<SharedString>,
        pages: Vec<SettingsPage>,
        selected: usize,
        cx: &mut Context<Self>,
    ) -> Self {
        let view = Self {
            label,
            group,
            selected: selected.min(pages.len().saturating_sub(1)),
            pages,
            mobile_list: selected == 0,
            focus: cx.focus_handle().tab_stop(true),
        };
        if view
            .pages
            .get(view.selected)
            .is_some_and(|page| page.protected)
        {
            protect_controls(cx);
        }
        view
    }

    /// Shows the page at `index`, raising the theme's colors while a
    /// protected page is shown and restoring them when it gives way.
    fn show(&mut self, index: usize, cx: &mut Context<Self>) {
        let was = self
            .pages
            .get(self.selected)
            .is_some_and(|page| page.protected);
        self.selected = index.min(self.pages.len().saturating_sub(1));
        self.mobile_list = false;
        let is = self
            .pages
            .get(self.selected)
            .is_some_and(|page| page.protected);
        if is {
            protect_controls(cx);
        } else if was {
            release_protected_page(cx);
        }
        cx.notify();
    }

    /// The page shown, by its id.
    pub fn selected(&self) -> Option<&str> {
        self.pages.get(self.selected).map(|page| page.id.as_ref())
    }

    /// Shows a page, by its id. Returns `true` if a matching page exists.
    pub fn select(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        if let Some(index) = self.pages.iter().position(|page| page.id.as_ref() == id) {
            self.show(index, cx);
            true
        } else {
            false
        }
    }
}

/// The width of the list of pages, in rem.
const NAV: f32 = 14.0625;

impl Render for PagedView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let count = self.pages.len();
        let selected = self.selected;
        let page = self.pages.get(selected).cloned();
        let narrow = window.viewport_size().width < px(680.);
        let height = if narrow {
            (window.viewport_size().height - px(140.)).clamp(px(300.), px(720.))
        } else {
            (window.viewport_size().height - px(200.)).clamp(px(320.), px(720.))
        };
        let nav = v_flex()
            .id("settings-pages")
            .role(Role::TabList)
            .aria_label(self.label.clone())
            .test_support()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                let step: isize = match event.keystroke.key.as_str() {
                    "down" => 1,
                    "up" => -1,
                    _ => return,
                };
                cx.stop_propagation();
                let next = (this.selected as isize + step).clamp(0, count as isize - 1);
                this.show(next as usize, cx);
            }))
            .when(!narrow, |this| {
                this.w(rems(NAV))
                    .flex_none()
                    .border_r_1()
                    .border_color(theme.border)
            })
            .when(narrow, |this| this.w_full())
            .h_full()
            .overflow_y_scroll()
            .px_2()
            .py_3()
            .gap_0p5()
            .when_some(self.group.clone(), |this, group| {
                this.child(
                    div()
                        .px_2()
                        .pb_1()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child(group),
                )
            })
            .children({
                let mut items: Vec<AnyElement> = Vec::with_capacity(self.pages.len());
                let mut current_section: Option<&SharedString> = None;
                for (index, page) in self.pages.iter().enumerate() {
                    if let Some(section) = page.section.as_ref()
                        && current_section != Some(section)
                    {
                        current_section = Some(section);
                        items.push(
                            div()
                                .pt_3()
                                .px_2()
                                .pb_1()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.muted_foreground)
                                .child(section.clone())
                                .into_any_element(),
                        );
                    }
                    let on = index == selected;
                    items.push(
                        div()
                            .id(("settings-page", index))
                            .role(Role::Tab)
                            .aria_label(page.label.clone())
                            .aria_selected(on)
                            .test_support()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when(narrow, |this| this.h(px(42.)))
                            .when(!narrow, |this| this.h(rems(1.6875)))
                            .px_2()
                            .rounded(rems(0.5))
                            .text_size(rems(0.875))
                            // The shown page and the one under the pointer are
                            // tinted with the text's color.
                            .when(on, |this| this.bg(theme.foreground.opacity(0.067)))
                            .when(!on, |this| {
                                this.hover(|this| this.bg(theme.foreground.opacity(0.067)))
                            })
                            .child(page.icon.clone().small().text_color(theme.muted_foreground))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(page.label.clone()),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| this.show(index, cx)))
                            .into_any_element(),
                    );
                }
                items
            });
        let content = page.map(|page| {
            let back_button = narrow.then(|| {
                Button::new("settings-mobile-back")
                    .ghost()
                    .icon(gpui_kit::assets::IconName::ChevronLeft)
                    .label(self.label.clone())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.mobile_list = true;
                        cx.notify();
                    }))
            });
            let column = v_flex()
                .id("settings-content")
                .role(Role::TabPanel)
                .aria_label(page.label.clone())
                .test_support()
                .size_full()
                .overflow_y_scroll()
                .when(!narrow, |this| this.px_8().py_6())
                .when(narrow, |this| this.px_4().py_4())
                .gap_4()
                .when_some(back_button, |this, btn| this.child(btn))
                .child(
                    div()
                        .id("settings-heading")
                        .role(Role::Heading)
                        .aria_level(2)
                        .test_support()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(page.label.clone()),
                )
                .child((page.content)(window, cx));
            // A protected page is protected as a whole, heading and all, in
            // the colors of the dialog's surface raised to the minimum
            // contrast, so that it shows no box of other colors within the
            // dialog.
            let pane = if page.protected {
                protected_surface(false, cx).id("protected-page")
            } else {
                div().id("page")
            };
            pane.test_support()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(column)
        });
        if narrow {
            let body: AnyElement = if self.mobile_list {
                nav.into_any_element()
            } else {
                content
                    .map(|c| c.into_any_element())
                    .unwrap_or_else(|| nav.into_any_element())
            };
            return div().id("settings").w_full().h(height).child(body);
        }
        h_flex()
            .id("settings")
            .w_full()
            .h(height)
            .child(nav)
            .children(content)
    }
}

/// Dedicated Pure Lua plugins manager view shown inside a modal dialog.
/// Adding or editing a plugin closes the dialogs and opens the Lua module in
/// the main editor area.
struct NvimPluginsDialog<B: Hooks> {
    workbench: WeakEntity<Workbench<B>>,
    plugin_name: Entity<gpui_kit::component::input::InputState>,
}

impl<B: Hooks> NvimPluginsDialog<B> {
    fn new(
        workbench: WeakEntity<Workbench<B>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        use gpui_kit::component::input::InputState;
        let plugin_name = cx
            .new(|cx| InputState::new(window, cx).placeholder(tr("nvim.plugin_name_placeholder")));
        Self {
            workbench,
            plugin_name,
        }
    }
}

impl<B: Hooks> Render for NvimPluginsDialog<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_kit::component::button::ButtonVariants as _;
        use gpui_kit::component::input::Input;

        let mono = cx.theme().mono_font_family.clone();
        let plugins = self
            .workbench
            .upgrade()
            .map(|wb| wb.read(cx).nvim_plugins.clone())
            .unwrap_or_default();

        let wb_import = self.workbench.clone();
        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .w_full()
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr("nvim.plugins_hint")),
                    )
                    .child(
                        Button::new("nvim-plugin-import-zip")
                            .small()
                            .primary()
                            .label(tr("nvim.plugin_import_zip"))
                            .on_click(move |_, window, cx| {
                                wb_import
                                    .update(cx, |wb, cx| wb.import_nvim_plugin_zip(window, cx))
                                    .ok();
                            }),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.plugin_name)
                                .small()
                                .font_family(mono.clone())
                                .aria_label(tr("nvim.plugin_name")),
                        ),
                    )
                    .child(
                        Button::new("nvim-plugin-add")
                            .small()
                            .label(tr("nvim.plugin_add"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                let name = this.plugin_name.read(cx).value().to_string();
                                let opened = this
                                    .workbench
                                    .update(cx, |wb, cx| {
                                        wb.open_nvim_plugin_editor(name, window, cx)
                                    })
                                    .unwrap_or(false);
                                if opened {
                                    // Close both this plugins dialog and the underlying Settings dialog.
                                    window.close_all_dialogs(cx);
                                }
                            })),
                    ),
            )
            .when(plugins.is_empty(), |list| {
                list.child(
                    div()
                        .py_6()
                        .text_center()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr("nvim.plugins_empty")),
                )
            })
            .children(plugins.into_iter().enumerate().map(|(i, plugin)| {
                let wb_edit = self.workbench.clone();
                let wb_remove = self.workbench.clone();
                let is_single = plugin.single_code().is_some();
                let module_count = plugin.modules.len();
                let name = plugin.name;
                let module = plugin.module;
                let name_for_edit = name.clone();
                let name_for_remove = name.clone();
                let subtitle = if module_count > 1 {
                    format!("require(\"{module}\") · {module_count} files")
                } else {
                    format!("require(\"{module}\")")
                };
                h_flex()
                    .w_full()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().border)
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(div().text_sm().truncate().child(name))
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(mono.clone())
                                    .text_color(cx.theme().muted_foreground)
                                    .truncate()
                                    .child(subtitle),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .when(is_single, |row| {
                                row.child(
                                    Button::new(ElementId::NamedInteger(
                                        "nvim-plugin-edit".into(),
                                        i as u64,
                                    ))
                                    .ghost()
                                    .xsmall()
                                    .label(tr("nvim.plugin_edit"))
                                    .on_click(
                                        move |_, window, cx| {
                                            let opened = wb_edit
                                                .update(cx, |wb, cx| {
                                                    wb.open_nvim_plugin_editor(
                                                        name_for_edit.clone(),
                                                        window,
                                                        cx,
                                                    )
                                                })
                                                .unwrap_or(false);
                                            if opened {
                                                window.close_all_dialogs(cx);
                                            }
                                        },
                                    ),
                                )
                            })
                            .child(
                                Button::new(ElementId::NamedInteger(
                                    "nvim-plugin-remove".into(),
                                    i as u64,
                                ))
                                .ghost()
                                .xsmall()
                                .label(tr("nvim.plugin_remove"))
                                .on_click(move |_, window, cx| {
                                    wb_remove
                                        .update(cx, |this, cx| {
                                            this.remove_nvim_plugin(&name_for_remove, window, cx)
                                        })
                                        .ok();
                                }),
                            ),
                    )
            }))
            .child(
                h_flex().pt_1().justify_end().child(
                    Button::new("nvim-plugins-close")
                        .small()
                        .label(tr("common.close"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
            .into_any_element()
    }
}

/// Opens the dedicated Pure Lua plugins manager dialog.
fn open_nvim_plugins_dialog<B: Hooks>(
    workbench: WeakEntity<Workbench<B>>,
    window: &mut Window,
    cx: &mut App,
) {
    let view = cx.new(|cx| NvimPluginsDialog::new(workbench, window, cx));
    let width = cx.theme().font_size * 34.;
    window.open_dialog(
        cx,
        dialog_part(move |dialog, window, _| {
            let width = width.min(window.viewport_size().width - px(48.));
            dialog
                .title(tr("nvim.plugins_title"))
                .w(width)
                .centered()
                .on_ok(|_, _, _| false)
                .child(view.clone())
        }),
    );
}

/// Settings view for the built-in Daily notes core plugin.
struct DailyNotesSettingsView<B: Hooks> {
    workbench: WeakEntity<Workbench<B>>,
    date_format: Entity<gpui_kit::component::input::InputState>,
    _subs: Vec<Subscription>,
}

impl<B: Hooks> DailyNotesSettingsView<B> {
    fn new(
        workbench: WeakEntity<Workbench<B>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        use gpui_kit::component::input::{InputEvent, InputState};
        let initial = workbench
            .upgrade()
            .map(|wb| {
                wb.read(cx)
                    .core_plugins
                    .daily_notes_config
                    .date_format
                    .clone()
            })
            .unwrap_or_default();
        let date_format = cx.new(|cx| {
            let mut state =
                InputState::new(window, cx).placeholder(super::core_plugins::DEFAULT_DATE_FORMAT);
            if !initial.is_empty() {
                state.set_value(initial, window, cx);
            }
            state
        });
        let wb_sub = workbench.clone();
        let sub = cx.subscribe_in(&date_format, window, move |_, input, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                let value = input.read(cx).value().to_string();
                wb_sub
                    .update(cx, |wb, cx| {
                        wb.update_daily_notes_config(|cfg| cfg.date_format = value, cx)
                    })
                    .ok();
                cx.notify();
            }
        });
        Self {
            workbench,
            date_format,
            _subs: vec![sub],
        }
    }
}

impl<B: Hooks> Render for DailyNotesSettingsView<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_kit::component::input::Input;
        use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};

        let (cfg, folders, notes) = self
            .workbench
            .upgrade()
            .map(|wb| {
                let read = wb.read(cx);
                (
                    read.core_plugins.daily_notes_config.clone(),
                    super::core_plugins::all_folder_paths(&read.documents),
                    super::core_plugins::all_note_paths(&read.documents),
                )
            })
            .unwrap_or_default();

        let now_ms = super::text::now_millis() as i64;
        let preview = super::core_plugins::format_moment_local(now_ms, cfg.effective_date_format());
        let date_hint = format!(
            "{} ({})",
            tr("daily_notes.date_format_hint"),
            tr_with("core_plugins.format_preview", &[("value", &preview)])
        );

        let folder_label: SharedString = if cfg.folder.trim().is_empty() {
            tr("daily_notes.folder_auto")
        } else {
            SharedString::from(cfg.folder.clone())
        };
        let current_folder = cfg.folder.clone();
        let wb_folder = self.workbench.clone();
        let folder_menu = Button::new("daily-notes-folder")
            .small()
            .outline()
            .label(folder_label)
            .dropdown_caret(true)
            .accessibility_label(tr("daily_notes.folder"))
            .dropdown_menu(move |mut menu, _, _| {
                let wb_clear = wb_folder.clone();
                menu = menu.item(
                    PopupMenuItem::new(tr("daily_notes.folder_auto"))
                        .checked(current_folder.trim().is_empty())
                        .on_click(move |_, _, cx| {
                            wb_clear
                                .update(cx, |wb, cx| {
                                    wb.update_daily_notes_config(|c| c.folder.clear(), cx)
                                })
                                .ok();
                        }),
                );
                for (_, path) in &folders {
                    let chosen = path.clone();
                    let checked = current_folder.trim().eq_ignore_ascii_case(&chosen);
                    let wb_set = wb_folder.clone();
                    menu = menu.item(PopupMenuItem::new(path.clone()).checked(checked).on_click(
                        move |_, _, cx| {
                            let chosen = chosen.clone();
                            wb_set
                                .update(cx, |wb, cx| {
                                    wb.update_daily_notes_config(|c| c.folder = chosen, cx)
                                })
                                .ok();
                        },
                    ));
                }
                menu
            });

        let template_label: SharedString = if cfg.template.trim().is_empty() {
            tr("daily_notes.template_auto")
        } else {
            SharedString::from(cfg.template.clone())
        };
        let current_template = cfg.template.clone();
        let wb_template = self.workbench.clone();
        let template_menu = Button::new("daily-notes-template")
            .small()
            .outline()
            .label(template_label)
            .dropdown_caret(true)
            .accessibility_label(tr("daily_notes.template"))
            .dropdown_menu(move |mut menu, _, _| {
                let wb_clear = wb_template.clone();
                menu = menu.item(
                    PopupMenuItem::new(tr("daily_notes.template_auto"))
                        .checked(current_template.trim().is_empty())
                        .on_click(move |_, _, cx| {
                            wb_clear
                                .update(cx, |wb, cx| {
                                    wb.update_daily_notes_config(|c| c.template.clear(), cx)
                                })
                                .ok();
                        }),
                );
                for (_, path) in &notes {
                    let chosen = path.clone();
                    let checked = current_template.trim().eq_ignore_ascii_case(&chosen);
                    let wb_set = wb_template.clone();
                    menu = menu.item(PopupMenuItem::new(path.clone()).checked(checked).on_click(
                        move |_, _, cx| {
                            let chosen = chosen.clone();
                            wb_set
                                .update(cx, |wb, cx| {
                                    wb.update_daily_notes_config(|c| c.template = chosen, cx)
                                })
                                .ok();
                        },
                    ));
                }
                menu
            });

        let wb_startup = self.workbench.clone();
        v_flex()
            .gap_5()
            .child(setting_row(
                tr("daily_notes.date_format"),
                Some(SharedString::from(date_hint)),
                div().w(rems(11.)).child(
                    Input::new(&self.date_format)
                        .id("daily-notes-date-format")
                        .small()
                        .aria_label(tr("daily_notes.date_format")),
                ),
                cx,
            ))
            .child(setting_row(
                tr("daily_notes.folder"),
                Some(tr("daily_notes.folder_hint")),
                folder_menu,
                cx,
            ))
            .child(setting_row(
                tr("daily_notes.template"),
                Some(tr("daily_notes.template_hint")),
                template_menu,
                cx,
            ))
            .child(setting_row(
                tr("daily_notes.open_on_startup"),
                Some(tr("daily_notes.open_on_startup_hint")),
                Switch::new("daily-notes-open-on-startup")
                    .checked(cfg.open_on_startup)
                    .accessibility_label(tr("daily_notes.open_on_startup"))
                    .on_click(move |checked, _, cx| {
                        let enabled = *checked;
                        wb_startup
                            .update(cx, |wb, cx| {
                                wb.update_daily_notes_config(|c| c.open_on_startup = enabled, cx)
                            })
                            .ok();
                    }),
                cx,
            ))
            .into_any_element()
    }
}

/// Settings view for the built-in Templates core plugin.
struct TemplatesSettingsView<B: Hooks> {
    workbench: WeakEntity<Workbench<B>>,
    date_format: Entity<gpui_kit::component::input::InputState>,
    time_format: Entity<gpui_kit::component::input::InputState>,
    _subs: Vec<Subscription>,
}

impl<B: Hooks> TemplatesSettingsView<B> {
    fn new(
        workbench: WeakEntity<Workbench<B>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        use gpui_kit::component::input::{InputEvent, InputState};
        let (initial_date, initial_time) = workbench
            .upgrade()
            .map(|wb| {
                let cfg = &wb.read(cx).core_plugins.templates_config;
                (cfg.date_format.clone(), cfg.time_format.clone())
            })
            .unwrap_or_default();
        let date_format = cx.new(|cx| {
            let mut state =
                InputState::new(window, cx).placeholder(super::core_plugins::DEFAULT_DATE_FORMAT);
            if !initial_date.is_empty() {
                state.set_value(initial_date, window, cx);
            }
            state
        });
        let time_format = cx.new(|cx| {
            let mut state =
                InputState::new(window, cx).placeholder(super::core_plugins::DEFAULT_TIME_FORMAT);
            if !initial_time.is_empty() {
                state.set_value(initial_time, window, cx);
            }
            state
        });
        let wb_date = workbench.clone();
        let sub_date = cx.subscribe_in(&date_format, window, move |_, input, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                let value = input.read(cx).value().to_string();
                wb_date
                    .update(cx, |wb, cx| {
                        wb.update_templates_config(|cfg| cfg.date_format = value, cx)
                    })
                    .ok();
                cx.notify();
            }
        });
        let wb_time = workbench.clone();
        let sub_time = cx.subscribe_in(&time_format, window, move |_, input, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                let value = input.read(cx).value().to_string();
                wb_time
                    .update(cx, |wb, cx| {
                        wb.update_templates_config(|cfg| cfg.time_format = value, cx)
                    })
                    .ok();
                cx.notify();
            }
        });
        Self {
            workbench,
            date_format,
            time_format,
            _subs: vec![sub_date, sub_time],
        }
    }
}

impl<B: Hooks> Render for TemplatesSettingsView<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_kit::component::input::Input;
        use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};

        let (cfg, folders) = self
            .workbench
            .upgrade()
            .map(|wb| {
                let read = wb.read(cx);
                (
                    read.core_plugins.templates_config.clone(),
                    super::core_plugins::all_folder_paths(&read.documents),
                )
            })
            .unwrap_or_default();

        let now_ms = super::text::now_millis() as i64;
        let date_preview =
            super::core_plugins::format_moment_local(now_ms, cfg.effective_date_format());
        let time_preview =
            super::core_plugins::format_moment_local(now_ms, cfg.effective_time_format());
        let date_hint = format!(
            "{} ({})",
            tr("templates.date_format_hint"),
            tr_with("core_plugins.format_preview", &[("value", &date_preview)])
        );
        let time_hint = format!(
            "{} ({})",
            tr("templates.time_format_hint"),
            tr_with("core_plugins.format_preview", &[("value", &time_preview)])
        );

        let folder_label: SharedString = if cfg.folder.trim().is_empty() {
            tr("templates.folder_auto")
        } else {
            SharedString::from(cfg.folder.clone())
        };
        let current_folder = cfg.folder.clone();
        let wb_folder = self.workbench.clone();
        let folder_menu = Button::new("templates-folder")
            .small()
            .outline()
            .label(folder_label)
            .dropdown_caret(true)
            .accessibility_label(tr("templates.folder"))
            .dropdown_menu(move |mut menu, _, _| {
                let wb_clear = wb_folder.clone();
                menu = menu.item(
                    PopupMenuItem::new(tr("templates.folder_auto"))
                        .checked(current_folder.trim().is_empty())
                        .on_click(move |_, _, cx| {
                            wb_clear
                                .update(cx, |wb, cx| {
                                    wb.update_templates_config(|c| c.folder.clear(), cx)
                                })
                                .ok();
                        }),
                );
                for (_, path) in &folders {
                    let chosen = path.clone();
                    let checked = current_folder.trim().eq_ignore_ascii_case(&chosen);
                    let wb_set = wb_folder.clone();
                    menu = menu.item(PopupMenuItem::new(path.clone()).checked(checked).on_click(
                        move |_, _, cx| {
                            let chosen = chosen.clone();
                            wb_set
                                .update(cx, |wb, cx| {
                                    wb.update_templates_config(|c| c.folder = chosen, cx)
                                })
                                .ok();
                        },
                    ));
                }
                menu
            });

        v_flex()
            .gap_5()
            .child(setting_row(
                tr("templates.folder"),
                Some(tr("templates.folder_hint")),
                folder_menu,
                cx,
            ))
            .child(setting_row(
                tr("templates.date_format"),
                Some(SharedString::from(date_hint)),
                div().w(rems(11.)).child(
                    Input::new(&self.date_format)
                        .id("templates-date-format")
                        .small()
                        .aria_label(tr("templates.date_format")),
                ),
                cx,
            ))
            .child(setting_row(
                tr("templates.time_format"),
                Some(SharedString::from(time_hint)),
                div().w(rems(11.)).child(
                    Input::new(&self.time_format)
                        .id("templates-time-format")
                        .small()
                        .aria_label(tr("templates.time_format")),
                ),
                cx,
            ))
            .into_any_element()
    }
}

/// Built-in core plugins that users can individually toggle on or off.
fn core_plugins_page<B: Hooks>(workbench: WeakEntity<Workbench<B>>) -> SettingsPage {
    SettingsPage::new(
        "core-plugins",
        Icon::new(gpui_kit::assets::IconName::SlidersHorizontal),
        tr("core_plugins.title"),
        move |_, cx| {
            let current = workbench
                .upgrade()
                .map(|wb| wb.read(cx).core_plugins.clone())
                .unwrap_or_default();
            let mut list = v_flex().gap_4().child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr("core_plugins.hint")),
            );
            for id in super::core_plugins::CorePluginId::ALL {
                let checked = current.is_enabled(id);
                let wb = workbench.clone();
                let switch_id = SharedString::from(format!("core-plugin-{}", id.key()));
                let settings_page_id = match id {
                    super::core_plugins::CorePluginId::DailyNotes => Some("core:daily-notes"),
                    super::core_plugins::CorePluginId::Templates => Some("core:templates"),
                    _ => None,
                };
                let wb_nav = workbench.clone();
                let control = h_flex()
                    .items_center()
                    .gap_2()
                    .when(checked && settings_page_id.is_some(), |row| {
                        let page_id = settings_page_id.unwrap();
                        let btn_id = SharedString::from(format!("core-plugin-config-{}", id.key()));
                        row.child(
                            Button::new(btn_id)
                                .ghost()
                                .small()
                                .icon(Icon::new(gpui_kit::assets::IconName::Settings).small())
                                .tooltip(tr("core_plugins.configure"))
                                .accessibility_label(tr("core_plugins.configure"))
                                .on_click(move |_, window, cx| {
                                    wb_nav
                                        .update(cx, |this, cx| {
                                            this.open_core_plugin_settings(page_id, window, cx)
                                        })
                                        .ok();
                                }),
                        )
                    })
                    .child(
                        gpui_kit::component::switch::Switch::new(switch_id)
                            .checked(checked)
                            .accessibility_label(tr(id.title_key()))
                            .on_click(move |checked, _, cx| {
                                let enabled = *checked;
                                wb.update(cx, |this, cx| this.set_core_plugin(id, enabled, cx))
                                    .ok();
                            }),
                    );
                list = list.child(setting_row(
                    tr(id.title_key()),
                    Some(tr(id.hint_key())),
                    control,
                    cx,
                ));
            }
            list.into_any_element()
        },
    )
}

/// The settings of the editor: how documents open and optional Neovim mode.
fn editor_page<B: Hooks>(workbench: WeakEntity<Workbench<B>>) -> SettingsPage {
    SettingsPage::new(
        "editor",
        Icon::new(gpui_kit::assets::IconName::FileText),
        tr("settings.editor"),
        move |_, cx| {
            let (current, nvim_enabled, nvim_rel) = workbench
                .upgrade()
                .map(|wb| {
                    let read = wb.read(cx);
                    (
                        read.editing.open_mode,
                        read.nvim_enabled,
                        read.nvim_relative_line_numbers,
                    )
                })
                .unwrap_or_default();
            let wb_mode = workbench.clone();
            let wb_nvim = workbench.clone();
            let wb_rel = workbench.clone();
            let wb_init = workbench.clone();
            let wb_plugins = workbench.clone();
            v_flex()
                .gap_5()
                .child(setting_row(
                    tr("editor.open_mode"),
                    Some(tr("editor.open_mode_hint")),
                    open_mode_menu(current, move |mode, cx| {
                        wb_mode
                            .update(cx, |this, cx| this.set_open_mode(mode, cx))
                            .ok();
                    }),
                    cx,
                ))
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
                                .text_color(cx.theme().muted_foreground)
                                .child(tr("nvim.title")),
                        )
                        .child(setting_row(
                            tr("nvim.enable"),
                            Some(tr("nvim.enable_hint")),
                            gpui_kit::component::switch::Switch::new("nvim-mode-toggle")
                                .checked(nvim_enabled)
                                .accessibility_label(tr("nvim.enable"))
                                .on_click(move |checked, window, cx| {
                                    let enabled = *checked;
                                    wb_nvim
                                        .update(cx, |this, cx| {
                                            this.set_nvim_mode(enabled, window, cx)
                                        })
                                        .ok();
                                }),
                            cx,
                        ))
                        .when(nvim_enabled, |this| {
                            this.child(
                                v_flex()
                                    .ml_2()
                                    .pl_3()
                                    .border_l_2()
                                    .border_color(cx.theme().border)
                                    .gap_3()
                                    .child(setting_row(
                                        tr("nvim.relative_line_numbers"),
                                        Some(tr("nvim.relative_line_numbers_hint")),
                                        gpui_kit::component::switch::Switch::new(
                                            "nvim-relative-lines-toggle",
                                        )
                                        .checked(nvim_rel)
                                        .accessibility_label(tr("nvim.relative_line_numbers"))
                                        .on_click(
                                            move |checked, _, cx| {
                                                let enabled = *checked;
                                                wb_rel
                                                    .update(cx, |this, cx| {
                                                        this.set_nvim_relative_line_numbers(
                                                            enabled, cx,
                                                        )
                                                    })
                                                    .ok();
                                            },
                                        ),
                                        cx,
                                    ))
                                    .child(setting_row(
                                        tr("nvim.init_lua"),
                                        Some(tr("nvim.init_lua_hint")),
                                        Button::new("nvim-edit-init")
                                            .small()
                                            .label(tr("nvim.edit_init"))
                                            .on_click(move |_, window, cx| {
                                                window.close_all_dialogs(cx);
                                                wb_init
                                                    .update(cx, |wb, cx| {
                                                        wb.open_nvim_init_editor(window, cx)
                                                    })
                                                    .ok();
                                            }),
                                        cx,
                                    ))
                                    .child(setting_row(
                                        tr("nvim.plugins_title"),
                                        Some(tr("nvim.plugins_hint")),
                                        Button::new("nvim-manage-plugins")
                                            .small()
                                            .label(tr("nvim.manage_plugins"))
                                            .on_click(move |_, window, cx| {
                                                open_nvim_plugins_dialog(
                                                    wb_plugins.clone(),
                                                    window,
                                                    cx,
                                                );
                                            }),
                                        cx,
                                    )),
                            )
                        }),
                )
                .into_any_element()
        },
    )
}

/// The name of an open mode, as the settings list it.
fn open_mode_name(mode: super::layout::OpenMode) -> SharedString {
    use super::layout::OpenMode;
    tr(match mode {
        OpenMode::Plain => "tabs.mode_source",
        OpenMode::View => "tabs.mode_preview",
        OpenMode::Split => "tabs.split_view",
        OpenMode::Rendered => "tabs.mode_rendered",
    })
}

/// A menu of the open modes, the current one checked.
fn open_mode_menu(
    current: super::layout::OpenMode,
    choose: impl Fn(super::layout::OpenMode, &mut App) + 'static,
) -> impl IntoElement {
    use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
    let choose = Rc::new(choose);
    Button::new("open-mode")
        .small()
        .outline()
        .label(open_mode_name(current))
        .dropdown_caret(true)
        .accessibility_label(tr_with(
            "editor.open_mode_named",
            &[("name", &open_mode_name(current))],
        ))
        .dropdown_menu(move |mut menu, _, _| {
            for mode in super::layout::OpenMode::ALL {
                let choose = choose.clone();
                menu = menu.item(
                    PopupMenuItem::new(open_mode_name(mode))
                        .checked(mode == current)
                        .on_click(move |_, _, cx| choose(mode, cx)),
                );
            }
            menu
        })
}

/// Opens a dialog of pages titled `title`, at the page `page` when it is
/// one of them, and gives its list of pages focus.
pub fn open_paged_dialog(
    title: SharedString,
    group: Option<SharedString>,
    pages: Vec<SettingsPage>,
    page: Option<&str>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<PagedView> {
    let selected = page
        .and_then(|page| pages.iter().position(|candidate| candidate.id == page))
        .unwrap_or(0);
    let view = cx.new(|cx| PagedView::new(title.clone(), group, pages, selected, cx));
    let shown = view.clone();
    let width = cx.theme().font_size * 56.25;
    window.open_dialog(
        cx,
        dialog_part_then(
            move |dialog, window, _| {
                let width = width.min(window.viewport_size().width - px(48.));
                // In the middle of the window, which a fixed offset from its
                // top left only in windows of the dialog's own height. It has
                // nothing to confirm: Enter in one of its fields, which
                // reaches the dialog after the field, leaves it open.
                dialog
                    .title(title.clone())
                    .w(width)
                    .centered()
                    .on_ok(|_, _, _| false)
            },
            // The list and the page reach the dialog's sides, past the
            // padding its title keeps, so that each is inset evenly on both
            // of its sides and the page scrolls at the dialog's edge.
            move |mut dialog, window, _| {
                let (base, rem) = (window.text_style().font_size, window.rem_size());
                let padding = &gpui_kit::Styled::style(&mut dialog).padding;
                let side = |length: Option<DefiniteLength>| {
                    length.map_or(px(16.), |length| length.to_pixels(base, rem))
                };
                let (left, right) = (side(padding.left), side(padding.right));
                dialog.child(div().ml(-left).mr(-right).child(shown.clone()))
            },
        ),
    );
    let focus = view.read(cx).focus.clone();
    window.defer(cx, move |window, cx| window.focus(&focus, cx));
    view
}

impl<B: Hooks> Workbench<B> {
    /// Opens the settings, at a page when it is given.
    pub fn open_settings(
        &mut self,
        page: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<PagedView> {
        let mut pages = B::settings_pages(self, window, cx);
        // The account says where it is signed in, and signs out at its end.
        let host = super::workbench::server_host(&self.backend.label());
        let sign_out = cx.entity().downgrade();
        for page in pages.iter_mut().filter(|page| page.id == "account") {
            let inner = page.content.clone();
            let (host, sign_out) = (host.clone(), sign_out.clone());
            page.content = Rc::new(move |window, cx| {
                let sign_out = sign_out.clone();
                v_flex()
                    .gap_6()
                    .child({
                        let text = tr_with("workbench.signed_in_to", &[("server", &host)]);
                        div()
                            .id("signed-in-to")
                            .aria_label(text.clone())
                            .test_support()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(text)
                    })
                    .child(inner(window, cx))
                    .child(
                        v_flex()
                            .w_full()
                            .pt_4()
                            .border_t_1()
                            .border_color(cx.theme().border)
                            .gap_4()
                            .child({
                                let switch = sign_out.clone();
                                setting_row(
                                    tr("workbench.switch_account"),
                                    Some(tr("workbench.switch_account_hint")),
                                    Button::new("switch-account")
                                        .label(tr("workbench.switch_account"))
                                        .on_click(move |_, window, cx| {
                                            window.close_dialog(cx);
                                            switch
                                                .update(cx, |_, cx| {
                                                    cx.emit(
                                                        super::workbench::WorkbenchEvent::SwitchAccount,
                                                    );
                                                })
                                                .ok();
                                        }),
                                    cx,
                                )
                            })
                            .child(setting_row(
                                tr("workbench.sign_out"),
                                None,
                                Button::new("sign-out")
                                    .danger()
                                    .label(tr("workbench.sign_out_ellipsis"))
                                    .on_click(move |_, window, cx| {
                                        sign_out
                                            .update(cx, |this, cx| {
                                                this.confirm_sign_out(window, cx)
                                            })
                                            .ok();
                                    }),
                                cx,
                            )),
                    )
                    .into_any_element()
            });
        }
        let editor = editor_page(cx.entity().downgrade());
        let core = core_plugins_page(cx.entity().downgrade());
        if let Some(pos) = pages.iter().position(|p| p.id == "plugins") {
            pages.insert(pos, editor);
            pages.insert(pos + 1, core);
        } else {
            pages.push(editor);
            pages.push(core);
        }
        let this = cx.entity().downgrade();
        let keymap = self.editing.keymap.clone();
        let shortcuts = cx.new(|cx| super::shortcuts::ShortcutsView::new(this, keymap, cx));
        self.editing.shortcuts = Some(shortcuts.downgrade());
        pages.push(SettingsPage::view(
            "hotkeys",
            Icon::new(gpui_kit::assets::IconName::Keyboard),
            tr("command.keyboard_shortcuts"),
            shortcuts,
        ));
        // Mount dedicated settings pages for configurable core plugins under a
        // "Core plugins" sidebar section (matching Obsidian's Settings structure).
        let core_section = tr("core_plugins.title");
        if self.core_plugins.daily_notes {
            let wb = cx.entity().downgrade();
            let daily_view = cx.new(|cx| DailyNotesSettingsView::new(wb, window, cx));
            pages.push(
                SettingsPage::view(
                    "core:daily-notes",
                    Icon::new(gpui_kit::assets::IconName::Calendar),
                    tr("core_plugins.daily_notes"),
                    daily_view,
                )
                .in_section(core_section.clone()),
            );
        }
        if self.core_plugins.templates {
            let wb = cx.entity().downgrade();
            let templates_view = cx.new(|cx| TemplatesSettingsView::new(wb, window, cx));
            pages.push(
                SettingsPage::view(
                    "core:templates",
                    Icon::new(gpui_kit::assets::IconName::FileText),
                    tr("core_plugins.templates"),
                    templates_view,
                )
                .in_section(core_section),
            );
        }
        // Mount settings panels contributed by enabled personal plugins (section 6.16).
        if let Some(host) = self.plugin_host() {
            let shared_ids: std::collections::BTreeSet<String> = self
                .workspace
                .map(|ws| {
                    self.shared_plugins_for(ws)
                        .plugins
                        .keys()
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            let section = tr("plugins.title");
            for info in super::plugins::enabled(host.as_ref()) {
                if super::plugins::has_settings(&info) && !shared_ids.contains(&info.id) {
                    pages.push(self.plugin_settings_page(&host, &info, section.clone(), cx));
                }
            }
        }
        let view = open_paged_dialog(
            tr("shell.settings"),
            Some(tr("settings.options")),
            pages,
            page,
            window,
            cx,
        );
        self.settings_view = Some(view.downgrade());
        cx.observe(&view, |_, _, cx| cx.notify()).detach();
        cx.observe_release(&view, |this, _, cx| {
            this.settings_view = None;
            cx.notify();
        })
        .detach();
        cx.notify();
        view
    }

    /// Navigates to a core plugin's settings page inside the open Settings
    /// dialog, rebuilding the dialog pages if the plugin was just toggled on.
    pub(crate) fn open_core_plugin_settings(
        &mut self,
        page_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = self.settings_view.as_ref().and_then(WeakEntity::upgrade) {
            let selected = view.update(cx, |paged, cx| paged.select(page_id, cx));
            if selected {
                return;
            }
            window.close_dialog(cx);
        }
        self.open_settings(Some(page_id), window, cx);
    }

    /// Builds a [`SettingsPage`] backed by a plugin's `"settings"` view
    /// (docs/plugins.md, section 6.16).
    fn plugin_settings_page(
        &mut self,
        host: &Rc<dyn super::plugins::PluginHost>,
        info: &super::plugins::PluginInfo,
        section: SharedString,
        cx: &mut Context<Self>,
    ) -> SettingsPage {
        let view = cx.new(|cx| {
            super::plugins::view::PluginView::open(
                host.clone(),
                info.id.clone(),
                "settings",
                "settings",
                None,
                format!("plugin-settings-{}", info.id),
                cx,
            )
        });
        self.watch_view(&view, cx);
        SettingsPage::view(
            format!("plugin:{}", info.id),
            Icon::new(gpui_kit::assets::IconName::Puzzle),
            info.name(),
            view,
        )
        .in_section(section)
    }

    /// Opens the selected workspace's dialog, at a page when it is given:
    /// its members and settings, audit log, trash, and transfers.
    pub fn open_workspace_dialog(
        &mut self,
        page: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<PagedView>> {
        let workspace = self.workspace?;
        let name = self
            .workspaces
            .iter()
            .find(|summary| summary.workspace == workspace)
            .map(super::workbench::workspace_name)
            .unwrap_or_default();
        let mut pages = B::workspace_pages(self, workspace, window, cx);
        if let Some(host) = self.plugin_host() {
            let shared = shared_plugins_page(cx.entity().downgrade(), workspace);
            let insert_at = pages
                .iter()
                .position(|p| p.id == "trash")
                .unwrap_or(pages.len());
            pages.insert(insert_at, shared);
            // Mount settings panels contributed by enabled shared plugins (section 6.16).
            let shared_cfg = self.shared_plugins_for(workspace);
            let section = tr("plugins.shared_title");
            for info in super::plugins::enabled(host.as_ref()) {
                if super::plugins::has_settings(&info) && shared_cfg.is_enabled(&info.id) {
                    pages.push(self.plugin_settings_page(&host, &info, section.clone(), cx));
                }
            }
        }
        if pages.is_empty() {
            return None;
        }
        Some(open_paged_dialog(name, None, pages, page, window, cx))
    }
}

/// Workspace-scoped shared plugins page, synchronized E2EE across all members.
fn shared_plugins_page<B: Hooks>(
    workbench: WeakEntity<Workbench<B>>,
    workspace: super::model::ItemId,
) -> SettingsPage {
    SettingsPage::new(
        "shared-plugins",
        Icon::new(gpui_kit::assets::IconName::Puzzle),
        tr("plugins.shared_title"),
        move |_, cx| {
            let Some(wb) = workbench.upgrade() else {
                return div().into_any_element();
            };
            let (config, installed, can_edit) = {
                let read = wb.read(cx);
                let config = read.shared_plugins_for(workspace);
                let installed = read
                    .plugin_host()
                    .map(|h| h.installed())
                    .unwrap_or_default();
                let can_edit = !read.is_guest() && read.can_edit_in(workspace);
                (config, installed, can_edit)
            };
            let wb_link = workbench.clone();
            let sources = config.sources;
            let mut rows = Vec::new();
            for (index, (plugin_id, enabled)) in config.plugins.into_iter().enumerate() {
                let info = installed.iter().find(|p| p.id == plugin_id);
                let source = sources.get(&plugin_id);
                let title = info
                    .map(|p| super::plugins::localized(&p.manifest.name))
                    .or_else(|| {
                        source
                            .filter(|s| !s.name.is_empty())
                            .map(|s| s.name.clone())
                    })
                    .unwrap_or_else(|| plugin_id.clone());
                let desc = info
                    .map(|p| super::plugins::localized(&p.manifest.description))
                    .unwrap_or_else(|| {
                        if source.is_some_and(|s| !s.url.is_empty()) {
                            tr("plugins.shared_not_installed").to_string()
                        } else {
                            tr("plugins.shared_local_file_hint").to_string()
                        }
                    });
                let version = info.map(|p| p.manifest.version.clone()).unwrap_or_default();
                let is_installed = info.is_some();
                let has_settings_view = enabled && info.is_some_and(super::plugins::has_settings);
                let installable = (!is_installed
                    || info.is_some_and(|p| {
                        !p.official
                            && source.is_some_and(|s| !s.hash.is_empty() && s.hash != p.hash)
                    }))
                .then(|| {
                    source
                        .filter(|s| !s.url.is_empty())
                        .map(|s| (s.url.clone(), s.hash.clone()))
                })
                .flatten();
                let wb_toggle = workbench.clone();
                let wb_move = workbench.clone();
                let wb_install = workbench.clone();
                let wb_settings = workbench.clone();
                let toggle_id = plugin_id.clone();
                let move_id = plugin_id.clone();
                let settings_page_id = format!("plugin:{plugin_id}");
                rows.push(
                    h_flex()
                        .id(("shared-plugin-row", index))
                        .w_full()
                        .py_3()
                        .gap_3()
                        .items_center()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_baseline()
                                        .child(
                                            Label::new(title)
                                                .text_sm()
                                                .font_weight(FontWeight::SEMIBOLD),
                                        )
                                        .when(!version.is_empty(), |this| {
                                            this.child(
                                                Label::new(version)
                                                    .text_xs()
                                                    .text_color(cx.theme().muted_foreground),
                                            )
                                        }),
                                )
                                .when(!desc.is_empty(), |this| {
                                    this.child(
                                        Label::new(desc)
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground),
                                    )
                                }),
                        )
                        .child(
                            h_flex()
                                .flex_none()
                                .gap_2()
                                .items_center()
                                .when_some(installable, |this, (url, hash)| {
                                    let label = if is_installed {
                                        tr("plugins.update")
                                    } else {
                                        tr("plugins.install_ellipsis")
                                    };
                                    this.child(
                                        Button::new(SharedString::from(format!(
                                            "shared-plugin-install-{index}"
                                        )))
                                        .primary()
                                        .xsmall()
                                        .label(label)
                                        .on_click(
                                            move |_, window, cx| {
                                                wb_install
                                                    .update(cx, |wb, cx| {
                                                        wb.install_shared_plugin(
                                                            url.clone(),
                                                            hash.clone(),
                                                            window,
                                                            cx,
                                                        );
                                                    })
                                                    .ok();
                                            },
                                        ),
                                    )
                                })
                                .when(has_settings_view, |this| {
                                    this.child(
                                        Button::new(SharedString::from(format!(
                                            "shared-plugin-settings-{index}"
                                        )))
                                        .ghost()
                                        .xsmall()
                                        .icon(gpui_kit::assets::IconName::Settings)
                                        .tooltip(tr("plugins.settings"))
                                        .accessibility_label(tr("plugins.settings"))
                                        .on_click(
                                            move |_, window, cx| {
                                                window.close_dialog(cx);
                                                wb_settings
                                                    .update(cx, |wb, cx| {
                                                        wb.open_workspace_dialog(
                                                            Some(&settings_page_id),
                                                            window,
                                                            cx,
                                                        );
                                                    })
                                                    .ok();
                                            },
                                        ),
                                    )
                                })
                                .when(is_installed, |this| {
                                    this.child(
                                        Button::new(SharedString::from(format!(
                                            "shared-plugin-personal-{index}"
                                        )))
                                        .ghost()
                                        .xsmall()
                                        .label(tr("plugins.move_to_personal"))
                                        .on_click(
                                            move |_, _, cx| {
                                                wb_move
                                                    .update(cx, |wb, cx| {
                                                        wb.move_plugin_to_personal(
                                                            workspace, &move_id, cx,
                                                        );
                                                    })
                                                    .ok();
                                            },
                                        ),
                                    )
                                })
                                .child(
                                    Switch::new(SharedString::from(format!(
                                        "shared-plugin-toggle-{index}"
                                    )))
                                    .checked(enabled)
                                    .disabled(!can_edit)
                                    .on_click(
                                        move |checked, _, cx| {
                                            wb_toggle
                                                .update(cx, |wb, cx| {
                                                    wb.set_shared_plugin_enabled(
                                                        workspace, &toggle_id, *checked, cx,
                                                    );
                                                })
                                                .ok();
                                        },
                                    ),
                                ),
                        )
                        .into_any_element(),
                );
            }
            v_flex()
                .id("shared-plugins-page")
                .w_full()
                .gap_3()
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .px_3()
                        .py_2()
                        .rounded(cx.theme().radius)
                        .bg(cx.theme().muted)
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(tr("plugins.shared_scope_hint")),
                        )
                        .child(
                            Button::new("open-personal-plugins")
                                .ghost()
                                .xsmall()
                                .label(tr("plugins.open_personal_link"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    wb_link
                                        .update(cx, |wb, cx| {
                                            wb.open_settings(Some("plugins"), window, cx);
                                        })
                                        .ok();
                                }),
                        ),
                )
                .when(rows.is_empty(), |this| {
                    this.child(
                        div()
                            .py_4()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr("plugins.shared_empty")),
                    )
                })
                .children(rows)
                .into_any_element()
        },
    )
}
