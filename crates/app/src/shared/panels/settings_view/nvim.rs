use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{SettingsPage, setting_row};
use crate::i18n::tr;
use crate::shared::theme_parts::dialog_part;
use crate::shared::workbench::{Hooks, Workbench};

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
        use gpui_kit::component::input::Input;

        let mono = cx.theme().mono_font_family.clone();
        let plugins = self
            .workbench
            .upgrade()
            .map(|wb| wb.read(cx).nvim.plugins.clone())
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

/// Configuration page for the built-in Neovim feature.
pub(super) fn nvim_settings_page<B: Hooks>(workbench: WeakEntity<Workbench<B>>) -> SettingsPage {
    SettingsPage::new(
        "feature:neovim",
        Icon::new(gpui_kit::assets::IconName::Terminal),
        super::DynamicText::key("features.neovim"),
        move |_, cx| {
            let nvim_rel = workbench
                .upgrade()
                .is_some_and(|wb| wb.read(cx).nvim.relative_line_numbers);
            let wb_rel = workbench.clone();
            let wb_init = workbench.clone();
            let wb_plugins = workbench.clone();
            v_flex()
                .gap_4()
                .child(setting_row(
                    tr("nvim.relative_line_numbers"),
                    Some(tr("nvim.relative_line_numbers_hint")),
                    gpui_kit::component::switch::Switch::new("nvim-relative-lines-toggle")
                        .checked(nvim_rel)
                        .accessibility_label(tr("nvim.relative_line_numbers"))
                        .on_click(move |checked, _, cx| {
                            let enabled = *checked;
                            wb_rel
                                .update(cx, |this, cx| {
                                    this.set_nvim_relative_line_numbers(enabled, cx)
                                })
                                .ok();
                        }),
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
                                .update(cx, |wb, cx| wb.open_nvim_init_editor(window, cx))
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
                            open_nvim_plugins_dialog(wb_plugins.clone(), window, cx);
                        }),
                    cx,
                ))
                .into_any_element()
        },
    )
}
