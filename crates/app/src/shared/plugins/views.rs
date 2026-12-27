//! Views of plugins' own, not of a document (docs/plugins.md, section
//! 6.10), in tabs and in the right sidebar, and what plugins open in answer
//! to the user with `workspace.open` (section 2.4): a document, in the
//! focused tab, a new one, or a pane to the right, or one of their views.

use gpui_kit::*;

use super::view::PluginView;
use super::{Opening, OwnView, Place, enabled, own_views, parse_document_id};
use crate::shared::layout::{PaneId, PluginTab, Side, Tab};
use crate::shared::shell::{LeftView, RightView};
use crate::shared::workbench::{Hooks, Workbench};

impl<B: Hooks> Workbench<B> {
    /// The views of the plugins turned on.
    pub fn own_views(&self) -> Vec<OwnView> {
        self.plugin_host()
            .map(|host| own_views(&enabled(host.as_ref())))
            .unwrap_or_default()
    }

    fn own_view(&self, plugin: &str, view: &str) -> Option<OwnView> {
        self.own_views()
            .into_iter()
            .find(|own| own.plugin == plugin && own.id == view)
    }

    /// The workspace shown, as plugins name it.
    fn shown_workspace(&self) -> Option<String> {
        self.workspace.map(|workspace| workspace.encode())
    }

    /// Opens a view in its place: the left or right sidebar, or a tab.
    pub fn open_own_view(&mut self, view: &OwnView, window: &mut Window, cx: &mut Context<Self>) {
        let place = if view.left {
            Place::Left
        } else if view.sidebar {
            Place::Sidebar
        } else {
            Place::Tab
        };
        self.open_view_in(view, place, window, cx);
    }

    fn open_view_in(
        &mut self,
        view: &OwnView,
        place: Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if place == Place::Fullscreen {
            let Some(host) = self.plugin_host() else {
                return;
            };
            let workspace = self.shown_workspace();
            let element = format!("plugin-fullscreen-{}-{}", view.plugin, view.id);
            let shown = cx.new(|cx| {
                PluginView::open_own(
                    host,
                    view.plugin.clone(),
                    view.id.clone(),
                    "fullscreen",
                    workspace,
                    element,
                    cx,
                )
            });
            self.watch_view(&shown, cx);
            self.plugins.fullscreen = Some(shown);
            cx.notify();
            return;
        }
        if place == Place::Left {
            self.shell.left = LeftView::Plugin;
            self.shell.left_plugin = Some((view.plugin.clone(), view.id.clone()));
            self.shell.left_open = true;
            self.sync_own_views(cx);
            cx.notify();
            return;
        }
        if place == Place::Sidebar {
            self.shell.right = RightView::Plugin;
            self.shell.right_plugin = Some((view.plugin.clone(), view.id.clone()));
            self.shell.right_open = true;
            self.sync_own_views(cx);
            cx.notify();
            return;
        }
        let tab = Tab::plugin(PluginTab {
            plugin: view.plugin.clone(),
            view: view.id.clone(),
            title: view.title.clone(),
            dynamic_title: None,
            attachment: None,
        });
        self.save_editor(cx);
        if place == Place::Right {
            let focused = self.editing.layout.focused;
            let pane = self.editing.layout.split_with(focused, Side::Right, tab);
            self.editing.layout.focus(pane);
        } else {
            self.editing.layout.open(tab);
        }
        self.sync_editor(window, cx);
        self.layout_changed(cx);
        self.sync_own_views(cx);
        cx.notify();
    }

