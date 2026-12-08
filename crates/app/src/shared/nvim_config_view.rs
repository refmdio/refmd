//! Main-area Lua editor for Neovim's `init.lua` and Pure Lua plugin modules.
//!
//! Opened from Settings -> Editor so users can edit Lua configuration in the
//! full editor workspace instead of a cramped modal textarea.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::*;

use super::workbench::{Hooks, Workbench};
use crate::i18n::tr;

/// Which Neovim Lua file is currently open in the main editor area.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NvimConfigTarget {
    InitLua,
    Plugin(String),
}

const PLUGIN_STARTER: &str = "local M = {}\n\nfunction M.setup()\nend\n\nreturn M\n";

/// Full-area Lua editor for `init.lua` or a Pure Lua plugin module.
pub struct NvimConfigEditor<B: Hooks> {
    workbench: WeakEntity<Workbench<B>>,
    target: NvimConfigTarget,
    body: Entity<EditorState>,
    focus: FocusHandle,
}

impl<B: Hooks> NvimConfigEditor<B> {
    pub fn new(
        workbench: WeakEntity<Workbench<B>>,
        target: NvimConfigTarget,
        initial: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial = match &target {
            NvimConfigTarget::Plugin(_) if initial.trim().is_empty() => PLUGIN_STARTER.to_owned(),
            _ => initial,
        };
        let placeholder = match &target {
            NvimConfigTarget::InitLua => tr("nvim.init_lua_placeholder"),
            NvimConfigTarget::Plugin(_) => tr("nvim.plugin_code_placeholder"),
        };
        let body = cx.new(|cx| {
            let mut state = EditorState::new(window, cx).placeholder(placeholder);
            if !initial.is_empty() {
                state.set_value(initial, window, cx);
            }
            state
        });
        let focus = cx.focus_handle();
        let body_focus = body.clone();
        window.defer(cx, move |window, cx| {
            body_focus.update(cx, |state, cx| state.focus(window, cx));
        });
        Self {
            workbench,
            target,
            body,
            focus,
        }
    }

    pub fn target(&self) -> &NvimConfigTarget {
        &self.target
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let code = self.body.read(cx).value().to_string();
        match &self.target {
            NvimConfigTarget::InitLua => {
                self.workbench
                    .update(cx, |wb, cx| wb.save_nvim_init_lua(code, window, cx))
                    .ok();
            }
            NvimConfigTarget::Plugin(name) => {
                let name = name.clone();
                self.workbench
                    .update(cx, |wb, cx| {
                        wb.add_nvim_plugin(name, code, window, cx);
                    })
                    .ok();
            }
        }
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.workbench
            .update(cx, |wb, cx| wb.close_nvim_config_editor(window, cx))
            .ok();
    }
}

impl<B: Hooks> Render for NvimConfigEditor<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        let (title, subtitle, save_label): (SharedString, SharedString, SharedString) =
            match &self.target {
                NvimConfigTarget::InitLua => (
                    "init.lua".into(),
                    tr("nvim.init_lua_hint"),
                    tr("nvim.save_init"),
                ),
                NvimConfigTarget::Plugin(name) => (
                    format!("lua/{name}.lua").into(),
                    format!("require(\"{name}\")").into(),
                    tr("nvim.plugin_save"),
                ),
            };

        v_flex()
            .id("nvim-config-editor")
            .track_focus(&self.focus)
            .size_full()
            .bg(cx.theme().background)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let ks = &event.keystroke;
                let save_mod = ks.modifiers.secondary(cx) && !ks.modifiers.alt;
                if save_mod && ks.key.eq_ignore_ascii_case("s") {
                    this.save(window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }))
            .child(
                h_flex()
                    .w_full()
                    .h(rems(super::shell::HEADER))
                    .flex_none()
                    .px_4()
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .items_center()
                            .child(
                                Icon::new(IconName::FileText)
                                    .small()
                                    .text_color(cx.theme().muted_foreground),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .font_family(mono.clone())
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .truncate()
                                    .child(subtitle),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .gap_2()
                            .items_center()
                            .child(
                                Button::new("nvim-config-save")
                                    .small()
                                    .primary()
                                    .label(save_label)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("nvim-config-close")
                                    .ghost()
                                    .small()
                                    .icon(IconName::Close)
                                    .tooltip(tr("common.close"))
                                    .accessibility_label(tr("common.close"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.close(window, cx);
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .px_4()
                    .py_3()
                    .child(
                        Editor::new(&self.body)
                            .h_full()
                            .appearance(false)
                            .font_family(mono)
                            .text_sm()
                            .aria_label(tr("nvim.init_lua")),
                    ),
            )
    }
}
