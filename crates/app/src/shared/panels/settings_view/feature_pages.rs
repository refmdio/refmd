use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{SettingsPage, setting_row};
use crate::i18n::{tr, tr_with};
use crate::shared::features;
use crate::shared::layout::OpenMode;
use crate::shared::text;
use crate::shared::workbench::{Hooks, Workbench};

/// Settings view for the built-in Daily notes core plugin.
pub(super) struct DailyNotesSettingsView<B: Hooks> {
    workbench: WeakEntity<Workbench<B>>,
    date_format: Entity<gpui_kit::component::input::InputState>,
    _subs: Vec<Subscription>,
}

impl<B: Hooks> DailyNotesSettingsView<B> {
    pub(super) fn new(
        workbench: WeakEntity<Workbench<B>>,
        initial_date_format: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        use gpui_kit::component::input::{InputEvent, InputState};
        let date_format = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder(features::DEFAULT_DATE_FORMAT);
            if !initial_date_format.is_empty() {
                state.set_value(initial_date_format, window, cx);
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
                    read.features.daily_notes_config.clone(),
                    features::all_folder_paths(&read.documents),
                    features::all_note_paths(&read.documents),
                )
            })
            .unwrap_or_default();

        let now_ms = text::now_millis() as i64;
        let preview = features::format_moment_local(now_ms, cfg.effective_date_format());
        let date_hint = format!(
            "{} ({})",
            tr("daily_notes.date_format_hint"),
            tr_with("features.format_preview", &[("value", &preview)])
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
pub(super) struct TemplatesSettingsView<B: Hooks> {
    workbench: WeakEntity<Workbench<B>>,
    date_format: Entity<gpui_kit::component::input::InputState>,
    time_format: Entity<gpui_kit::component::input::InputState>,
    _subs: Vec<Subscription>,
}

impl<B: Hooks> TemplatesSettingsView<B> {
    pub(super) fn new(
        workbench: WeakEntity<Workbench<B>>,
        initial_date_format: String,
        initial_time_format: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        use gpui_kit::component::input::{InputEvent, InputState};
        let date_format = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder(features::DEFAULT_DATE_FORMAT);
            if !initial_date_format.is_empty() {
                state.set_value(initial_date_format, window, cx);
            }
            state
        });
        let time_format = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder(features::DEFAULT_TIME_FORMAT);
            if !initial_time_format.is_empty() {
                state.set_value(initial_time_format, window, cx);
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
                    read.features.templates_config.clone(),
                    features::all_folder_paths(&read.documents),
                )
            })
            .unwrap_or_default();

        let now_ms = text::now_millis() as i64;
        let date_preview = features::format_moment_local(now_ms, cfg.effective_date_format());
        let time_preview = features::format_moment_local(now_ms, cfg.effective_time_format());
        let date_hint = format!(
            "{} ({})",
            tr("templates.date_format_hint"),
            tr_with("features.format_preview", &[("value", &date_preview)])
        );
        let time_hint = format!(
            "{} ({})",
            tr("templates.time_format_hint"),
            tr_with("features.format_preview", &[("value", &time_preview)])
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

/// Built-in features that users can individually toggle on or off.
pub(super) fn features_page<B: Hooks>(workbench: WeakEntity<Workbench<B>>) -> SettingsPage {
    SettingsPage::new(
        "features",
        Icon::new(gpui_kit::assets::IconName::SlidersHorizontal),
        super::DynamicText::key("features.title"),
        move |_, cx| {
            let (current, nvim_enabled) = workbench
                .upgrade()
                .map(|wb| {
                    let read = wb.read(cx);
                    (read.features.clone(), read.nvim.enabled)
                })
                .unwrap_or_default();
            let mut list = v_flex().gap_4().child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr("features.hint")),
            );
            for id in features::FeatureId::ALL {
                let checked = if id == features::FeatureId::Neovim {
                    nvim_enabled
                } else {
                    current.is_enabled(id)
                };
                let wb = workbench.clone();
                let switch_id = SharedString::from(format!("feature-{}", id.key()));
                let settings_page_id = match id {
                    features::FeatureId::DailyNotes => Some("feature:daily-notes"),
                    features::FeatureId::Templates => Some("feature:templates"),
                    features::FeatureId::Neovim => Some("feature:neovim"),
                    features::FeatureId::GitSync => Some("feature:git-sync"),
                    _ => None,
                };
                let wb_nav = workbench.clone();
                let control = h_flex()
                    .items_center()
                    .gap_2()
                    .when(checked && settings_page_id.is_some(), |row| {
                        let page_id = settings_page_id.unwrap();
                        let btn_id = SharedString::from(format!("feature-config-{}", id.key()));
                        row.child(
                            Button::new(btn_id)
                                .ghost()
                                .small()
                                .icon(Icon::new(gpui_kit::assets::IconName::Settings).small())
                                .tooltip(tr("features.configure"))
                                .accessibility_label(tr("features.configure"))
                                .on_click(move |_, window, cx| {
                                    wb_nav
                                        .update(cx, |this, cx| {
                                            this.open_feature_settings(page_id, window, cx)
                                        })
                                        .ok();
                                }),
                        )
                    })
                    .child(
                        Switch::new(switch_id)
                            .checked(checked)
                            .accessibility_label(tr(id.title_key()))
                            .on_click(move |checked, window, cx| {
                                let enabled = *checked;
                                wb.update(cx, |this, cx| this.set_feature(id, enabled, window, cx))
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

/// The settings of the editor: how documents open.
pub(super) fn editor_page<B: Hooks>(workbench: WeakEntity<Workbench<B>>) -> SettingsPage {
    SettingsPage::new(
        "editor",
        Icon::new(gpui_kit::assets::IconName::FileText),
        super::DynamicText::key("settings.editor"),
        move |_, cx| {
            let current = workbench
                .upgrade()
                .map(|wb| wb.read(cx).editing.open_mode)
                .unwrap_or_default();
            let wb_mode = workbench.clone();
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
                .into_any_element()
        },
    )
}

/// The name of an open mode, as the settings list it.
fn open_mode_name(mode: OpenMode) -> SharedString {
    tr(match mode {
        OpenMode::Plain => "tabs.mode_source",
        OpenMode::View => "tabs.mode_preview",
        OpenMode::Split => "tabs.split_view",
        OpenMode::Rendered => "tabs.mode_rendered",
    })
}

/// A menu of the open modes, the current one checked.
fn open_mode_menu(
    current: OpenMode,
    choose: impl Fn(OpenMode, &mut App) + 'static,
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
            for mode in OpenMode::ALL {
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