    /// Makes the entities of the views shown in tabs and the sidebar, and
    /// drops those no longer shown; they follow the workspace shown.
    pub(crate) fn sync_own_views(&mut self, cx: &mut Context<Self>) {
        let workspace = self.shown_workspace();
        let shown: Vec<(PaneId, PluginTab)> = self
            .editing
            .layout
            .tabs()
            .into_iter()
            .filter_map(|(pane, _, tab)| Some((pane, tab.plugin_view.clone()?)))
            .collect();
        let Some(host) = self.plugin_host() else {
            self.plugins.tab_views.clear();
            self.plugins.side_view = None;
            self.plugins.left_view = None;
            return;
        };
        let offered = own_views(&enabled(host.as_ref()));
        let viewers = super::attachment_viewers(&enabled(host.as_ref()));
        self.plugins.tab_views.retain(|(pane, plugin, view), _| {
            shown.iter().any(|(open, tab)| {
                open == pane
                    && &tab.plugin == plugin
                    && &tab.view == view
                    && if tab.attachment.is_some() {
                        viewers.iter().any(|v| &v.plugin == plugin && &v.id == view)
                    } else {
                        offered.iter().any(|o| &o.plugin == plugin && &o.id == view)
                    }
            })
        });
        for (pane, tab) in shown {
            let key = (pane, tab.plugin.clone(), tab.view.clone());
            if self.plugins.tab_views.contains_key(&key) {
                continue;
            }
            if let Some((document, attachment)) = &tab.attachment {
                let known = viewers
                    .iter()
                    .any(|viewer| viewer.plugin == tab.plugin && viewer.id == tab.view);
                if !known {
                    continue;
                }
                let element = format!("plugin-viewer-{}-{}", tab.plugin, tab.view);
                let view = cx.new(|cx| {
                    PluginView::open_attachment(
                        host.clone(),
                        tab.plugin.clone(),
                        tab.view.clone(),
                        document.clone(),
                        attachment.clone(),
                        element,
                        cx,
                    )
                });
                self.watch_view(&view, cx);
                self.plugins.tab_views.insert(key, view);
                continue;
            }
            let known = offered
                .iter()
                .any(|own| own.plugin == tab.plugin && own.id == tab.view);
            if !known {
                continue;
            }
            let element = format!("plugin-tab-{}-{}", tab.plugin, tab.view);
            let view = cx.new(|cx| {
                PluginView::open_own(
                    host.clone(),
                    tab.plugin.clone(),
                    tab.view.clone(),
                    "tab",
                    workspace.clone(),
                    element,
                    cx,
                )
            });
            self.watch_view(&view, cx);
            self.plugins.tab_views.insert(key, view);
        }
        // The sidebar's view, while it shows one that is offered.
        let side = (self.shell.right == RightView::Plugin && self.shell.right_open)
            .then(|| self.shell.right_plugin.clone())
            .flatten()
            .filter(|(plugin, view)| {
                offered
                    .iter()
                    .any(|own| &own.plugin == plugin && &own.id == view)
            });
        match side {
            Some(key) => {
                if self
                    .plugins
                    .side_view
                    .as_ref()
                    .is_none_or(|(shown, _)| *shown != key)
                {
                    let element = format!("plugin-side-{}-{}", key.0, key.1);
                    let view = cx.new(|cx| {
                        PluginView::open_own(
                            host.clone(),
                            key.0.clone(),
                            key.1.clone(),
                            "sidebar",
                            workspace.clone(),
                            element,
                            cx,
                        )
                    });
                    self.watch_view(&view, cx);
                    self.plugins.side_view = Some((key, view));
                }
            }
            None if !self.shell.right_open => {}
            None => self.plugins.side_view = None,
        }
        // The left sidebar's view, while it shows one that is offered.
        let left_side = (self.shell.left == LeftView::Plugin && self.shell.left_open)
            .then(|| self.shell.left_plugin.clone())
            .flatten()
            .filter(|(plugin, view)| {
                offered
                    .iter()
                    .any(|own| &own.plugin == plugin && &own.id == view)
            });
        match left_side {
            Some(key) => {
                if self
                    .plugins
                    .left_view
                    .as_ref()
                    .is_none_or(|(shown, _)| *shown != key)
                {
                    let element = format!("plugin-left-{}-{}", key.0, key.1);
                    let view = cx.new(|cx| {
                        PluginView::open_own(
                            host.clone(),
                            key.0.clone(),
                            key.1.clone(),
                            "left",
                            workspace.clone(),
                            element,
                            cx,
                        )
                    });
                    self.watch_view(&view, cx);
                    self.plugins.left_view = Some((key, view));
                }
            }
            None if !self.shell.left_open => {}
            None => self.plugins.left_view = None,
        }
        let views: Vec<Entity<PluginView>> = self
            .plugins
            .tab_views
            .values()
            .cloned()
            .chain(self.plugins.side_view.iter().map(|(_, view)| view.clone()))
            .chain(self.plugins.left_view.iter().map(|(_, view)| view.clone()))
            .collect();
        for view in views {
            view.update(cx, |view, cx| view.set_workspace(workspace.clone(), cx));
        }
    }

