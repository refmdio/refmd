//! Command execution, keystroke interception, command palette, pickers, and zoom.

use std::rc::Rc;

use gpui_kit::component::command::{Command as Palette, CommandItem, CommandState};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    Chooser, Entry, PANE_STEP, PaletteEntry, Scored, ZOOM_DEFAULT, ZOOM_MAX, ZOOM_MIN,
    ZOOM_SETTING, ZOOM_STEP, apply_zoom, is_modifier, split_of,
};
use crate::i18n::tr;
use crate::shared::commands::{self, Command, Keymap};
use crate::shared::layout::{Axis, Mode};
use crate::shared::model::ItemId;
use crate::shared::quick_open::{
    QuickOpenView, highlighted_detail, highlighted_text, match_count_footer, modal_geometry,
};
use crate::shared::shortcuts::ShortcutsView;
use crate::shared::theme_parts::{Themed as _, chain, dialog_part, dialog_part_then};
use crate::shared::workbench::{Hooks, Workbench};

impl<B: Hooks> Workbench<B> {
    /// Runs a command.
    pub fn run_command(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        if command.needs_document() && self.editing.layout.active_tab().is_none() {
            return;
        }
        match command {
            Command::ShowCommands => self.show_palette(window, cx),
            Command::KeyboardShortcuts => self.show_shortcuts(window, cx),
            Command::GoToDocument => self.go_to_document(window, cx),
            Command::SwitchWorkspace => self.switch_workspace(window, cx),
            Command::NewDocument => self.new_document(window, cx),
            Command::NewFolder => self.new_folder(window, cx),
            Command::NewWorkspace => self.new_workspace(window, cx),
            Command::LinkToDocument => self.link_to_document(0, window, cx),
            Command::SearchDocuments => self.focus_search(window, cx),
            Command::FindInDocument => self.open_find_in_document(false, window, cx),
            Command::ReplaceInDocument => self.open_find_in_document(true, window, cx),
            Command::GoBack => self.go_back(window, cx),
            Command::GoForward => self.go_forward(window, cx),
            Command::NewTab => self.new_tab(window, cx),
            Command::ToggleLeftSidebar => self.toggle_left_sidebar(cx),
            Command::ToggleRightSidebar => self.toggle_right_sidebar(cx),
            Command::EditSource => self.set_mode(Mode::Source, window, cx),
            Command::EditRendered => match self.mode() {
                Some(Mode::Rendered) => self.set_mode(Mode::Source, window, cx),
                _ => self.set_mode(Mode::Rendered, window, cx),
            },
            Command::ShowPreview => self.set_mode(Mode::Preview, window, cx),
            Command::TogglePreview => self.toggle_preview_mode(window, cx),
            Command::ToggleNvimMode => self.toggle_nvim_mode(window, cx),
            Command::ToggleBookmark => self.toggle_bookmark_current(window, cx),
            Command::SaveWorkspaceLayout => self.prompt_save_workspace_preset(window, cx),
            Command::LoadWorkspaceLayout => self.open_workspace_presets_picker(window, cx),
            Command::InsertTemplate => self.open_template_picker(window, cx),
            Command::InsertCurrentDate => self.insert_current_date(window, cx),
            Command::InsertCurrentTime => self.insert_current_time(window, cx),
            Command::OpenDailyNote => self.open_daily_note(window, cx),
            Command::NewTemporaryNote => self.open_temporary_note(window, cx),
            Command::SaveTemporaryNote => self.save_active_or_scratch(window, cx),
            Command::GitSyncNow => crate::shared::git_sync::run_quick_sync(self, window, cx),
            Command::GitConfigure => {
                if self.features.git_sync && !self.is_guest() {
                    self.open_feature_settings("feature:git-sync", window, cx);
                }
            }
            Command::ExtractToNewNote => self.prompt_extract_to_new_note(window, cx),
            Command::MergeWithDocument => self.open_merge_document_picker(window, cx),
            Command::SplitView => self.split_view(window, cx),
            Command::AddComment => self.add_comment(window, cx),
            Command::ToggleComments => self.toggle_comments(window, cx),
            Command::ActivateDecoration => {
                self.activate_decoration_at_caret(window, cx);
            }
            Command::SplitRight => self.split(Axis::Row, window, cx),
            Command::SplitDown => self.split(Axis::Column, window, cx),
            Command::CloseTab => self.close_active_tab(window, cx),
            Command::NextTab => self.cycle_tab(true, window, cx),
            Command::PreviousTab => self.cycle_tab(false, window, cx),
            Command::FocusNextPane => self.cycle_pane(true, window, cx),
            Command::FocusPreviousPane => self.cycle_pane(false, window, cx),
            Command::MoveTabToNextPane => self.move_tab_to_next_pane(window, cx),
            Command::ClosePane => self.close_pane(window, cx),
            Command::ZoomIn => self.zoom(Some(ZOOM_STEP), cx),
            Command::ZoomOut => self.zoom(Some(-ZOOM_STEP), cx),
            Command::ResetZoom => self.zoom(None, cx),
            Command::OpenGraphView => {
                self.open_graph_view(crate::shared::graph::GraphScope::Workspace, window, cx)
            }
            Command::OpenLocalGraphView => {
                self.open_graph_view(crate::shared::graph::GraphScope::Local1Hop, window, cx)
            }
            Command::UseDefaultTheme => {
                crate::shared::appearance::Appearance::use_default_theme(Some(window), cx)
            }
            Command::GrowPane => self.resize_focused_pane(PANE_STEP, window, cx),
            Command::ShrinkPane => self.resize_focused_pane(-PANE_STEP, window, cx),
        }
    }

