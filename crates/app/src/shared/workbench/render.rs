//! Rendering and focus wiring for [`Workbench`].

use super::*;

impl<B: Hooks> Focusable for Workbench<B> {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl<B: Hooks> Render for Workbench<B> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.shell.right_open {
            B::prepare_side_views(self, window, cx);
        }
        // Plugins' own views follow their tabs and the workspace shown, and
        // what plugins opened in answer to the user shows; those that ask
        // are told when the workspace's documents change.
        self.sync_own_views(cx);
        self.sync_status_items(cx);
        self.sync_document_headers(cx);
        self.sync_plugin_previews(cx);
        self.sync_tree_decorations(cx);
        self.sync_client_calls(window, cx);
        self.apply_openings(window, cx);
        self.apply_pending_plugin_attach(window, cx);
        if let Some(resource) = self.pending_open
            && self.workspace.is_some()
            && self.documents.iter().any(|doc| doc.resource == resource)
        {
            self.pending_open = None;
            self.open_document(resource, window, cx);
        } else if self.is_guest()
            && self.workspace.is_some()
            && self.editor.is_none()
            && self
                .editing
                .layout
                .tabs()
                .iter()
                .all(|(_, _, tab)| tab.is_blank())
            && let Some(first) = self
                .documents
                .iter()
                .find(|doc| !doc.is_folder())
                .map(|doc| doc.resource)
        {
            self.pending_open = None;
            if self.documents.len() <= 1 {
                self.shell.left_open = false;
            }
            self.open_document(first, window, cx);
        }
        self.apply_pending_route(window, cx);
        self.apply_pending_position(window, cx);
        self.sync_route(cx);
        if self.lists_loaded {
            self.notice_documents_changed(cx);
        }
        // Once the lists arrive, focus moves from the window to a control
        // (WCAG 2.4.3), unless something took it meanwhile.
        if self.land_pending && self.lists_loaded {
            if self.focus.is_focused(window) {
                self.land_focus(window, cx);
            } else {
                self.land_pending = false;
            }
        }
        let language = crate::i18n::current();
        if self.language != Some(language) {
            self.language = Some(language);
            self.search.update(cx, |search, cx| {
                search.set_placeholder(tr("workbench.search"), window, cx)
            });
        }
        // The theme's own colors again, once no protected surface is shown.
        crate::shared::theme_parts::release_protected_controls(window, cx);
        self.share_around_dialogs(window, cx);
        self.end_drag(cx);
        let element = v_flex()
            .id("workbench")
            .capture_key_down(
                cx.listener(|this, event: &KeyDownEvent, _, cx| this.link_preview_key(event, cx)),
            )
            .on_action(cx.listener(
                |this, _: &crate::shared::comments_host::AddComment, window, cx| {
                    this.add_comment(window, cx)
                },
            ))
            .on_action(cx.listener(
                |this, action: &crate::shared::editor::RunPluginCommand, window, cx| {
                    let target = if let Some(link) = &action.link {
                        let document = this.editor.as_ref().map(|editor| {
                            let editor = editor.read(cx);
                            (editor.workspace(), editor.resource())
                        });
                        crate::shared::plugins::ui::CommandTarget::Link {
                            document,
                            link: link.clone(),
                        }
                    } else if let Some(tag) = &action.tag {
                        crate::shared::plugins::ui::CommandTarget::Tag(tag.clone())
                    } else {
                        crate::shared::plugins::ui::CommandTarget::Active
                    };
                    this.run_plugin_command_on(&action.plugin, &action.command, target, window, cx)
                },
            ))
            .track_focus(&self.focus)
            .key_context("Workbench")
            .on_action(
                cx.listener(|this, _: &NewDocument, window, cx| this.new_document(window, cx)),
            )
            .on_action(cx.listener(|this, _: &NewFolder, window, cx| this.new_folder(window, cx)))
            .on_action(
                cx.listener(|this, _: &NewWorkspace, window, cx| this.new_workspace(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &FocusSearch, window, cx| this.focus_search(window, cx)),
            );
        // In a window narrower than 48 rem, the sidebar's 16 and 32 for the
        // document, as at 320 CSS pixels or with text at 200%, the sidebar
        // and the document take turns (WCAG 1.4.10, 1.4.4).
        let viewport = window.viewport_size();
        let visible = window.fully_visible_bounds();
        let inset_top = visible.origin.y.max(px(0.));
        let inset_left = visible.origin.x.max(px(0.));
        let inset_bottom = (viewport.height - visible.bottom()).max(px(0.));
        let inset_right = (viewport.width - visible.right()).max(px(0.));
        let keyboard_open = inset_bottom > px(120.);
        let narrow = visible.size.width < window.rem_size() * 48.;
        self.shell.narrow = narrow;
        let main = v_flex()
            .size_full()
            .min_w_0()
            .child(announcer(cx))
            .child(div().flex_1().min_h_0().child(self.render_main(window, cx)))
            .into_any_element();
        let element = B::actions(element, cx)
            .size_full()
            .when(!narrow, |this| {
                this.pt(inset_top)
                    .pb(inset_bottom)
                    .pl(inset_left)
                    .pr(inset_right)
            })
            .when(narrow, |this| {
                this.pl(inset_left)
                    .pr(inset_right)
                    .when(keyboard_open, |this| this.pb(inset_bottom))
            })
            .relative()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .themed(&chain(&["window"]), cx)
            .children(area_layer(&chain(&["window"]), window, cx))
            // The warning that history has forked spans the window above
            // everything else, which the window's own rules cannot rearrange,
            // so that no other part can squeeze or cover it (themes section 8).
            .child(self.forks.clone())
            .children(self.render_link_preview(cx));
        if let Some(fullscreen) = self.render_fullscreen(cx) {
            return element.child(fullscreen);
        }
        if !narrow {
            return element.child(self.render_frame(main, window, cx));
        }
        // In a narrow window the files, or the right sidebar's views, take
        // the document's place, and a mobile bottom bar exposes all primary
        // navigation (Files, Search, New, Commands, Settings) within thumb reach.
        let open = self.sidebar_open;
        let right = !open && self.shell.right_open;
        let tab_switcher = (!open && !right).then(|| self.render_mobile_tab_switcher(cx));
        element.child(
            v_flex()
                .w_full()
                .flex_1()
                .min_h_0()
                .child({
                    let controls = crate::shared::shell::window_controls(window, cx);
                    let has_controls = controls.is_some();
                    h_flex()
                        .h(px(44.) + inset_top)
                        .pt(inset_top)
                        .flex_none()
                        .pl(px(8.) + crate::shared::shell::macos_header_left_inset(false))
                        .when(!has_controls, |this| this.pr_2())
                        .gap_1()
                        .bg(cx.theme().sidebar)
                        .border_b_1()
                        .border_color(cx.theme().sidebar_border)
                        .items_center()
                        .child(
                            Button::new("toggle-sidebar")
                                .ghost()
                                .icon(if open || right {
                                    IconName::ChevronLeft
                                } else {
                                    IconName::PanelLeftOpen
                                })
                                .label(if open || right {
                                    tr("workbench.back_to_document")
                                } else {
                                    tr("workbench.documents")
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if this.sidebar_open || this.shell.right_open {
                                        this.sidebar_open = false;
                                        this.shell.right_open = false;
                                    } else {
                                        this.sidebar_open = true;
                                    }
                                    cx.notify();
                                })),
                        )
                        .when_some(tab_switcher, |this, switcher| this.child(switcher))
                        .when(open || right, |this| {
                            this.child(crate::shared::shell::window_drag_area("narrow-drag"))
                        })
                        .child(self.right_toggle(cx))
                        .children(controls)
                })
                .child(if open {
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(self.render_narrow_sidebar(window, cx))
                        .into_any_element()
                } else if right {
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(self.render_narrow_right_sidebar(window, cx))
                        .into_any_element()
                } else {
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .flex()
                        .child(main)
                        .child(self.render_status(cx))
                        .into_any_element()
                })
                .when(!keyboard_open, |this| {
                    this.child(self.render_mobile_bottom_bar(inset_bottom, cx))
                }),
        )
    }
}