    /// Opens an attached file in an enabled plugin's attachment viewer tab
    /// if one declares its media type (section 6.19). Returns `true` if opened.
    pub fn open_attachment_viewer(
        &mut self,
        workspace: crate::shared::model::ItemId,
        document: crate::shared::model::ItemId,
        attachment: crate::shared::model::ItemId,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(host) = self.plugin_host() else {
            return false;
        };
        let media = crate::shared::attachments::media_type(name);
        let Some(viewer) = super::viewer_for(&enabled(host.as_ref()), media) else {
            return false;
        };
        let doc_id = super::document_id(workspace, document);
        let att_id = format!(
            "{}.{}.{}",
            workspace.encode(),
            document.encode(),
            attachment.encode()
        );
        let title = if name.is_empty() {
            viewer.title.clone()
        } else {
            name.to_owned()
        };
        let tab = Tab::plugin(PluginTab {
            plugin: viewer.plugin,
            view: viewer.id,
            title,
            dynamic_title: None,
            attachment: Some((doc_id, att_id)),
        });
        self.save_editor(cx);
        self.editing.layout.open(tab);
        self.sync_editor(window, cx);
        self.layout_changed(cx);
        self.sync_own_views(cx);
        cx.notify();
        true
    }

    /// The title of a tab of a plugin's view: the view's dynamic title from
    /// its latest answer, its manifest title, or the title it was opened with.
    pub(crate) fn own_view_title(&self, tab: &PluginTab) -> String {
        if let Some(title) = tab.dynamic_title.as_deref().filter(|t| !t.is_empty()) {
            return title.to_owned();
        }
        self.own_view(&tab.plugin, &tab.view)
            .map(|own| own.title)
            .unwrap_or_else(|| tab.title.clone())
    }

    /// Renders pre-parsed plugin view header action buttons (shared by tabs,
    /// sidebars, fullscreen views, and editor panes).
    pub(crate) fn render_plugin_action_buttons(
        view: &Entity<PluginView>,
        prefix: &str,
        xsmall: bool,
        cx: &App,
    ) -> Vec<AnyElement> {
        use gpui_kit::component::Sizable as _;
        use gpui_kit::component::button::{Button, ButtonVariants as _};
        let read = view.read(cx);
        let actions = read.actions().to_vec();
        if actions.is_empty() {
            return Vec::new();
        }
        let weak = view.downgrade();
        let instance = read.instance().to_owned();
        actions
            .into_iter()
            .enumerate()
            .map(|(idx, (action_id, label, icon))| {
                let weak = weak.clone();
                let pressed = action_id.clone();
                let mut btn =
                    Button::new(SharedString::from(format!("{prefix}-{instance}-{idx}"))).ghost();
                btn = if xsmall { btn.xsmall() } else { btn.small() };
                let has_icon = icon.is_some();
                if let Some(icon) = icon {
                    btn = btn.icon(icon.icon());
                }
                if !label.is_empty() {
                    if has_icon {
                        btn = btn.tooltip(SharedString::from(label.clone()));
                    } else {
                        btn = btn.label(SharedString::from(label.clone()));
                    }
                    btn = btn.accessibility_label(SharedString::from(label));
                }
                btn.on_click(move |event: &ClickEvent, _, cx| {
                    let mut mods = Vec::with_capacity(4);
                    let m = event.modifiers();
                    if m.shift {
                        mods.push("shift".to_owned());
                    }
                    if m.control {
                        mods.push("ctrl".to_owned());
                    }
                    if m.alt {
                        mods.push("alt".to_owned());
                    }
                    if m.platform {
                        mods.push("meta".to_owned());
                    }
                    let _ = weak.update(cx, |v, cx| v.press_with_modifiers(&pressed, mods, cx));
                })
                .into_any_element()
            })
            .collect()
    }

