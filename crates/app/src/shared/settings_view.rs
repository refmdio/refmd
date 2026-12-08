//! Dialogs of pages: one large dialog with its pages listed on the left
//! and the chosen page beside them. The settings are one, with the account,
//! the appearance, the plugins, and the keyboard shortcuts; a workspace's
//! members, audit log, trash, and transfers are another, so that what
//! belongs together is shown alike. The clients add their pages.

use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::theme_parts::{
    dialog_part_then, protect_controls, protected_surface, release_protected_page,
};
use super::workbench::{Hooks, Workbench};
use crate::i18n::{tr, tr_with};
use gpui_kit::component::button::Button;

type Content = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

/// A page of a dialog of pages, such as the settings.
#[derive(Clone)]
pub struct SettingsPage {
    pub id: &'static str,
    pub icon: Icon,
    pub label: SharedString,
    /// Whether the page is drawn as a protected surface (themes section 8),
    /// as the account's and the plugins' permissions are.
    protected: bool,
    content: Content,
}

impl SettingsPage {
    pub fn new(
        id: &'static str,
        icon: impl Into<Icon>,
        label: impl Into<SharedString>,
        content: impl Fn(&mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        Self {
            id,
            icon: icon.into(),
            label: label.into(),
            protected: false,
            content: Rc::new(content),
        }
    }

    /// Draws the page as a protected surface, in the theme's colors raised
    /// to the minimum contrast while it is shown.
    pub fn protected(mut self) -> Self {
        self.protected = true;
        self
    }

    /// A page that shows one view.
    pub fn view(
        id: &'static str,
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

/// The pages of a dialog and the one shown.
pub struct PagedView {
    /// What the list of pages is named, and the heading above it, if any.
    label: SharedString,
    group: Option<SharedString>,
    pages: Vec<SettingsPage>,
    selected: usize,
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
    pub fn selected(&self) -> Option<&'static str> {
        self.pages.get(self.selected).map(|page| page.id)
    }

    /// Shows a page, by its id.
    pub fn select(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(index) = self.pages.iter().position(|page| page.id == id) {
            self.show(index, cx);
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
        let height = (window.viewport_size().height - px(200.)).clamp(px(320.), px(720.));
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
            // On the dialog's own background, set off from the page by a
            // line, with the pages inset as far from the dialog's side as
            // from the line, and their icons under the dialog's title.
            .w(rems(NAV))
            .flex_none()
            .h_full()
            .px_2()
            .py_3()
            .gap_0p5()
            .border_r_1()
            .border_color(theme.border)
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
            .children(self.pages.iter().enumerate().map(|(index, page)| {
                let on = index == selected;
                div()
                    .id(("settings-page", index))
                    .role(Role::Tab)
                    .aria_label(page.label.clone())
                    .aria_selected(on)
                    .test_support()
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(rems(1.6875))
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
                    .child(page.label.clone())
                    .on_click(cx.listener(move |this, _, _, cx| this.show(index, cx)))
            }));
        let content = page.map(|page| {
            let column = v_flex()
                .id("settings-content")
                .role(Role::TabPanel)
                .aria_label(page.label.clone())
                .test_support()
                .size_full()
                .overflow_y_scroll()
                .px_8()
                .py_6()
                .gap_4()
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
        h_flex()
            .id("settings")
            .w_full()
            .h(height)
            .child(nav)
            .children(content)
    }
}

/// The settings of the editor: how documents open, optional Neovim mode,
/// `init.lua`, and Pure Lua plugins.
struct EditorSettingsView<B: Hooks> {
    workbench: WeakEntity<Workbench<B>>,
    init_lua: Entity<gpui_kit::component::input::TextareaState>,
    plugin_name: Entity<gpui_kit::component::input::InputState>,
    plugin_code: Entity<gpui_kit::component::input::TextareaState>,
}

impl<B: Hooks> EditorSettingsView<B> {
    fn new(
        workbench: WeakEntity<Workbench<B>>,
        initial_init_lua: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        use gpui_kit::component::input::{InputState, TextareaState};
        let init_lua = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx)
                .placeholder(tr("nvim.init_lua_placeholder"))
                .rows(6);
            if !initial_init_lua.is_empty() {
                state.set_value(initial_init_lua, window, cx);
            }
            state
        });
        let plugin_name =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("nvim.plugin_name_placeholder")));
        let plugin_code = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(tr("nvim.plugin_code_placeholder"))
                .rows(5)
        });
        Self {
            workbench,
            init_lua,
            plugin_name,
            plugin_code,
        }
    }
}