impl<B: Hooks> Workbench<B> {
    /// Compact centered tab switcher shown in the mobile top bar, replacing
    /// the second-row tab bar so documents keep maximum vertical height.
    pub(super) fn render_mobile_tab_switcher(&self, cx: &mut Context<Self>) -> AnyElement {
        let pane_id = self.editing.layout.focused;
        let Some(pane) = self.editing.layout.pane(pane_id) else {
            return div().flex_1().into_any_element();
        };
        let active = pane.active;
        let titles: Vec<String> = if pane.tabs.is_empty() {
            vec![tr("tabs.new_tab").to_string()]
        } else {
            pane.tabs.iter().map(|tab| self.tab_title(tab)).collect()
        };
        let current_title = titles
            .get(active)
            .cloned()
            .unwrap_or_else(|| tr("tabs.new_tab").to_string());
        let this = cx.entity().downgrade();
        let tab_count = pane.tabs.len();
        let label = if tab_count > 1 {
            format!("{current_title} ({tab_count})")
        } else {
            current_title
        };
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .justify_center()
            .child(
                Button::new("mobile-tab-switcher")
                    .ghost()
                    .label(label)
                    .dropdown_caret(true)
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, _, _| {
                        let mut popup = popup;
                        for (index, title) in titles.iter().enumerate() {
                            let this = this.clone();
                            popup = popup.item(
                                PopupMenuItem::new(title.clone())
                                    .checked(index == active)
                                    .on_click(move |_, window, cx| {
                                        this.update(cx, |this, cx| {
                                            this.activate_tab(pane_id, index, window, cx)
                                        })
                                        .ok();
                                    }),
                            );
                        }
                        let this_new = this.clone();
                        popup = popup.separator().item(
                            PopupMenuItem::new(tr("tabs.new_tab")).on_click(
                                move |_, window, cx| {
                                    this_new
                                        .update(cx, |this, cx| {
                                            this.editing.layout.focus(pane_id);
                                            this.new_tab(window, cx);
                                        })
                                        .ok();
                                },
                            ),
                        );
                        if tab_count > 1 {
                            let this_close = this.clone();
                            popup = popup.item(PopupMenuItem::new(tr("tabs.close")).on_click(
                                move |_, window, cx| {
                                    this_close
                                        .update(cx, |this, cx| {
                                            this.close_tab(pane_id, active, window, cx);
                                        })
                                        .ok();
                                },
                            ));
                        }
                        popup
                    }),
            )
            .into_any_element()
    }

    /// Touch-friendly 5-item bottom navigation bar shown in narrow (mobile)
    /// viewports: Files, Search, New document, Commands, and Settings.
    pub(super) fn render_mobile_bottom_bar(
        &self,
        inset_bottom: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let files_active =
            self.sidebar_open && self.shell.left == crate::shared::shell::LeftView::Files;
        let search_active =
            self.sidebar_open && self.shell.left == crate::shared::shell::LeftView::Search;

        type NavClick = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
        let nav_item = |id: &'static str,
                        icon: Icon,
                        label: SharedString,
                        active: bool,
                        on_click: NavClick| {
            let fg = if active {
                theme.primary
            } else {
                theme.muted_foreground
            };
            v_flex()
                .id(id)
                .flex_1()
                .h_full()
                .items_center()
                .justify_center()
                .gap(px(2.))
                .cursor_pointer()
                .text_color(fg)
                .hover(|s| s.bg(theme.sidebar_accent))
                .child(icon.small())
                .child(div().text_size(px(10.)).truncate().child(label))
                .on_click(move |ev, window, cx| on_click(ev, window, cx))
        };

        h_flex()
            .id("mobile-bottom-bar")
            .w_full()
            .h(px(52.) + inset_bottom)
            .pb(inset_bottom)
            .flex_none()
            .bg(theme.sidebar)
            .border_t_1()
            .border_color(theme.sidebar_border)
            .items_center()
            .child(nav_item(
                "mobile-nav-files",
                Icon::new(gpui_kit::assets::IconName::Files),
                tr("shell.files"),
                files_active,
                Box::new(cx.listener(|this, _, _, cx| {
                    if this.sidebar_open && this.shell.left == crate::shared::shell::LeftView::Files
                    {
                        this.sidebar_open = false;
                    } else {
                        this.shell.right_open = false;
                        this.shell.left = crate::shared::shell::LeftView::Files;
                        this.sidebar_open = true;
                    }
                    cx.notify();
                })),
            ))
            .child(nav_item(
                "mobile-nav-search",
                Icon::new(IconName::Search),
                tr("shell.search"),
                search_active,
                Box::new(cx.listener(|this, _, window, cx| {
                    this.shell.right_open = false;
                    this.shell.left = crate::shared::shell::LeftView::Search;
                    this.sidebar_open = true;
                    this.search
                        .update(cx, |search, cx| search.focus(window, cx));
                    cx.notify();
                })),
            ))
            .child(nav_item(
                "mobile-nav-new",
                Icon::new(IconName::Plus),
                tr("workbench.new_document"),
                false,
                Box::new(cx.listener(|this, _, window, cx| {
                    this.sidebar_open = false;
                    this.shell.right_open = false;
                    this.new_document(window, cx);
                })),
            ))
            .child(nav_item(
                "mobile-nav-commands",
                Icon::new(gpui_kit::assets::IconName::SquareTerminal),
                tr("tabs.commands"),
                false,
                Box::new(cx.listener(|this, _, window, cx| {
                    this.run_command(crate::shared::commands::Command::ShowCommands, window, cx);
                })),
            ))
            .child(nav_item(
                "mobile-nav-settings",
                Icon::new(IconName::Settings),
                tr("shell.settings"),
                false,
                Box::new(cx.listener(|this, _, window, cx| {
                    this.open_settings(None, window, cx);
                })),
            ))
            .into_any_element()
    }
}
