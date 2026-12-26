use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::plugins;
use crate::shared::workbench::{Hooks, Workbench};

/// Hosts a plugin's `"settings"` [`PluginView`](crate::shared::plugins::view::PluginView)
/// inside a Settings or Workspace dialog alongside client-owned inline
/// permission and `network:user` server-origin grant bars.
///
/// The inner `PluginView` is created lazily on the first `render` so opening
/// Settings or Workspace Settings does not spawn Workers / `view.open` for
/// plugins the user has not navigated to.
pub(super) struct PluginSettingsHostView<B: Hooks> {
    workbench: WeakEntity<Workbench<B>>,
    host: Rc<dyn plugins::PluginHost>,
    plugin_id: String,
    workspace_id: Option<String>,
    element_id: String,
    view: Option<Entity<plugins::view::PluginView>>,
    server_input: Option<Entity<gpui_kit::component::input::InputState>>,
    server_error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl<B: Hooks> PluginSettingsHostView<B> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        workbench: WeakEntity<Workbench<B>>,
        host: Rc<dyn plugins::PluginHost>,
        plugin_id: String,
        workspace_id: Option<String>,
        element_id: String,
        declares_user_network: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        use gpui_kit::component::input::{InputEvent, InputState};

        let mut subscriptions = Vec::new();
        if let Some(wb) = workbench.upgrade() {
            subscriptions.push(cx.observe(&wb, |_, _, cx| cx.notify()));
        }
        let server_input = if declares_user_network {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("https://example.com"));
            subscriptions.push(
                cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.submit_server_origin(window, cx),
                    InputEvent::Change if this.server_error.take().is_some() => {
                        cx.notify();
                    }
                    _ => {}
                }),
            );
            Some(input)
        } else {
            None
        };

        Self {
            workbench,
            host,
            plugin_id,
            workspace_id,
            element_id,
            view: None,
            server_input,
            server_error: None,
            _subscriptions: subscriptions,
        }
    }

    fn ensure_view(&mut self, cx: &mut Context<Self>) -> Entity<plugins::view::PluginView> {
        if let Some(view) = &self.view {
            return view.clone();
        }
        let host = self.host.clone();
        let plugin_id = self.plugin_id.clone();
        let workspace_id = self.workspace_id.clone();
        let element_id = self.element_id.clone();
        let view = cx.new(|cx| {
            plugins::view::PluginView::open_own(
                host,
                plugin_id,
                "settings",
                "settings",
                workspace_id,
                element_id,
                cx,
            )
        });
        if let Some(wb) = self.workbench.upgrade() {
            let view_for_wb = view.clone();
            wb.update(cx, |wb, cx| {
                wb.watch_view(&view_for_wb, cx);
                wb.plugins
                    .settings_views
                    .retain(|weak| weak.upgrade().is_some());
                wb.plugins.settings_views.push(view_for_wb.downgrade());
            });
        }
        self.view = Some(view.clone());
        view
    }

    fn submit_server_origin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.server_input.clone() else {
            return;
        };
        let Some(wb) = self.workbench.upgrade() else {
            return;
        };
        let raw = input.read(cx).value().to_string();
        let plugin_id = self.plugin_id.clone();
        match wb.update(cx, |wb, cx| {
            wb.grant_plugin_server_origin(&plugin_id, &raw, window, cx)
        }) {
            Ok(()) => {
                self.server_error = None;
                input.update(cx, |input, cx| input.set_value("", window, cx));
                cx.notify();
            }
            Err(error) => {
                self.server_error = Some(error);
                cx.notify();
            }
        }
    }
}

impl<B: Hooks> Render for PluginSettingsHostView<B> {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_kit::component::input::Input;

        let theme = cx.theme().clone();
        let (permission_bar, pending_server) = self
            .workbench
            .upgrade()
            .map(|wb| {
                let bar = wb.update(cx, |wb, cx| {
                    wb.render_plugin_permission_bar(&self.plugin_id, cx)
                });
                let server = wb.read(cx).pending_server_origin_for(&self.plugin_id);
                (bar, server)
            })
            .unwrap_or((None, None));

        v_flex()
            .size_full()
            .gap_3()
            .when_some(permission_bar, |this, bar| {
                this.child(
                    div()
                        .rounded_md()
                        .overflow_hidden()
                        .border_1()
                        .border_color(theme.border)
                        .child(bar),
                )
            })
            .when_some(
                pending_server.zip(self.server_input.clone()),
                |this, (info, input)| {
                    let plugin_key = info.id.clone();
                    let name = info.name();
                    this.child(
                        v_flex()
                            .id(SharedString::from(format!(
                                "plugin-server-bar-{plugin_key}"
                            )))
                            .test_support()
                            .w_full()
                            .px_3()
                            .py_2()
                            .gap_2()
                            .rounded_md()
                            .bg(theme.muted)
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        Icon::new(gpui_kit::assets::IconName::Shield)
                                            .size_4()
                                            .text_color(theme.muted_foreground),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_xs()
                                            .text_color(theme.foreground)
                                            .child(tr_with(
                                                "plugins.inline_server_prompt",
                                                &[("name", &name)],
                                            )),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div().flex_1().min_w_0().child(Input::new(&input).small()),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "grant-plugin-server-inline-{plugin_key}"
                                        )))
                                        .primary()
                                        .small()
                                        .label(tr("plugins.grant"))
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.submit_server_origin(window, cx);
                                            }),
                                        ),
                                    ),
                            )
                            .when_some(self.server_error.clone(), |this, err| {
                                this.child(div().text_xs().text_color(theme.danger).child(err))
                            }),
                    )
                },
            )
            .child(div().flex_1().min_h_0().child(self.ensure_view(cx)))
    }
}