    /// Opens the in-document Find & Replace bar on the active document tab.
    fn open_find_in_document(
        &mut self,
        replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(rendered) = self.active_tab().and_then(|open| open.rendered.clone()) {
            rendered.update(cx, |rendered, cx| rendered.open_find(replace, window, cx));
        }
    }

    /// Handles a keystroke before key bindings do; returns whether it was
    /// handled.
    pub(super) fn intercept(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let shortcut = commands::canonical(keystroke);
        // A shortcut being recorded takes every keystroke.
        if let Some(view) = self
            .editing
            .shortcuts
            .as_ref()
            .and_then(WeakEntity::upgrade)
            && view.read(cx).is_recording()
        {
            if is_modifier(&keystroke.key) {
                return false;
            }
            view.update(cx, |view, cx| view.record(&shortcut, window, cx));
            return true;
        }
        // Shortcuts act only while focus is in the workbench, not in a
        // dialog.
        if !self.focus.contains_focused(window, cx) {
            return false;
        }
        // When Neovim mode is active and the document editor (Source, Split, or
        // Rendered) is focused, yield standard Vim Ctrl-* / Alt-* keys to Neovim
        // instead of triggering workbench shortcuts such as CloseTab (ctrl-w)
        // or GoToDocument (ctrl-o).
        let nvim_editor_focused = self.nvim.enabled
            && matches!(self.mode(), Some(Mode::Source | Mode::Rendered))
            && self.active_tab().is_some_and(|open| {
                open.rendered
                    .as_ref()
                    .is_some_and(|r| r.read(cx).is_focused(window, cx))
                    || open.editor.read(cx).is_body_focused(window, cx)
            });
        let nvim_claims_ctrl = nvim_editor_focused
            && !keystroke.modifiers.platform
            && (keystroke.modifiers.alt
                || (keystroke.modifiers.control
                    && matches!(
                        keystroke.key.as_str(),
                        "w" | "o"
                            | "i"
                            | "n"
                            | "p"
                            | "r"
                            | "u"
                            | "d"
                            | "f"
                            | "b"
                            | "e"
                            | "y"
                            | "v"
                            | "q"
                            | "a"
                            | "x"
                            | "c"
                            | "g"
                            | "h"
                            | "j"
                            | "k"
                            | "l"
                            | "m"
                            | "t"
                            | "["
                            | "]"
                            | "\\"
                            | "6"
                            | "^"
                    )));
        if !nvim_claims_ctrl && let Some(command) = self.editing.keymap.command_for(&shortcut) {
            self.run_command(command, window, cx);
            return true;
        }
        // Plugin editor.key interceptors in the Markdown editor (docs/plugins.md 6.5).
        if self.mode() == Some(Mode::Source)
            && let Some(open) = self.active_tab()
            && open.view.is_none()
        {
            let editor = open.editor.read(cx);
            let nvim_insert_or_off = !self.nvim.enabled || editor.nvim_is_insert();
            let body_or_source_focused = editor.body().focus_handle(cx).is_focused(window)
                || open
                    .rendered
                    .as_ref()
                    .is_some_and(|r| r.read(cx).is_focused(window, cx));
            if nvim_insert_or_off
                && body_or_source_focused
                && self.dispatch_plugin_editor_key(keystroke, window, cx)
            {
                return true;
            }
        }
        let plain = keystroke.modifiers == Modifiers::default();
        // In narrow (mobile) viewports, Escape dismisses the topmost overlay
        // sheet or slide-over drawer first.
        if plain && keystroke.key == "escape" && self.shell.narrow {
            if self.shell.mobile_sheet != crate::shared::shell::MobileSheet::None {
                self.shell.mobile_sheet = crate::shared::shell::MobileSheet::None;
                cx.notify();
                return true;
            }
            if self.sidebar_open || self.shell.right_open {
                self.sidebar_open = false;
                self.shell.right_open = false;
                cx.notify();
                return true;
            }
        }
        // Escape leaves the document's text, where Tab indents, for the
        // controls before it (WCAG 2.1.2); first it closes suggestions.
        // When Neovim mode is active, Escape belongs to Neovim.
        if plain
            && !self.nvim.enabled
            && keystroke.key == "escape"
            && let Some(open) = self.active_tab()
            && self.mode() == Some(Mode::Source)
        {
            let body = open.editor.read(cx).body().clone();
            let busy = {
                let body = body.read(cx);
                body.is_composing() || body.completion_menu_state().open
            };
            if body.focus_handle(cx).is_focused(window) && !busy {
                window.focus_prev(cx);
                return true;
            }
        }
        let rendered = self
            .active_tab()
            .and_then(|open| open.rendered.clone())
            .filter(|_| {
                matches!(
                    self.mode(),
                    Some(Mode::Rendered | Mode::Source | Mode::Preview)
                )
            });
        if let Some(rendered) = rendered {
            let nvim_enabled = self.nvim.enabled;
            return rendered.update(cx, |rendered, cx| {
                rendered.intercept_keystroke(keystroke, nvim_enabled, nvim_claims_ctrl, window, cx)
            });
        }
        false
    }

