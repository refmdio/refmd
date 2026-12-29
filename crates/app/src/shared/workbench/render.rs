//! Rendering and focus wiring for [`Workbench`].

use super::*;

impl<B: Hooks> Focusable for Workbench<B> {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl<B: Hooks> Render for Workbench<B> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.materialize_workspace_layout(window, cx);
        self.prune_expired_scratch(window, cx);
        if self.shell.right_open {
            B::prepare_side_views(self, window, cx);
        }
        // Plugins' own views follow their tabs and the workspace shown, and
        // what plugins opened in answer to the user shows; those that ask
        // are told when the workspace's documents change.
        self.sync_own_views(cx);
        self.sync_status_items(cx);
        self.sync_counts_view(cx);
        self.sync_document_headers(cx);
        self.sync_plugin_previews(cx);
        self.sync_tree_decorations(cx);
        self.sync_client_calls(window, cx);
        self.apply_openings(window, cx);
        self.apply_pending_plugin_attach(window, cx);
        self.apply_pending_plugin_wikilink(window, cx);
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
        self.flush_pending_item_open(window, cx);
        self.apply_pending_position(window, cx);
        self.sync_route(cx);
        if self.lists_loaded {
            self.notice_documents_changed(cx);
        }
        if self.startup_daily_note_pending
            && !self.is_syncing()
            && self.documents_loaded
            && self.features_loaded
        {
            self.startup_daily_note_pending = false;
            if self.features.daily_notes
                && self.features.daily_notes_config.open_on_startup
                && self.pending_route.is_none()
                && self.pending_open.is_none()
                && self.editor.is_none()
            {
                self.open_daily_note(window, cx);
            }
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
            if !self.search.read(cx).value().trim().is_empty() {
                self.update_results(cx);
            }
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
            .key_context("Workbench");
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
        self.sync_share_target(cx);
        let main = v_flex()
            .size_full()
            .min_w_0()
            .child(announcer(cx))
            .child(div().flex_1().min_h_0().child(self.render_main(window, cx)))
            .into_any_element();
        let element = element
            .size_full()
            .when(!narrow, |this| {
                this.pt(inset_top)
                    .pl(inset_left)
                    .pr(inset_right)
                    .when(keyboard_open, |this| this.pb(inset_bottom))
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
            let safe_bottom = if keyboard_open { px(0.) } else { inset_bottom };
            return element.child(self.render_frame(main, safe_bottom, window, cx));
        }
        element.child(self.render_mobile_shell(
            main,
            mobile::MobileShellViewport {
                width: visible.size.width,
                inset_top,
                inset_bottom,
                keyboard_open,
            },
            window,
            cx,
        ))
    }
}
