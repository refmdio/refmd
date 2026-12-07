//! Views of plugins' own, not of a document (docs/plugins.md, section
//! 6.10), in tabs and in the right sidebar, and what plugins open in answer
//! to the user with `workspace.open` (section 2.4): a document, in the
//! focused tab, a new one, or a pane to the right, or one of their views.

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::*;

use super::view::PluginView;
use super::{Opening, OwnView, Place, enabled, own_views, parse_document_id};
use crate::shared::layout::{PaneId, PluginTab, Side, Tab};
use crate::shared::shell::RightView;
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

    /// Opens a view in its place: the right sidebar, or a tab.
    pub fn open_own_view(&mut self, view: &OwnView, window: &mut Window, cx: &mut Context<Self>) {
        let place = if view.sidebar {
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
        self.plugins.tab_views.retain(|(pane, plugin, view), _| {
            shown
                .iter()
                .any(|(open, tab)| open == pane && &tab.plugin == plugin && &tab.view == view)
        });
        let Some(host) = self.plugin_host() else {
            return;
        };
        let offered = own_views(&enabled(host.as_ref()));
        for (pane, tab) in shown {
            let key = (pane, tab.plugin.clone(), tab.view.clone());
            let known = offered
                .iter()
                .any(|own| own.plugin == tab.plugin && own.id == tab.view);
            if !known || self.plugins.tab_views.contains_key(&key) {
                continue;
            }
            let element = format!("plugin-tab-{}-{}", tab.plugin, tab.view);
            let view = cx.new(|cx| {
                PluginView::open_own(
                    host.clone(),
                    tab.plugin.clone(),
                    tab.view.clone(),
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
        let views: Vec<Entity<PluginView>> = self
            .plugins
            .tab_views
            .values()
            .cloned()
            .chain(self.plugins.side_view.iter().map(|(_, view)| view.clone()))
            .collect();
        for view in views {
            view.update(cx, |view, cx| view.set_workspace(workspace.clone(), cx));
        }
    }

    /// The title of a tab of a plugin's view: the view's title now, or the
    /// one it was opened with when its plugin is missing.
    pub(crate) fn own_view_title(&self, tab: &PluginTab) -> String {
        self.own_view(&tab.plugin, &tab.view)
            .map(|own| own.title)
            .unwrap_or_else(|| tab.title.clone())
    }

    /// A pane's tab of a plugin's view, or what says its plugin is missing.
    pub(crate) fn render_own_view_tab(&self, pane: PaneId, tab: &PluginTab) -> AnyElement {
        match self
            .plugins
            .tab_views
            .get(&(pane, tab.plugin.clone(), tab.view.clone()))
        {
            Some(view) => div()
                .id(ElementId::NamedInteger(
                    "own-view".into(),
                    u64::from(pane.0),
                ))
                .test_support()
                .size_full()
                .overflow_y_scroll()
                .px_6()
                .py_4()
                .child(view.clone())
                .into_any_element(),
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
    pub(crate) fn render_side_view(&self) -> Option<AnyElement> {
        let (_, view) = self.plugins.side_view.as_ref()?;
        Some(
            div()
                .id("plugin-side-view")
                .test_support()
                .size_full()
                .overflow_y_scroll()
                .p_3()
                .child(view.clone())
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
                Opening::Document { document, place } => {
                    let Some((workspace, resource)) = parse_document_id(&document) else {
                        continue;
                    };
                    match place {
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

    /// The entity of a plugin's view shown in a tab or the sidebar.
    #[cfg(test)]
    pub fn own_view_entity(&self, plugin: &str, view: &str) -> Option<Entity<PluginView>> {
        self.plugins
            .tab_views
            .iter()
            .find(|((_, own_plugin, own_view), _)| own_plugin == plugin && own_view == view)
            .map(|(_, view)| view.clone())
            .or_else(|| {
                self.plugins
                    .side_view
                    .as_ref()
                    .filter(|((own_plugin, own_view), _)| own_plugin == plugin && own_view == view)
                    .map(|(_, view)| view.clone())
            })
    }
}