    /// Changes the keymap and stores it.
    pub(crate) fn set_keymap(&mut self, keymap: Keymap, cx: &mut Context<Self>) {
        self.editing.keymap = keymap;
        let reply = self
            .backend
            .set_setting(commands::SETTING, self.editing.keymap.to_json());
        crate::shared::backend::settle(self, cx, reply, |_, _, _| {});
        cx.notify();
    }

    /// The commands that can run now, in the palette's order.
    pub(super) fn available_commands(&self) -> Vec<Command> {
        let open = self.editing.layout.active_tab().is_some();
        let guest = self.is_guest();
        Command::ALL
            .into_iter()
            .filter(|command| *command != Command::ShowCommands)
            .filter(|command| open || !command.needs_document())
            .filter(|command| !guest || *command != Command::NewDocument)
            .filter(|command| match command {
                Command::ToggleBookmark => self.features.bookmarks,
                Command::SaveWorkspaceLayout | Command::LoadWorkspaceLayout => {
                    self.features.workspaces
                }
                Command::InsertTemplate
                | Command::InsertCurrentDate
                | Command::InsertCurrentTime => self.features.templates,
                Command::OpenDailyNote => self.features.daily_notes,
                Command::NewTemporaryNote => self.features.temporary_notes && !guest,
                Command::SaveTemporaryNote => {
                    !guest
                        && self
                            .editing
                            .layout
                            .active_tab()
                            .is_some_and(crate::shared::layout::Tab::is_scratch)
                }
                Command::GitSyncNow | Command::GitConfigure => self.features.git_sync && !guest,
                Command::ExtractToNewNote | Command::MergeWithDocument => {
                    self.features.note_composer
                }
                _ => true,
            })
            .collect()
    }