    /// Compact header bar showing a plugin view's dynamic `title` (when
    /// `show_title` is true) and/or `actions` buttons (`docs/plugins.md`, 5.1),
    /// with an optional trailing control (such as the fullscreen close button).
    pub(crate) fn render_plugin_view_header_with_trailing(
        view: &Entity<PluginView>,
        show_title: bool,
        fallback_title: Option<&str>,
        trailing: Option<AnyElement>,
        cx: &App,
    ) -> Option<AnyElement> {
        use gpui_kit::component::label::Label;
        use gpui_kit::component::{ActiveTheme as _, h_flex};
        let read = view.read(cx);
        let title = if show_title {
            read.title()
                .filter(|t| !t.is_empty())
                .or(fallback_title.filter(|t| !t.is_empty()))
                .map(str::to_owned)
        } else {
            None
        };
        let buttons = Self::render_plugin_action_buttons(view, "plugin-action", false, cx);
        if title.is_none() && buttons.is_empty() {
            return None;
        }
        let instance = read.instance().to_owned();
        Some(
            h_flex()
                .id(SharedString::from(format!("plugin-view-header-{instance}")))
                .test_support()
                .flex_shrink_0()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .px_3()
                .py_1p5()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(match title {
                    Some(title) => div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .child(
                            Label::new(title)
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .truncate(),
                        )
                        .into_any_element(),
                    None => div().flex_1().into_any_element(),
                })
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .children(buttons)
                        .children(trailing),
                )
                .into_any_element(),
        )
    }

    /// Compact header bar showing a plugin view's dynamic `title` (when
    /// `show_title` is true) and/or `actions` buttons (`docs/plugins.md`, 5.1).
    pub(crate) fn render_plugin_view_header(
        view: &Entity<PluginView>,
        show_title: bool,
        fallback_title: Option<&str>,
        cx: &App,
    ) -> Option<AnyElement> {
        Self::render_plugin_view_header_with_trailing(view, show_title, fallback_title, None, cx)
    }

    /// A pane's tab of a plugin's view, or what says its plugin is missing.
    pub(crate) fn render_own_view_tab(
        &self,
        pane: PaneId,
        tab: &PluginTab,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use gpui_kit::component::v_flex;
        match self
            .plugins
            .tab_views
            .get(&(pane, tab.plugin.clone(), tab.view.clone()))
        {
            Some(view) => {
                let bar = self.render_plugin_permission_bar(&tab.plugin, cx);
                let header = Self::render_plugin_view_header(view, false, None, cx);
                if bar.is_some() || header.is_some() {
                    v_flex()
                        .id(ElementId::NamedInteger(
                            "own-view".into(),
                            u64::from(pane.0),
                        ))
                        .test_support()
                        .size_full()
                        .children(bar)
                        .children(header)
                        .child(div().flex_1().min_h_0().w_full().child(view.clone()))
                        .into_any_element()
                } else {
                    div()
                        .id(ElementId::NamedInteger(
                            "own-view".into(),
                            u64::from(pane.0),
                        ))
                        .test_support()
                        .size_full()
                        .child(view.clone())
                        .into_any_element()
                }
            }
            None => div()
                .id("plugin-view-missing")
                .test_support()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(crate::i18n::tr_with(
                    "plugins.view_needs_plugin",
                    &[("plugin", &tab.plugin)],
                ))
                .into_any_element(),
        }
    }

    /// The right sidebar's view of a plugin.
    pub(crate) fn render_side_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use gpui_kit::component::v_flex;
        let ((plugin, _), view) = self.plugins.side_view.as_ref()?;
        let bar = self.render_plugin_permission_bar(plugin, cx);
        let header = Self::render_plugin_view_header(view, true, None, cx);
        Some(if bar.is_some() || header.is_some() {
            v_flex()
                .id("plugin-side-view")
                .test_support()
                .size_full()
                .children(bar)
                .children(header)
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_hidden()
                        .child(view.clone()),
                )
                .into_any_element()
        } else {
            div()
                .id("plugin-side-view")
                .test_support()
                .size_full()
                .child(view.clone())
                .into_any_element()
        })
    }

    /// The left sidebar's view of a plugin (section 6.10).
    pub(crate) fn render_left_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use gpui_kit::component::v_flex;
        let ((plugin, _), view) = self.plugins.left_view.as_ref()?;
        let bar = self.render_plugin_permission_bar(plugin, cx);
        let header = Self::render_plugin_view_header(view, true, None, cx);
        Some(if bar.is_some() || header.is_some() {
            v_flex()
                .id("plugin-left-view")
                .test_support()
                .size_full()
                .children(bar)
                .children(header)
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_hidden()
                        .child(view.clone()),
                )
                .into_any_element()
        } else {
            div()
                .id("plugin-left-view")
                .test_support()
                .size_full()
                .child(view.clone())
                .into_any_element()
        })
    }

    /// Host-owned, non-overrideable attribution badge rendered above third-party
    /// plugin dialogs and fullscreen overlays so a plugin cannot spoof RefMD's
    /// own authentication, recovery, or permission prompts (threat model N20).
    pub(crate) fn render_third_party_attribution(
        plugin_id: &str,
        plugin_name: &str,
        cx: &App,
    ) -> AnyElement {
        use gpui_kit::assets::IconName;
        use gpui_kit::component::label::Label;
        use gpui_kit::component::{ActiveTheme as _, Icon, h_flex};
        let clean_name = super::view::sanitize_chrome_text(plugin_name, 64);
        let clean_id = super::view::sanitize_chrome_text(plugin_id, 64);
        let label = if clean_name.is_empty() || clean_name == clean_id {
            clean_id.clone()
        } else {
            format!("{clean_name} ({clean_id})")
        };
        h_flex()
            .id(SharedString::from(format!(
                "plugin-attribution-{plugin_id}"
            )))
            .test_support()
            .flex_shrink_0()
            .w_full()
            .items_center()
            .gap_2()
            .px_2p5()
            .py_1()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary)
            .child(
                Icon::new(IconName::Puzzle)
                    .size(px(13.))
                    .text_color(cx.theme().muted_foreground),
            )
            .child(
                Label::new(crate::i18n::tr("plugins.third_party_badge"))
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(cx.theme().foreground),
            )
            .child(
                div().flex_1().min_w_0().overflow_hidden().child(
                    Label::new(label)
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .truncate(),
                ),
            )
            .into_any_element()
    }

    /// A plugin's full-screen view over the whole window; Escape returns to
    /// the window (section 6.18). Third-party plugins always show a protected
    /// host attribution chrome bar (threat model N20).
    pub(crate) fn render_fullscreen(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use gpui_kit::assets::IconName as AssetIconName;
        use gpui_kit::component::button::{Button, ButtonVariants as _};
        use gpui_kit::component::label::Label;
        use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex, v_flex};
        use gpui_kit::prelude::FluentBuilder as _;
        let view = self.plugins.fullscreen.as_ref()?;
        let (plugin_id, plugin_name, dynamic_title) = {
            let read = view.read(cx);
            (
                read.plugin().to_owned(),
                read.plugin_display_name().to_owned(),
                read.title().filter(|t| !t.is_empty()).map(str::to_owned),
            )
        };
        let header = {
            let buttons = Self::render_plugin_action_buttons(view, "plugin-action", false, cx);
            let clean_name = super::view::sanitize_chrome_text(&plugin_name, 64);
            let clean_id = super::view::sanitize_chrome_text(&plugin_id, 64);
            let source_label = if clean_name.is_empty() || clean_name == clean_id {
                clean_id.clone()
            } else {
                format!("{clean_name} ({clean_id})")
            };
            Some(
                h_flex()
                    .id(SharedString::from(format!(
                        "plugin-fullscreen-attribution-{plugin_id}"
                    )))
                    .test_support()
                    .flex_shrink_0()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_1p5()
                    .bg(cx.theme().secondary)
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            .child(
                                Icon::new(AssetIconName::Puzzle)
                                    .size(px(14.))
                                    .text_color(cx.theme().muted_foreground),
                            )
                            .child(
                                Label::new(crate::i18n::tr("plugins.third_party_badge"))
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().foreground),
                            )
                            .child(
                                div().min_w_0().overflow_hidden().child(
                                    Label::new(source_label)
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .truncate(),
                                ),
                            )
                            .when_some(dynamic_title, |row, title| {
                                row.child(
                                    Label::new("·")
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground),
                                )
                                .child(
                                    div().min_w_0().overflow_hidden().child(
                                        Label::new(title)
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .truncate(),
                                    ),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1()
                            .children(buttons)
                            .child(
                                Button::new("close-plugin-fullscreen")
                                    .ghost()
                                    .small()
                                    .icon(IconName::Close)
                                    .label(crate::i18n::tr("plugins.exit_fullscreen"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.plugins.fullscreen = None;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .into_any_element(),
            )
        };
        let has_header = header.is_some();
        Some(
            v_flex()
                .id("plugin-fullscreen")
                .test_support()
                .size_full()
                .relative()
                .bg(cx.theme().background)
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        cx.stop_propagation();
                        this.plugins.fullscreen = None;
                        cx.notify();
                    }
                }))
                .children(header)
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_hidden()
                        .child(view.clone()),
                )
                .when(!has_header, |this| {
                    this.child(
                        div().absolute().top_3().right_3().child(
                            Button::new("close-plugin-fullscreen")
                                .ghost()
                                .small()
                                .icon(IconName::Close)
                                .tooltip(crate::i18n::tr("common.close"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.plugins.fullscreen = None;
                                    cx.notify();
                                })),
                        ),
                    )
                })
                .into_any_element(),
        )
    }

    /// Shows what plugins opened in answer to the user.
    pub(crate) fn apply_openings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.plugin_host() else {
            return;
        };
        for opened in host.take_openings() {
            match opened.opening {
                Opening::Document {
                    document,
                    place,
                    position,
                } => {
                    let Some((workspace, resource)) = parse_document_id(&document) else {
                        continue;
                    };
                    if let Some(position) = position {
                        self.plugins.pending_position = Some(((workspace, resource), position));
                    }
                    match place {
                        Place::Fullscreen => {
                            let kind = self
                                .documents
                                .iter()
                                .find(|item| item.resource == resource)
                                .map(|item| item.kind.clone());
                            if let Some((plugin, id)) = kind.as_deref().and_then(super::parse_kind)
                            {
                                let view = cx.new(|cx| {
                                    PluginView::open(
                                        host.clone(),
                                        plugin.to_owned(),
                                        id.to_owned(),
                                        "fullscreen",
                                        Some(document.clone()),
                                        format!("plugin-fullscreen-{plugin}-{id}"),
                                        cx,
                                    )
                                });
                                self.watch_view(&view, cx);
                                self.refresh_plugin_view_attachments(
                                    workspace, resource, &view, cx,
                                );
                                self.plugins.fullscreen = Some(view);
                                cx.notify();
                            } else {
                                self.open_item(workspace, resource, window, cx);
                            }
                        }
                        Place::Right if self.workspace == Some(workspace) => {
                            self.open_to_the_right(resource, window, cx)
                        }
                        Place::NewTab => {
                            self.editing.new_tab = true;
                            self.open_item(workspace, resource, window, cx)
                        }
                        _ => self.open_item(workspace, resource, window, cx),
                    }
                }
                Opening::View { view, place } => {
                    if let Some(own) = self.own_view(&opened.plugin, &view) {
                        self.open_view_in(&own, place, window, cx);
                    }
                }
            }
        }
    }

    /// Places the caret where a plugin opened a document, once its editor
    /// shows it.
    pub(crate) fn apply_pending_position(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((document, _)) = &self.plugins.pending_position else {
            return;
        };
        let Some(editor) = self.editor.clone() else {
            return;
        };
        let shown = {
            let editor = editor.read(cx);
            (editor.workspace(), editor.resource())
        };
        if shown != *document {
            return;
        }
        if let Some((_, position)) = self.plugins.pending_position.take() {
            editor.update(cx, |editor, cx| {
                editor.reveal_position(&position, window, cx)
            });
        }
    }

    /// Keeps the tabs plugins read current, starts the task that wakes when
    /// plugins ask something of the interface, and applies what they asked.
    pub(crate) fn sync_client_calls(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.plugin_host() else {
            return;
        };
        let Some(calls) = host.client_calls() else {
            return;
        };
        if self.plugins.client_calls.is_none()
            && let Some(mut woken) = calls.take_woken()
        {
            self.plugins.client_calls = Some(cx.spawn_in(window, async move |this, cx| {
                use futures::StreamExt as _;
                while woken.next().await.is_some() {
                    if this
                        .update_in(cx, |this, window, cx| this.apply_client_calls(window, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }
        let focused = self.editing.layout.focused;
        let mut tabs = Vec::new();
        for pane in self.editing.layout.panes() {
            for (index, tab) in pane.tabs.iter().enumerate() {
                let document = tab.document().map(|(workspace, resource)| {
                    let kind = if self.workspace == Some(workspace) {
                        self.documents
                            .iter()
                            .find(|item| item.resource == resource)
                            .map(|item| item.kind.clone())
                            .unwrap_or_else(|| "markdown".to_owned())
                    } else {
                        "markdown".to_owned()
                    };
                    (
                        super::document_id(workspace, resource),
                        workspace.encode(),
                        kind,
                    )
                });
                let view = tab
                    .plugin_view
                    .as_ref()
                    .map(|view| (view.plugin.clone(), view.view.clone()));
                tabs.push(super::client::ShownTab {
                    pane: pane.id.0.to_string(),
                    document,
                    view,
                    title: self.tab_title(tab),
                    active: pane.id == focused && index == pane.active,
                });
            }
        }
        calls.set_tabs(tabs);
        self.apply_client_calls(window, cx);
    }

    /// Performs what plugins asked of the interface (`view.update`,
    /// `commands.run`, `settings.set`).
    pub(crate) fn apply_client_calls(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.plugin_host() else {
            return;
        };
        let Some(calls) = host.client_calls() else {
            return;
        };
        for asked in calls.take_asked() {
            match asked {
                super::client::Asked::Update { instance, updates } => {
                    let view = self
                        .all_plugin_views()
                        .into_iter()
                        .find(|view| view.read(cx).instance() == instance);
                    if let Some(view) = view {
                        view.update(cx, |view, cx| view.apply_updates(updates, cx));
                    }
                }
                super::client::Asked::Timer { instance, id, spec } => {
                    let view = self
                        .all_plugin_views()
                        .into_iter()
                        .find(|view| view.read(cx).instance() == instance);
                    if let Some(view) = view {
                        view.update(cx, |view, cx| view.set_user_timer(id, spec, cx));
                    }
                }
                super::client::Asked::ViewPresence { instance, state } => {
                    let view = self
                        .all_plugin_views()
                        .into_iter()
                        .find(|view| view.read(cx).instance() == instance);
                    if let Some(view) = view {
                        let target = {
                            let read = view.read(cx);
                            read.document()
                                .and_then(super::parse_document_id)
                                .map(|(ws, res)| {
                                    (ws, res, read.plugin().to_owned(), read.view_id().to_owned())
                                })
                        };
                        if let Some((ws, res, plugin_id, view_id)) = target
                            && !crate::shared::scratch::is_scratch_workspace(ws)
                        {
                            let is_personal = !self
                                .workspace_plugins
                                .get(&ws)
                                .is_some_and(|cfg| cfg.plugins.contains_key(&plugin_id));
                            if state.is_some() && is_personal && !self.can_personal_plugins_in(ws) {
                                continue;
                            }
                            self.backend.open_presence(ws, res);
                            let backend = self.backend.clone();
                            let send_fn = std::rc::Rc::new(move |next_state: Option<String>| {
                                backend.send_view_presence(
                                    ws,
                                    res,
                                    plugin_id.clone(),
                                    view_id.clone(),
                                    next_state,
                                );
                            });
                            view.update(cx, |view, cx| {
                                view.schedule_outbound_presence(state, send_fn, cx);
                            });
                        }
                    }
                }
                super::client::Asked::Run { command, .. } => {
                    self.run_command(command, window, cx);
                }
                super::client::Asked::Settings { plugin, value } => {
                    host.save_settings(&plugin, value);
                }
                super::client::Asked::Progress { plugin, progress } => {
                    match progress {
                        Some(progress) => {
                            self.plugin_progress = Some((plugin, progress));
                        }
                        None => {
                            if self
                                .plugin_progress
                                .as_ref()
                                .is_some_and(|(active, _)| active == &plugin)
                            {
                                self.plugin_progress = None;
                            }
                        }
                    }
                    cx.notify();
                }
            }
        }
    }

    /// Every plugin view currently shown in the workbench.
    pub(crate) fn all_plugin_views(&self) -> Vec<Entity<PluginView>> {
        self.plugins
            .tab_views
            .values()
            .cloned()
            .chain(self.plugins.side_view.iter().map(|(_, view)| view.clone()))
            .chain(self.plugins.left_view.iter().map(|(_, view)| view.clone()))
            .chain(self.plugins.fullscreen.iter().cloned())
            .chain(self.plugins.panes.iter().map(|(_, view)| view.clone()))
            .chain(
                self.plugins
                    .status_items
                    .iter()
                    .map(|(_, view)| view.clone()),
            )
            .chain(
                self.plugins
                    .doc_headers
                    .values()
                    .flatten()
                    .map(|(_, _, view)| view.clone()),
            )
            .chain(self.plugins.dialog.iter().cloned())
            .chain(
                self.plugins
                    .settings_views
                    .iter()
                    .filter_map(WeakEntity::upgrade),
            )
            .chain(
                self.editing
                    .open
                    .values()
                    .filter_map(|open| open.view.clone()),
            )
            .chain(self.editing.open.values().filter_map(|open| {
                open.plugin_preview
                    .as_ref()
                    .map(|(_, _, view)| view.clone())
            }))
            .collect()
    }
}