impl<B: Hooks> Render for EditorSettingsView<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_kit::component::button::ButtonVariants as _;
        use gpui_kit::component::input::{Input, Textarea};

        let (current, nvim_enabled, plugins) = self
            .workbench
            .upgrade()
            .map(|wb| {
                let read = wb.read(cx);
                (
                    read.editing.open_mode,
                    read.nvim_enabled,
                    read.nvim_plugins.clone(),
                )
            })
            .unwrap_or_default();
        let wb_mode = self.workbench.clone();
        let wb_nvim = self.workbench.clone();
        let mono = cx.theme().mono_font_family.clone();

        v_flex()
            .gap_4()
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
            .child(setting_row(
                tr("nvim.enable"),
                Some(tr("nvim.enable_hint")),
                gpui_kit::component::switch::Switch::new("nvim-mode-toggle")
                    .checked(nvim_enabled)
                    .accessibility_label(tr("nvim.enable"))
                    .on_click(move |checked, window, cx| {
                        let enabled = *checked;
                        wb_nvim
                            .update(cx, |this, cx| this.set_nvim_mode(enabled, window, cx))
                            .ok();
                    }),
                cx,
            ))
            .when(nvim_enabled, |this| {
                let wb_save = self.workbench.clone();
                let init_lua_state = self.init_lua.clone();
                let wb_add = self.workbench.clone();
                let plugin_name_state = self.plugin_name.clone();
                let plugin_code_state = self.plugin_code.clone();
                this.child(
                    v_flex()
                        .pt_3()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .gap_2()
                        .child(div().text_sm().child(tr("nvim.init_lua")))
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(tr("nvim.init_lua_hint")),
                        )
                        .child(
                            Textarea::new(&self.init_lua)
                                .font_family(mono.clone())
                                .text_xs()
                                .aria_label(tr("nvim.init_lua")),
                        )
                        .child(
                            h_flex().justify_end().child(
                                Button::new("nvim-save-init")
                                    .small()
                                    .primary()
                                    .label(tr("nvim.save_init"))
                                    .on_click(move |_, window, cx| {
                                        let code = init_lua_state.read(cx).value().to_string();
                                        wb_save
                                            .update(cx, |this, cx| {
                                                this.save_nvim_init_lua(code, window, cx)
                                            })
                                            .ok();
                                    }),
                            ),
                        ),
                )
                .child(
                    v_flex()
                        .pt_3()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .gap_2()
                        .child(div().text_sm().child(tr("nvim.plugins_title")))
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(tr("nvim.plugins_hint")),
                        )
                        .when(plugins.is_empty(), |list| {
                            list.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(tr("nvim.plugins_empty")),
                            )
                        })
                        .children(plugins.into_iter().enumerate().map(|(i, plugin)| {
                            let wb_remove = self.workbench.clone();
                            let name = plugin.name;
                            let name_for_click = name.clone();
                            h_flex()
                                .w_full()
                                .px_2p5()
                                .py_1p5()
                                .rounded_md()
                                .border_1()
                                .border_color(cx.theme().border)
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_family(mono.clone())
                                        .child(format!("require(\"{name}\")")),
                                )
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
                                                this.remove_nvim_plugin(
                                                    &name_for_click,
                                                    window,
                                                    cx,
                                                )
                                            })
                                            .ok();
                                    }),
                                )
                        }))
                        .child(
                            v_flex()
                                .pt_1()
                                .gap_2()
                                .child(
                                    Input::new(&self.plugin_name)
                                        .small()
                                        .font_family(mono.clone())
                                        .aria_label(tr("nvim.plugin_name")),
                                )
                                .child(
                                    Textarea::new(&self.plugin_code)
                                        .font_family(mono.clone())
                                        .text_xs()
                                        .aria_label(tr("nvim.plugin_code")),
                                )
                                .child(
                                    h_flex().justify_end().child(
                                        Button::new("nvim-plugin-add")
                                            .small()
                                            .label(tr("nvim.plugin_add"))
                                            .on_click(move |_, window, cx| {
                                                let name =
                                                    plugin_name_state.read(cx).value().to_string();
                                                let code =
                                                    plugin_code_state.read(cx).value().to_string();
                                                let added = wb_add
                                                    .update(cx, |this, cx| {
                                                        this.add_nvim_plugin(name, code, window, cx)
                                                    })
                                                    .unwrap_or(false);
                                                if added {
                                                    plugin_name_state.update(cx, |s, cx| {
                                                        s.set_value("", window, cx);
                                                    });
                                                    plugin_code_state.update(cx, |s, cx| {
                                                        s.set_value("", window, cx);
                                                    });
                                                }
                                            }),
                                    ),
                                ),
                        ),
                )
            })
    }
}

/// The settings of the editor: how documents open and optional Neovim mode.
fn editor_page<B: Hooks>(
    workbench: WeakEntity<Workbench<B>>,
    initial_init_lua: String,
    window: &mut Window,
    cx: &mut App,
) -> SettingsPage {
    let view = cx.new(|cx| EditorSettingsView::new(workbench, initial_init_lua, window, cx));
    SettingsPage::view(
        "editor",
        Icon::new(gpui_kit::assets::IconName::FileText),
        tr("settings.editor"),
        view,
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
                        h_flex()
                            .pt_4()
                            .border_t_1()
                            .border_color(cx.theme().border)
                            .justify_between()
                            .items_center()
                            .child(div().text_sm().child(tr("workbench.sign_out")))
                            .child(
                                Button::new("sign-out")
                                    .label(tr("workbench.sign_out_ellipsis"))
                                    .on_click(move |_, window, cx| {
                                        sign_out
                                            .update(cx, |this, cx| {
                                                this.confirm_sign_out(window, cx)
                                            })
                                            .ok();
                                    }),
                            ),
                    )
                    .into_any_element()
            });
        }
        pages.push(editor_page(
            cx.entity().downgrade(),
            self.nvim_init_lua.clone(),
            window,
            cx,
        ));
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
        open_paged_dialog(
            tr("shell.settings"),
            Some(tr("settings.options")),
            pages,
            page,
            window,
            cx,
        )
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
        let pages = B::workspace_pages(self, workspace, window, cx);
        if pages.is_empty() {
            return None;
        }
        Some(open_paged_dialog(name, None, pages, page, window, cx))
    }
}