    /// Opens the command palette.
    pub fn show_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let previous = window.focused(cx);
        let state = cx.new(|cx| CommandState::new(window, cx));
        let initial_focus = std::cell::Cell::new(true);
        let this = cx.entity().downgrade();
        // The workbench's commands, then those of the client and plugins
        // (docs/plugins.md, section 5), matched in the active language and any
        // other interface language (e.g. searching "daily" in Japanese or
        // "デイリー" in English).
        let entries: Vec<PaletteEntry<B>> = self
            .available_commands()
            .into_iter()
            .map(|command| PaletteEntry {
                title: SharedString::from(command.title()),
                aliases: command.search_aliases(),
                entry: Entry::Command(command),
            })
            .chain(
                B::palette_commands(self, cx)
                    .into_iter()
                    .map(|cmd| PaletteEntry {
                        title: cmd.title,
                        aliases: cmd.aliases,
                        entry: Entry::Client(cmd.run),
                    }),
            )
            .chain(
                self.plugin_actions(cx)
                    .into_iter()
                    .map(|action| PaletteEntry {
                        title: SharedString::from(action.title()),
                        aliases: Vec::new(),
                        entry: Entry::Plugin(action),
                    }),
            )
            .collect();
        window.open_dialog(
            cx,
            dialog_part_then(
                move |dialog, window, cx| {
                    if initial_focus.replace(false) {
                        state.update(cx, |state, cx| state.focus(window, cx));
                    }
                    let query = state.read(cx).query(cx).to_string();
                    let parsed = refmd_model::fuzzy::Query::parse_case_insensitive(&query);
                    let total_entries = entries.len();
                    let mut scored: Vec<Scored<'_, B>> = entries
                        .iter()
                        .enumerate()
                        .filter_map(|(order, item)| {
                            let mut fields: Vec<(&str, i32)> =
                                Vec::with_capacity(1 + item.aliases.len());
                            fields.push((item.title.as_ref(), 32));
                            for alias in &item.aliases {
                                fields.push((alias.as_ref(), 0));
                            }
                            let matched = parsed.match_fields(&fields)?;
                            let title_positions = matched.field_positions[0].clone();
                            let matched_alias =
                                item.aliases.iter().enumerate().find_map(|(idx, alias)| {
                                    let pos = &matched.field_positions[idx + 1];
                                    (!pos.is_empty()).then(|| (alias.clone(), pos.clone()))
                                });
                            Some((matched.score, title_positions, matched_alias, order, item))
                        })
                        .collect();
                    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.3.cmp(&b.3)));
                    let found_count = scored.len();
                    struct FoundEntry<B: Hooks> {
                        title: SharedString,
                        entry: Entry<B>,
                        positions: Vec<usize>,
                        matched_alias: Option<(SharedString, Vec<usize>)>,
                    }
                    let found: Vec<FoundEntry<B>> = scored
                        .into_iter()
                        .map(|(_, positions, matched_alias, _, item)| FoundEntry {
                            title: item.title.clone(),
                            entry: item.entry.clone(),
                            positions,
                            matched_alias,
                        })
                        .collect();
                    let keymap = this
                        .upgrade()
                        .map(|this| this.read(cx).editing.keymap.clone())
                        .unwrap_or_default();
                    let items =
                        found.iter().map(|item| {
                            let title = item.title.clone();
                            let positions = item.positions.clone();
                            let matched_alias = item.matched_alias.clone();
                            let keystroke = match &item.entry {
                                Entry::Command(command) => keymap
                                    .shortcut(*command)
                                    .and_then(|shortcut| commands::keystroke(&shortcut)),
                                Entry::Plugin(_) | Entry::Client(_) => None,
                            };
                            CommandItem::new().label(title.clone()).child(move |_, cx| {
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .justify_between()
                                    .items_center()
                                    .gap_4()
                                    .child(
                                        h_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .items_center()
                                            .gap_2()
                                            .child(div().min_w_0().truncate().child(
                                                highlighted_text(title.clone(), &positions, cx),
                                            ))
                                            .when_some(
                                                matched_alias.clone(),
                                                |row, (alias, alias_pos)| {
                                                    row.child(div().min_w_0().truncate().child(
                                                        highlighted_detail(alias, &alias_pos, cx),
                                                    ))
                                                },
                                            ),
                                    )
                                    .when_some(keystroke.clone(), |row, keystroke| {
                                        row.child(Kbd::new(keystroke))
                                    })
                            })
                        });
                    let confirm_this = this.clone();
                    let cancel_this = this.clone();
                    let (previous, cancel_previous) = (previous.clone(), previous.clone());
                    let confirmed: Vec<Entry<B>> =
                        found.iter().map(|item| item.entry.clone()).collect();
                    let syntax_hint = tr("quick_open.syntax_hint");
                    let geom = modal_geometry(
                        window,
                        cx.theme().font_size * crate::shared::panes::READABLE,
                        false,
                    );
                    dialog
                        .w(geom.width)
                        .margin_top(geom.margin_top)
                        .close_button(false)
                        .child(
                            Palette::new(&state)
                                .themed(&chain(&["window", "dialog", "command-palette"]), cx)
                                .bordered(false)
                                .bg(cx.theme().transparent)
                                .large()
                                .max_h(geom.list_max_h)
                                .placeholder(tr("tabs.type_command"))
                                .aria_label(tr("tabs.commands"))
                                .filterable(false)
                                .items(items)
                                .footer(move |_, _, cx| {
                                    match_count_footer(
                                        found_count,
                                        total_entries,
                                        Some(syntax_hint.clone()),
                                        cx,
                                    )
                                })
                                .on_query(|_, window, _| window.refresh())
                                .on_confirm(move |path, window, cx| {
                                    let Some(entry) = confirmed.get(path.row).cloned() else {
                                        return;
                                    };
                                    window.close_dialog(cx);
                                    confirm_this
                                        .update(cx, |this, cx| {
                                            this.return_focus(previous.clone(), window, cx);
                                            match entry {
                                                Entry::Command(command) => {
                                                    this.run_command(command, window, cx)
                                                }
                                                Entry::Plugin(action) => {
                                                    this.run_plugin_action(action, window, cx)
                                                }
                                                Entry::Client(run) => run(this, window, cx),
                                            }
                                        })
                                        .ok();
                                })
                                .on_cancel(move |window, cx| {
                                    window.close_dialog(cx);
                                    cancel_this
                                        .update(cx, |this, cx| {
                                            this.return_focus(cancel_previous.clone(), window, cx)
                                        })
                                        .ok();
                                }),
                        )
                },
                // Keep `Dialog` free of `.overflow_hidden()`: combining
                // `rounded` + `overflow_hidden` creates a `rounded_clip`
                // Rgba32Float mask layer that discards children on iPad Safari.
                |dialog, _, _| dialog.p_0(),
            ),
        );
    }

    /// Opens a list to choose from by typing: the workspaces, or the
    /// documents and folders of the selected workspace. The sidebar's tree
    /// takes only the pointer, so this is how the keyboard reaches it.
    pub(crate) fn show_picker(
        &mut self,
        title: SharedString,
        placeholder: SharedString,
        entries: Vec<(SharedString, SharedString, ItemId)>,
        choose: Chooser<Self>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_choice_picker(title, placeholder, entries, choose, window, cx);
    }

    #[allow(clippy::type_complexity)]
    pub(crate) fn show_choice_picker<V: Clone + 'static>(
        &mut self,
        title: SharedString,
        placeholder: SharedString,
        entries: Vec<(SharedString, SharedString, V)>,
        choose: Rc<dyn Fn(&mut Self, V, &mut Window, &mut Context<Self>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = window.focused(cx);
        let state = cx.new(|cx| CommandState::new(window, cx));
        let initial_focus = std::cell::Cell::new(true);
        let this = cx.entity().downgrade();
        window.open_dialog(
            cx,
            dialog_part_then(
                move |dialog, window, cx| {
                    if initial_focus.replace(false) {
                        state.update(cx, |state, cx| state.focus(window, cx));
                    }
                    let query = state.read(cx).query(cx).to_string();
                    let parsed = refmd_model::fuzzy::Query::parse_case_insensitive(&query);
                    let total_entries = entries.len();
                    let mut found: Vec<(
                        i32,
                        Vec<usize>,
                        Vec<usize>,
                        usize,
                        &(SharedString, SharedString, V),
                    )> = entries
                        .iter()
                        .enumerate()
                        .filter_map(|(order, entry)| {
                            parsed
                                .match_fields(&[(entry.0.as_ref(), 24), (entry.1.as_ref(), 0)])
                                .map(|m| {
                                    (
                                        m.score,
                                        m.field_positions[0].clone(),
                                        m.field_positions[1].clone(),
                                        order,
                                        entry,
                                    )
                                })
                        })
                        .collect();
                    found.sort_by(|a, b| b.0.cmp(&a.0).then(a.3.cmp(&b.3)));
                    let found_count = found.len();
                    let chosen: Vec<V> = found
                        .iter()
                        .map(|(_, _, _, _, entry)| entry.2.clone())
                        .collect();
                    let items =
                        found
                            .iter()
                            .map(|(_, name_pos, detail_pos, _, (name, detail, _))| {
                                let (name, detail) = (name.clone(), detail.clone());
                                let (name_pos, detail_pos) = (name_pos.clone(), detail_pos.clone());
                                CommandItem::new().label(name.clone()).child(move |_, cx| {
                                    h_flex()
                                        .w_full()
                                        .justify_between()
                                        .gap_4()
                                        .child(highlighted_text(name.clone(), &name_pos, cx))
                                        .when(!detail.is_empty(), |row| {
                                            row.child(highlighted_detail(
                                                detail.clone(),
                                                &detail_pos,
                                                cx,
                                            ))
                                        })
                                })
                            });
                    let (choose, this, cancel_this) = (choose.clone(), this.clone(), this.clone());
                    let (previous, cancel_previous) = (previous.clone(), previous.clone());
                    let syntax_hint = tr("quick_open.syntax_hint");
                    let geom = modal_geometry(
                        window,
                        cx.theme().font_size * crate::shared::panes::READABLE,
                        false,
                    );
                    dialog
                        .w(geom.width)
                        .margin_top(geom.margin_top)
                        .close_button(false)
                        .child(
                            Palette::new(&state)
                                .themed(&chain(&["window", "dialog", "command-palette"]), cx)
                                .bordered(false)
                                .bg(cx.theme().transparent)
                                .large()
                                .max_h(geom.list_max_h)
                                .placeholder(placeholder.clone())
                                .aria_label(title.clone())
                                .filterable(false)
                                .items(items)
                                .footer(move |_, _, cx| {
                                    match_count_footer(
                                        found_count,
                                        total_entries,
                                        Some(syntax_hint.clone()),
                                        cx,
                                    )
                                })
                                .on_query(|_, window, _| window.refresh())
                                .on_confirm(move |path, window, cx| {
                                    let Some(item) = chosen.get(path.row).cloned() else {
                                        return;
                                    };
                                    window.close_dialog(cx);
                                    let choose = choose.clone();
                                    this.update(cx, |this, cx| {
                                        this.return_focus(previous.clone(), window, cx);
                                        choose(this, item, window, cx)
                                    })
                                    .ok();
                                })
                                .on_cancel(move |window, cx| {
                                    window.close_dialog(cx);
                                    cancel_this
                                        .update(cx, |this, cx| {
                                            this.return_focus(cancel_previous.clone(), window, cx)
                                        })
                                        .ok();
                                }),
                        )
                },
                // Keep `Dialog` free of `.overflow_hidden()`: combining
                // `rounded` + `overflow_hidden` creates a `rounded_clip`
                // Rgba32Float mask layer that discards children on iPad Safari.
                |dialog, _, _| dialog.p_0(),
            ),
        );
    }

    /// Makes text and controls larger or smaller by `step` pixels of the
    /// base text size, or back to 16 pixels, up to twice that size (WCAG
    /// 1.4.4), and keeps the choice on this device.
    pub fn zoom(&mut self, step: Option<f32>, cx: &mut Context<Self>) {
        let size = match step {
            Some(step) => (f32::from(cx.theme().font_size) + step).clamp(ZOOM_MIN, ZOOM_MAX),
            None => ZOOM_DEFAULT,
        };
        apply_zoom(size, cx);
        let reply = self.backend.set_setting(ZOOM_SETTING, size.to_string());
        cx.spawn(async move |_, _| {
            let _ = reply.await;
        })
        .detach();
        cx.refresh_windows();
    }

    /// Makes the focused pane larger or smaller by `step`, along the split
    /// that holds it, as dragging its divider does (WCAG 2.1.1).
    pub(super) fn resize_focused_pane(
        &mut self,
        step: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focused = self.editing.layout.focused;
        let Some((key, index)) = split_of(&self.editing.layout.root, focused, 0) else {
            return;
        };
        let Some(state) = self.editing.splits.borrow().get(&key).cloned() else {
            return;
        };
        state.update(cx, |state, cx| {
            if let Some(size) = state.sizes().get(index).copied() {
                state.resize_panel(index, (size + px(step)).max(px(120.)), window, cx);
            }
        });
        cx.notify();
    }

    /// Gives focus back to what had it before a dialog opened, or to the
    /// workbench, so that the keyboard goes on from there (WCAG 2.4.3).
    pub(crate) fn return_focus(
        &mut self,
        previous: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match previous {
            Some(previous) => window.focus(&previous, cx),
            None => self.land_focus(window, cx),
        }
    }

    /// Opens the `fzf --preview`-style document finder for the active workspace
    /// (plus engine body/`#tag` search across workspaces).
    pub fn go_to_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let previous = window.focused(cx);
        let workbench_entity = cx.entity().downgrade();
        let view = cx.new(|cx| QuickOpenView::new(self, workbench_entity, previous, window, cx));
        let initial_focus = std::cell::Cell::new(true);
        window.open_dialog(
            cx,
            dialog_part_then(
                move |dialog, window, cx| {
                    if initial_focus.replace(false) {
                        view.update(cx, |view, cx| view.focus(window, cx));
                    }
                    let geom = modal_geometry(window, px(880.), true);
                    dialog
                        .w(geom.width)
                        .margin_top(geom.margin_top)
                        .close_button(false)
                        .child(view.clone())
                },
                // Keep `Dialog` free of `.overflow_hidden()`: combining
                // `rounded` + `overflow_hidden` creates a `rounded_clip`
                // Rgba32Float mask layer that discards children on iPad Safari.
                |dialog, _, _| dialog.p_0(),
            ),
        );
    }

    /// Selects a workspace by typing part of its name.
    pub fn switch_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self
            .workspaces
            .iter()
            .map(|workspace| {
                (
                    crate::shared::workbench::workspace_display_name(workspace, &self.workspaces),
                    SharedString::default(),
                    workspace.workspace,
                )
            })
            .collect();
        self.show_picker(
            tr("command.switch_workspace"),
            tr("tabs.type_workspace"),
            entries,
            Rc::new(|this, workspace, window, cx| this.select_workspace_in(workspace, window, cx)),
            window,
            cx,
        );
    }

    /// Opens the keyboard shortcut settings.
    pub fn show_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let keymap = self.editing.keymap.clone();
        let view = cx.new(|cx| ShortcutsView::new(this, keymap, cx));
        self.editing.shortcuts = Some(view.downgrade());
        window.open_dialog(
            cx,
            dialog_part(move |dialog, window, _| {
                dialog
                    .title(tr("command.keyboard_shortcuts"))
                    .w(crate::shared::settings_view::clamp_dialog_width(
                        px(560.),
                        window,
                    ))
                    .child(view.clone())
            }),
        );
    }
}
