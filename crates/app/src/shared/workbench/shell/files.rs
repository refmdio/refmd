//! File tree, drag-and-drop moves, inline renaming, search panel, and workspace switcher.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{HEADER, SortOrder, ribbon_shown};
use crate::i18n::{tr, tr_with};
use crate::shared::model::ItemId;
use crate::shared::sidebar_tree::KeyboardTree;
use crate::shared::text::display_title;
use crate::shared::theme_parts::{Themed as _, chain};
use crate::shared::workbench::{Hooks, Workbench, workspace_display_name};
use gpui_kit::assets::IconName as Lucide;

impl<B: Hooks> Workbench<B> {
    /// The files of the selected workspace, with the commands for them.
    pub(super) fn render_files(&self, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let editable = !self.is_guest()
            && self
                .workspace
                .is_some_and(|workspace| self.can_edit_in(workspace));
        let narrow = self.shell.narrow;
        let action = |id: &'static str, icon: Icon, label: SharedString| {
            let btn = Button::new(id)
                .ghost()
                .tooltip(label.clone())
                .accessibility_label(label);
            if narrow {
                btn.rounded_full()
                    .w(px(44.))
                    .h(px(44.))
                    .p_0()
                    .child(icon.with_size(px(22.)))
            } else {
                btn.small().icon(icon)
            }
        };
        let sort = {
            let this = this.clone();
            action(
                "sort-files",
                Icon::new(Lucide::ArrowUpDown),
                tr("shell.sort"),
            )
            .dropdown_menu(move |popup, _, cx| {
                let current = this
                    .upgrade()
                    .map(|workbench| workbench.read(cx).shell.sort)
                    .unwrap_or_default();
                let choice = |order: SortOrder, label: SharedString| {
                    let this = this.clone();
                    PopupMenuItem::new(label)
                        .checked(current == order)
                        .on_click(move |_, _, cx| {
                            this.update(cx, |this, cx| {
                                this.shell.sort = order;
                                cx.notify();
                            })
                            .ok();
                        })
                };
                popup
                    .item(choice(SortOrder::NameAscending, tr("shell.sort_ascending")))
                    .item(choice(
                        SortOrder::NameDescending,
                        tr("shell.sort_descending"),
                    ))
            })
        };
        let any_open = !self.document_tree.read(cx).open.is_empty();
        let folders: Vec<ItemId> = self
            .documents
            .iter()
            .filter(|document| document.is_folder())
            .map(|document| document.resource)
            .collect();
        let tree_state = self.document_tree.clone();
        let fold = action(
            "fold-files",
            Icon::new(if any_open {
                Lucide::ChevronsDownUp
            } else {
                Lucide::ChevronsUpDown
            }),
            if any_open {
                tr("shell.collapse_all")
            } else {
                tr("shell.expand_all")
            },
        )
        .on_click(move |_, _, cx| {
            tree_state.update(cx, |state, cx| {
                if state.open.is_empty() {
                    state.open.extend(folders.iter().copied());
                } else {
                    state.open.clear();
                }
                cx.notify();
            });
        });
        let actions = h_flex()
            .id("file-actions")
            .when(narrow, |this| {
                this.h(px(52.))
                    .px_3()
                    .gap_3()
                    .justify_around()
                    .border_t_1()
                    .border_color(cx.theme().sidebar_border)
            })
            .when(!narrow, |this| {
                this.h(rems(HEADER)).p_2().gap_1().justify_center()
            })
            .flex_none()
            .items_center()
            .when(editable, |this| {
                this.child(
                    action(
                        "new-document",
                        Icon::new(Lucide::FilePlus),
                        tr("workbench.new_document"),
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.new_document(window, cx))),
                )
                .child(
                    action(
                        "new-folder",
                        Icon::new(Lucide::FolderPlus),
                        tr("workbench.new_folder"),
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.new_folder(window, cx))),
                )
            })
            .child(sort)
            .child(fold);
        let selected = self
            .editor
            .as_ref()
            .map(|editor| editor.read(cx).resource());
        let rows = self.cached_tree_rows(selected);
        let body = if self.workspace.is_none() {
            div()
                .p_4()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(tr("shell.no_workspace"))
                .into_any_element()
        } else {
            let open = this.clone();
            let menu = this.clone();
            let editable_tree = !self.is_guest()
                && self
                    .workspace
                    .is_some_and(|workspace| self.can_edit_in(workspace));
            KeyboardTree::new(
                "documents-tree",
                tr("workbench.documents"),
                &self.document_tree,
                rows,
                chain(&["window", "sidebar", "tree"]),
                move |resource, window, cx| {
                    open.update(cx, |this, cx| {
                        this.open_item_from_tree(resource, window, cx)
                    })
                    .ok();
                },
            )
            .touch(narrow)
            .when(editable_tree, |tree| {
                let (moving, importing) = (cx.entity().downgrade(), cx.entity().downgrade());
                tree.on_move(move |resource, into, window, cx| {
                    moving
                        .update(cx, |this, cx| this.move_by_drag(resource, into, window, cx))
                        .ok();
                })
                .on_import(move |paths, into, window, cx| {
                    importing
                        .update(cx, |this, cx| {
                            B::import_dropped(this, into, paths, window, cx)
                        })
                        .ok();
                })
            })
            .renaming(
                self.shell
                    .renaming
                    .as_ref()
                    .map(|(resource, input, _)| (*resource, input.clone())),
                {
                    let this = cx.entity().downgrade();
                    move |_, window, cx| {
                        this.update(cx, |this, cx| this.finish_rename(false, window, cx))
                            .ok();
                    }
                },
            )
            .row_menu(move |resource, popup, window, cx| {
                Workbench::<B>::tree_menu(&menu, resource, popup, window, cx)
            })
            .into_any_element()
        };
        // Below the rows, a secondary click creates at the workspace's top:
        // a document, a folder, or a document of a plugin's type.
        let types = if editable {
            self.document_types()
        } else {
            Vec::new()
        };
        let this = cx.entity().downgrade();
        let area = div()
            .id("files-empty-area")
            .test_support()
            .flex_1()
            .min_h(rems(3.));
        let empty_area: AnyElement = if !editable {
            area.into_any_element()
        } else {
            area.context_menu(move |popup, _, _| {
                let (document, folder) = (this.clone(), this.clone());
                let mut popup = popup
                    .item(
                        PopupMenuItem::new(tr("workbench.new_document"))
                            .icon(Icon::new(Lucide::FilePlus))
                            .on_click(move |_, window, cx| {
                                document
                                    .update(cx, |this, cx| {
                                        this.folder = None;
                                        this.new_document(window, cx)
                                    })
                                    .ok();
                            }),
                    )
                    .item(
                        PopupMenuItem::new(tr("workbench.new_folder"))
                            .icon(Icon::new(Lucide::FolderPlus))
                            .on_click(move |_, window, cx| {
                                folder
                                    .update(cx, |this, cx| {
                                        this.folder = None;
                                        this.new_folder(window, cx)
                                    })
                                    .ok();
                            }),
                    );
                for kind in &types {
                    let (this, kind) = (this.clone(), kind.clone());
                    let label = tr_with("plugins.new_typed", &[("type", &kind.name)]);
                    popup = popup.item(PopupMenuItem::new(label).icon(kind.icon.icon()).on_click(
                        move |_, window, cx| {
                            let kind = kind.clone();
                            this.update(cx, |this, cx| {
                                this.folder = None;
                                this.new_typed_document(kind, window, cx)
                            })
                            .ok();
                        },
                    ));
                }
                popup
            })
            .into_any_element()
        };
        let scroll_list = v_flex()
            .id("files")
            .flex_1()
            .min_h_0()
            // The rows' fills on the spine of the header's and the
            // footer's buttons.
            .when(narrow, |this| this.px_3().pt_2().pb_2())
            .when(!narrow, |this| this.px_2().pb_2())
            .overflow_hidden()
            .child(div().w_full().flex_shrink(1.).min_h_0().child(body))
            .child(empty_area);
        if narrow {
            v_flex()
                .size_full()
                .child(scroll_list)
                .child(actions)
                .into_any_element()
        } else {
            v_flex()
                .size_full()
                .child(actions)
                .child(scroll_list)
                .into_any_element()
        }
    }

    /// Opens a row of the tree: a document in the active tab, or a folder
    /// open or closed, made the place for new documents.
    pub(crate) fn open_item_from_tree(
        &mut self,
        resource: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let folder = self
            .documents
            .iter()
            .any(|document| document.resource == resource && document.is_folder());
        if folder {
            self.document_tree.update(cx, |state, cx| {
                if !state.open.remove(&resource) {
                    state.open.insert(resource);
                }
                cx.notify();
            });
            self.open_document(resource, window, cx);
        } else {
            self.open_in_new_tab(resource, window, cx);
        }
    }

    /// The menu of a row of the tree.
    pub(super) fn tree_menu(
        this: &WeakEntity<Self>,
        resource: ItemId,
        popup: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let Some(workbench) = this.upgrade() else {
            return popup;
        };
        let (folder, editable, types, commands) = {
            let workbench = workbench.read(cx);
            let types = workbench.document_types();
            let commands = workbench.plugin_commands();
            let folder = workbench
                .documents
                .iter()
                .any(|document| document.resource == resource && document.is_folder());
            let editable = !workbench.is_guest()
                && workbench
                    .workspace
                    .is_some_and(|workspace| workbench.can_edit_in(workspace));
            (folder, editable, types, commands)
        };
        let run =
            |label: SharedString,
             icon: Option<Icon>,
             action: fn(&mut Self, ItemId, &mut Window, &mut Context<Self>)| {
                let this = this.clone();
                let item = PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    this.update(cx, |this, cx| action(this, resource, window, cx))
                        .ok();
                });
                match icon {
                    Some(icon) => item.icon(icon),
                    None => item,
                }
            };
        // Opening or creating, then moving, then renaming and deleting, as
        // a file explorer's menu has them.
        let mut popup = popup;
        if folder {
            if editable {
                popup = popup
                    .item(run(
                        tr("workbench.new_document"),
                        Some(Icon::new(Lucide::FilePlus)),
                        |this, folder, window, cx| {
                            this.folder = Some(folder);
                            this.new_document(window, cx)
                        },
                    ))
                    .item(run(
                        tr("workbench.new_folder"),
                        Some(Icon::new(Lucide::FolderPlus)),
                        |this, folder, window, cx| {
                            this.folder = Some(folder);
                            this.new_folder(window, cx)
                        },
                    ));
                // And a document of each plugin's type, as a journal.
                for kind in types {
                    let this = this.clone();
                    let label = tr_with("plugins.new_typed", &[("type", &kind.name)]);
                    let icon = kind.icon.icon();
                    popup = popup.item(PopupMenuItem::new(label).icon(icon).on_click(
                        move |_, window, cx| {
                            let kind = kind.clone();
                            this.update(cx, |this, cx| {
                                this.folder = Some(resource);
                                this.new_typed_document(kind, window, cx)
                            })
                            .ok();
                        },
                    ));
                }
                popup = popup.separator();
            }
            popup = popup.item(run(
                tr("shell.folder_details"),
                Some(Icon::new(Lucide::Info)),
                |this, folder, window, cx| this.open_document(folder, window, cx),
            ));
        } else {
            popup = popup
                .item(run(
                    tr("shell.open_in_new_tab"),
                    Some(Icon::new(Lucide::FilePlus)),
                    |this, resource, window, cx| this.open_in_new_tab(resource, window, cx),
                ))
                .item(run(
                    tr("shell.open_to_the_right"),
                    Some(Icon::new(Lucide::Columns2)),
                    |this, resource, window, cx| this.open_to_the_right(resource, window, cx),
                ));
        }
        // Plugins' commands for the row's document or folder.
        let menu = if folder { "folder" } else { "file" };
        let offered: Vec<_> = commands
            .into_iter()
            .filter(|command| command.in_menu(menu))
            .collect();
        if !offered.is_empty() {
            popup = popup.separator();
            for command in offered {
                let this = this.clone();
                let target = if folder {
                    crate::shared::plugins::ui::CommandTarget::Folder(resource)
                } else {
                    crate::shared::plugins::ui::CommandTarget::Document(resource)
                };
                popup = popup.item(
                    PopupMenuItem::new(command.title.clone())
                        .icon(command.icon.icon())
                        .on_click(move |_, window, cx| {
                            this.update(cx, |this, cx| {
                                this.run_plugin_command_on(
                                    &command.plugin,
                                    &command.id,
                                    target.clone(),
                                    window,
                                    cx,
                                )
                            })
                            .ok();
                        }),
                );
            }
        }
        if editable {
            popup = popup
                .separator()
                .item(run(
                    tr("tree.move_menu"),
                    Some(Icon::new(Lucide::FolderInput)),
                    |this, resource, window, cx| {
                        crate::shared::moving::choose_move(this, resource, window, cx)
                    },
                ))
                .separator()
                .item(run(
                    tr("tree.rename_menu"),
                    Some(Icon::new(Lucide::Pencil)),
                    |this, resource, window, cx| this.start_rename(resource, window, cx),
                ))
                .item(
                    run(
                        tr("tree.move_to_trash"),
                        Some(Icon::new(Lucide::Trash)),
                        |this, resource, window, cx| {
                            crate::shared::moving::trash(this, resource, window, cx)
                        },
                    )
                    .danger(),
                );
        }
        let _ = window;
        popup
    }

    /// Moves a document or folder dropped in the tree into a folder, or to
    /// the top level with `into` none; not into itself or what is beneath
    /// it, nor where it is already.
    pub fn move_by_drag(
        &mut self,
        resource: ItemId,
        into: Option<ItemId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self
            .documents
            .iter()
            .find(|document| document.resource == resource)
            .map(|document| document.parent);
        let allowed = crate::shared::moving::choices(self, resource)
            .iter()
            .any(|(parent, _)| *parent == into);
        if current.is_some_and(|parent| parent != into) && allowed {
            crate::shared::moving::move_target(self, resource, into, window, cx);
        }
    }

    /// Starts renaming a document or folder in place, in the tree, with its
    /// title selected. Enter or leaving the field keeps the new name, and
    /// Escape the old one.
    pub fn start_rename(&mut self, resource: ItemId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(title) = self
            .documents
            .iter()
            .find(|document| document.resource == resource)
            .map(|document| document.title.clone())
        else {
            return;
        };
        let input = cx.new(|cx| InputState::new(window, cx).default_value(title));
        let subscription = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.finish_rename(true, window, cx);
            }
        });
        input.update(cx, |input, cx| {
            input.select_all(window, cx);
            input.focus(window, cx);
        });
        self.shell.renaming = Some((resource, input, subscription));
        cx.notify();
    }

    /// Ends renaming in the tree: keeps the new name with `keep`, unless it
    /// is empty or unchanged, and gives the tree focus again.
    pub fn finish_rename(&mut self, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((resource, input, _)) = self.shell.renaming.take() else {
            return;
        };
        let title = input.read(cx).value().trim().to_owned();
        let current = self
            .documents
            .iter()
            .find(|document| document.resource == resource)
            .map(|document| document.title.clone());
        let focus = self.document_tree.read(cx).focus.clone();
        window.focus(&focus, cx);
        cx.notify();
        let (Some(workspace), true) = (
            self.workspace,
            keep && !title.is_empty() && current.as_deref() != Some(title.as_str()),
        ) else {
            return;
        };
        let reply = self.backend.rename(workspace, resource, title);
        crate::shared::backend::settle_in(
            self,
            window,
            cx,
            reply,
            move |this, result, window, cx| {
                match result {
                    Ok(()) => {
                        // The tabs and the open editors show the new title.
                        let editors: Vec<_> = this
                            .editing
                            .open
                            .iter()
                            .filter(|(key, _)| (key.1, key.2) == (workspace, resource))
                            .map(|(_, open)| open.editor.clone())
                            .collect();
                        for editor in editors {
                            editor.update(cx, |editor, cx| editor.refresh(window, cx));
                        }
                        this.refresh_lists(cx);
                    }
                    Err(error) => crate::shared::workbench::notify(window, error, cx),
                }
            },
        );
    }

    /// Opens a document in a new tab of the focused pane.
    pub fn open_in_new_tab(
        &mut self,
        resource: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editing.new_tab = true;
        self.open_document(resource, window, cx);
        self.editing.new_tab = false;
    }

    /// Opens a document in a new pane to the right of the focused one.
    pub fn open_to_the_right(
        &mut self,
        resource: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editing.layout.active_tab().is_some() {
            self.split(crate::shared::layout::Axis::Row, window, cx);
        }
        self.open_document(resource, window, cx);
    }

    fn search_results_fingerprint(&self) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.results_gen.hash(&mut hasher);
        self.results.len().hash(&mut hasher);
        for (hit, ws) in &self.results {
            (
                hit.workspace,
                hit.resource,
                hit.line,
                &hit.title,
                hit.snippet.as_deref(),
                ws.as_ref(),
            )
                .hash(&mut hasher);
        }
        hasher.finish()
    }

    /// Memoizes precomputed search row display data (display title, fuzzy match
    /// highlight indices, formatted line/snippet subtitle, and aria label) and
    /// synchronizes [`Shell::search_list`] when results, query, language, or density change.
    pub(crate) fn ensure_search_rows(
        &self,
        query: &SharedString,
        narrow: bool,
    ) -> std::rc::Rc<[super::SearchRow]> {
        let fp = self.search_results_fingerprint();
        let language = crate::i18n::current();
        let row_height_hint = if narrow { px(52.) } else { px(42.) };
        {
            let mut cache = self.shell.search_rows_cache.borrow_mut();
            if let Some(cached) = cache.as_mut()
                && cached.results_fingerprint == fp
                && cached.language == language
                && super::same_shared_str(&cached.query, query)
            {
                if cached.narrow != narrow
                    || self.shell.search_list.item_count() != cached.rows.len()
                {
                    cached.narrow = narrow;
                    self.shell
                        .search_list
                        .reset_with_uniform_height(cached.rows.len(), row_height_hint);
                }
                return std::rc::Rc::clone(&cached.rows);
            }
        }
        let non_tag_query: Vec<&str> = query
            .split_whitespace()
            .filter(|t| !t.starts_with('#') && !t.starts_with("!#"))
            .collect();
        let parsed = refmd_model::fuzzy::Query::parse_case_insensitive(&non_tag_query.join(" "));
        let rows: std::rc::Rc<[super::SearchRow]> = self
            .results
            .iter()
            .map(|(hit, workspace)| {
                let title_str = display_title(&hit.title);
                let match_positions = parsed
                    .match_text(&title_str)
                    .map(|m| m.positions)
                    .unwrap_or_default();
                let snippet_label = hit.snippet.as_ref().map(|snip| match hit.line {
                    Some(line) => SharedString::from(format!("L{line}: {snip}")),
                    None => SharedString::from(snip.clone()),
                });
                let aria_label: SharedString = format!("{title_str}, {workspace}").into();
                super::SearchRow {
                    hit: hit.clone(),
                    title: SharedString::from(title_str),
                    match_positions,
                    workspace: workspace.clone(),
                    snippet_label,
                    aria_label,
                }
            })
            .collect::<Vec<_>>()
            .into();
        self.shell
            .search_list
            .reset_with_uniform_height(rows.len(), row_height_hint);
        *self.shell.search_rows_cache.borrow_mut() = Some(super::SearchRowsCache {
            results_fingerprint: fp,
            query: query.clone(),
            narrow,
            language,
            rows: std::rc::Rc::clone(&rows),
        });
        rows
    }

    /// Search across the workspace's documents, with its results.
    pub(super) fn render_search(&self, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let query = self.search.read(cx).value();
        let narrow = self.shell.narrow;
        let rows = self.ensure_search_rows(&query, narrow);
        let count = rows.len();
        let search_input = if narrow {
            Input::new(&self.search)
                .id("search")
                .large()
                .cleanable(true)
                .prefix(Icon::new(IconName::Search).with_size(px(18.)))
                .aria_label(tr("workbench.search"))
        } else {
            Input::new(&self.search)
                .id("search")
                .small()
                .cleanable(true)
                .prefix(Icon::new(IconName::Search).small())
                .aria_label(tr("workbench.search"))
        };
        v_flex()
            .size_full()
            .child(
                div()
                    .when(narrow, |this| this.px_3().py_2())
                    .when(!narrow, |this| this.p_2())
                    .child(search_input),
            )
            .child(
                v_flex()
                    .id("search-results")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(narrow, |this| this.px_3().gap_1())
                    .when(!narrow, |this| this.px_2().gap_0p5())
                    .overflow_hidden()
                    .when(!query.trim().is_empty(), |results| {
                        results.child(
                            div()
                                .flex_none()
                                .px_2()
                                .py_1()
                                .when(narrow, |this| this.text_sm())
                                .when(!narrow, |this| this.text_xs())
                                .text_color(cx.theme().muted_foreground)
                                .child(match count {
                                    0 => tr("workbench.no_matches").to_string(),
                                    n => crate::i18n::count("count.documents", n),
                                }),
                        )
                    })
                    .when(self.unindexed > 0, |results| {
                        let text = crate::i18n::count("search.indexing", self.unindexed as usize);
                        results.child(
                            div()
                                .id("search-indexing")
                                .flex_none()
                                .role(Role::Status)
                                .aria_label(SharedString::from(text.clone()))
                                .test_support()
                                .px_2()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(text),
                        )
                    })
                    .when(!rows.is_empty(), |results| {
                        let list_state = self.shell.search_list.clone();
                        results.child(
                            div().flex_1().min_h_0().w_full().child(
                                list(list_state, move |index, _window, cx| {
                                    let Some(row) = rows.get(index) else {
                                        return div().into_any_element();
                                    };
                                    let hit = row.hit.clone();
                                    let this = this.clone();
                                    let muted = cx.theme().muted_foreground;
                                    div()
                                        .w_full()
                                        .pb(if narrow { px(4.) } else { px(2.) })
                                        .child(
                                            Button::new(("search-result", index))
                                                .ghost()
                                                .w_full()
                                                .h_auto()
                                                .py_1()
                                                .accessibility_label(row.aria_label.clone())
                                                .child(
                                                    v_flex()
                                                        .w_full()
                                                        .min_w_0()
                                                        .gap(px(2.))
                                                        .child(
                                                            h_flex()
                                                                .w_full()
                                                                .min_w_0()
                                                                .gap_2()
                                                                .items_center()
                                                                .child(
                                                                    div()
                                                                        .flex_1()
                                                                        .min_w_0()
                                                                        .truncate()
                                                                        .child(
                                                                            crate::shared::quick_open::highlighted_text(
                                                                                row.title.clone(),
                                                                                &row.match_positions,
                                                                                cx,
                                                                            ),
                                                                        ),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .flex_none()
                                                                        .text_xs()
                                                                        .text_color(muted)
                                                                        .child(row.workspace.clone()),
                                                                ),
                                                        )
                                                        .when_some(
                                                            row.snippet_label.clone(),
                                                            |col, snip| {
                                                                col.child(
                                                                    div()
                                                                        .w_full()
                                                                        .min_w_0()
                                                                        .truncate()
                                                                        .text_xs()
                                                                        .text_color(muted)
                                                                        .child(snip),
                                                                )
                                                            },
                                                        ),
                                                )
                                                .when(narrow, |btn| {
                                                    btn.min_h(px(44.)).text_size(px(15.))
                                                })
                                                .on_click(move |_, window, cx| {
                                                    this.update(cx, |this, cx| {
                                                        this.open_hit(&hit, window, cx)
                                                    })
                                                    .ok();
                                                }),
                                        )
                                        .into_any_element()
                                })
                                .size_full(),
                            ),
                        )
                    }),
            )
            .into_any_element()
    }

    /// Top header of the mobile left slide-over drawer:
    /// large workspace switcher + file/folder counts on the left,
    /// touch-sized settings and close buttons on the right.
    pub(super) fn render_mobile_workspace_header(
        &self,
        inset_top: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let this = cx.entity().downgrade();
        let syncing_workspaces = self.is_syncing_workspaces();
        let name = self
            .workspace
            .and_then(|workspace| {
                self.workspaces
                    .iter()
                    .find(|item| item.workspace == workspace)
                    .map(|item| workspace_display_name(item, &self.workspaces))
            })
            .unwrap_or_else(|| {
                if syncing_workspaces {
                    tr("status.syncing")
                } else {
                    tr("shell.choose_workspace")
                }
            });
        let files = self.documents.iter().filter(|doc| !doc.is_folder()).count();
        let folders = self.documents.iter().filter(|doc| doc.is_folder()).count();
        let counts_text = format!(
            "{}, {}",
            crate::i18n::count("count.files", files),
            crate::i18n::count("count.folders", folders),
        );

        let pending_invites = self.pending_invitations_count();
        let title_control: AnyElement = if self.is_guest() {
            h_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .items_center()
                .text_size(px(18.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .child(Icon::new(Lucide::Link2).with_size(px(18.)))
                .child(div().truncate().child(name))
                .into_any_element()
        } else {
            Button::new("workspace-menu")
                .ghost()
                .h(px(34.))
                .px_1()
                .rounded_md()
                .child(
                    h_flex()
                        .min_w_0()
                        .gap_1p5()
                        .items_center()
                        .when(syncing_workspaces, |row| {
                            row.child(
                                gpui_kit::component::spinner::Spinner::new()
                                    .xsmall()
                                    .color(theme.muted_foreground),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(18.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .truncate()
                                .child(name.clone()),
                        )
                        .when(pending_invites > 0, |row| {
                            row.child(
                                div()
                                    .id("workspace-menu-invite-badge")
                                    .flex_none()
                                    .px_1p5()
                                    .rounded_full()
                                    .bg(theme.primary)
                                    .text_color(theme.primary_foreground)
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(pending_invites.to_string()),
                            )
                        })
                        .child(
                            Icon::new(Lucide::ChevronDown)
                                .with_size(px(18.))
                                .text_color(theme.muted_foreground),
                        ),
                )
                .tooltip(tr("workbench.workspace_menu"))
                .accessibility_label(tr_with("shell.workspace_named", &[("name", &name)]))
                .dropdown_menu_with_anchor(Anchor::TopLeft, move |popup, _, cx| {
                    Self::build_workspace_dropdown_menu(&this, popup, cx)
                })
                .into_any_element()
        };

        let settings = Button::new("open-settings")
            .ghost()
            .rounded_full()
            .w(px(44.))
            .h(px(44.))
            .p_0()
            .child(Icon::new(Lucide::Settings).with_size(px(22.)))
            .tooltip(tr("shell.settings"))
            .accessibility_label(tr("shell.settings"))
            .on_click(cx.listener(|this, _, window, cx| {
                this.sidebar_open = false;
                this.open_settings(None, window, cx);
            }));

        let close_drawer = Button::new(if self.sidebar_open {
            "toggle-sidebar"
        } else {
            "mobile-left-drawer-close"
        })
        .ghost()
        .rounded_full()
        .w(px(44.))
        .h(px(44.))
        .p_0()
        .child(Icon::new(Lucide::PanelLeftClose).with_size(px(22.)))
        .tooltip(tr("shell.close_left"))
        .accessibility_label(tr("shell.close_left"))
        .on_click(cx.listener(|this, _, _, cx| this.toggle_left_sidebar(cx)));

        h_flex()
            .id("mobile-drawer-header")
            .test_support()
            .w_full()
            .flex_none()
            .pt(inset_top + px(12.))
            .pb(px(10.))
            .pl(px(16.))
            .pr(px(8.))
            .gap_1()
            .items_center()
            .border_b_1()
            .border_color(theme.sidebar_border)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(title_control)
                    .child(
                        div()
                            .id("mobile-drawer-counts")
                            .test_support()
                            .pl_1()
                            .text_size(px(13.))
                            .text_color(theme.muted_foreground)
                            .truncate()
                            .child(counts_text),
                    ),
            )
            .children(B::status_actions(self, cx))
            .child(settings)
            .child(close_drawer)
            .into_any_element()
    }

    /// Builds the workspace switcher dropdown menu, including any pending
    /// workspace invitations for quick one-click acceptance or review.
    fn build_workspace_dropdown_menu(
        this: &WeakEntity<Self>,
        popup: PopupMenu,
        cx: &App,
    ) -> PopupMenu {
        let Some(workbench) = this.upgrade() else {
            return popup;
        };
        let (workspaces, selected, federated_invites, pending_invites) = {
            let workbench = workbench.read(cx);
            (
                workbench.workspaces.clone(),
                workbench.workspace,
                workbench.federated_invites.clone(),
                workbench.pending_invitations_count(),
            )
        };
        let mut popup = popup;
        for workspace in &workspaces {
            let id = workspace.workspace;
            let this = this.clone();
            let display = workspace_display_name(workspace, &workspaces);
            let label = match workspace.pending {
                true => format!("{display} ({})", tr("workbench.not_synced")),
                false => display.to_string(),
            };
            popup = popup.item(
                PopupMenuItem::new(label)
                    .checked(selected == Some(id))
                    .on_click(move |_, window, cx| {
                        this.update(cx, |this, cx| this.select_workspace_in(id, window, cx))
                            .ok();
                    }),
            );
        }
        if pending_invites > 0 {
            if !workspaces.is_empty() {
                popup = popup.separator();
            }
            for inv in &federated_invites {
                let ws_title = crate::shared::notifications::invitation_workspace_label(
                    &inv.workspace,
                    inv.preview_name.as_deref(),
                    &workspaces,
                );
                let id = inv.id.clone();
                let raw = inv.invite.clone();
                let accept_this = this.clone();
                popup = popup.item(
                    PopupMenuItem::new(tr_with(
                        "invitations.menu_accept",
                        &[("workspace", &ws_title)],
                    ))
                    .on_click(move |_, window, cx| {
                        accept_this
                            .update(cx, |this, cx| {
                                this.accept_federated_invitation(
                                    id.clone(),
                                    raw.clone(),
                                    window,
                                    cx,
                                )
                            })
                            .ok();
                    }),
                );
            }
            let review_this = this.clone();
            popup = popup.item(
                PopupMenuItem::new(tr_with(
                    "invitations.menu_review_ellipsis",
                    &[("count", &pending_invites.to_string())],
                ))
                .on_click(move |_, window, cx| {
                    review_this
                        .update(cx, |this, cx| {
                            this.open_shared_notifications(window, cx);
                        })
                        .ok();
                }),
            );
        }
        let (new_workspace, manage) = (this.clone(), this.clone());
        popup = popup
            .separator()
            .item(PopupMenuItem::new(tr("workbench.new_workspace")).on_click(
                move |_, window, cx| {
                    new_workspace
                        .update(cx, |this, cx| this.new_workspace(window, cx))
                        .ok();
                },
            ));
        if selected.is_some() {
            popup = popup.item(PopupMenuItem::new(tr("workspace.settings")).on_click(
                move |_, window, cx| {
                    manage
                        .update(cx, |this, cx| {
                            this.open_workspace_dialog(None, window, cx);
                        })
                        .ok();
                },
            ));
        }
        popup
    }

    /// Pending incoming workspace invitations strip rendered at the foot of the
    /// left sidebar above the workspace switcher, offering direct Accept /
    /// Decline commands where workspaces live.
    pub(super) fn render_sidebar_invitations(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.is_guest()
            || (self.federated_invites.is_empty() && self.received_invitations.is_empty())
        {
            return None;
        }
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let connected = self.backend.connected();
        let busy = self.invitation_busy.is_some();

        let mut rows: Vec<AnyElement> = Vec::new();
        for inv in self.federated_invites.iter().take(3) {
            let ws_title = crate::shared::notifications::invitation_workspace_label(
                &inv.workspace,
                inv.preview_name.as_deref(),
                &self.workspaces,
            );
            let subtitle = tr_with(
                "invitations.from_server",
                &[("server", &inv.inviter_server)],
            );
            let id_accept = inv.id.clone();
            let id_decline = inv.id.clone();
            let raw = inv.invite.clone();
            rows.push(
                v_flex()
                    .id(ElementId::Name(
                        format!("sidebar-federated-invite-{}", inv.id).into(),
                    ))
                    .role(Role::Group)
                    .aria_label(SharedString::from(format!("{ws_title} ({subtitle})")))
                    .w_full()
                    .gap_1()
                    .p_1p5()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.sidebar_border)
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .child(
                                Label::new(ws_title)
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD),
                            )
                            .child(Label::new(subtitle).text_xs().text_color(muted)),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_end()
                            .gap_1()
                            .child(
                                Button::new(ElementId::Name(
                                    format!("sidebar-accept-invite-{}", inv.id).into(),
                                ))
                                .primary()
                                .xsmall()
                                .label(tr("invitations.accept"))
                                .disabled(!connected || busy)
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.accept_federated_invitation(
                                            id_accept.clone(),
                                            raw.clone(),
                                            window,
                                            cx,
                                        )
                                    },
                                )),
                            )
                            .child(
                                Button::new(ElementId::Name(
                                    format!("sidebar-decline-invite-{}", inv.id).into(),
                                ))
                                .ghost()
                                .xsmall()
                                .label(tr("invitations.decline"))
                                .disabled(!connected || busy)
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.decline_federated_invitation(
                                            id_decline.clone(),
                                            window,
                                            cx,
                                        )
                                    },
                                )),
                            ),
                    )
                    .into_any_element(),
            );
        }

        let remaining_slots = 3usize.saturating_sub(rows.len());
        for inv in self.received_invitations.iter().take(remaining_slots) {
            let ws_title = crate::shared::notifications::invitation_workspace_label(
                &inv.workspace,
                None,
                &self.workspaces,
            );
            let status = if inv.accepted {
                tr("invitations.waiting_for_member")
            } else {
                tr("invitations.pending")
            };
            let id_decline = inv.id.clone();
            rows.push(
                h_flex()
                    .id(ElementId::Name(
                        format!("sidebar-received-invite-{}", inv.id).into(),
                    ))
                    .role(Role::Group)
                    .aria_label(SharedString::from(format!("{ws_title} ({status})")))
                    .w_full()
                    .justify_between()
                    .items_center()
                    .gap_1p5()
                    .p_1p5()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.sidebar_border)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                Label::new(ws_title)
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD),
                            )
                            .child(Label::new(status).text_xs().text_color(muted)),
                    )
                    .child(
                        Button::new(ElementId::Name(
                            format!("sidebar-decline-email-invite-{}", inv.id).into(),
                        ))
                        .ghost()
                        .xsmall()
                        .label(tr("invitations.decline"))
                        .disabled(!connected || busy)
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.decline_received_invitation(id_decline.clone(), window, cx)
                            },
                        )),
                    )
                    .into_any_element(),
            );
        }

        let total = self.federated_invites.len() + self.received_invitations.len();
        if total > rows.len() {
            rows.push(
                Button::new("sidebar-review-more-invitations")
                    .ghost()
                    .xsmall()
                    .w_full()
                    .label(tr_with(
                        "invitations.menu_review_ellipsis",
                        &[("count", &total.to_string())],
                    ))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_shared_notifications(window, cx);
                    }))
                    .into_any_element(),
            );
        }

        Some(
            v_flex()
                .id("sidebar-invitations")
                .test_support()
                .w_full()
                .flex_none()
                .px_2()
                .py_2()
                .gap_1p5()
                .border_t_1()
                .border_color(theme.sidebar_border)
                .children(rows)
                .into_any_element(),
        )
    }

    /// The foot of the left sidebar: the workspace switcher, with the
    /// workspace's commands in its menu, and the settings.
    pub(super) fn render_workspace_profile(
        &self,
        inset_bottom: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.entity().downgrade();
        let pending_invites = self.pending_invitations_count();
        let syncing_workspaces = self.is_syncing_workspaces();
        let name = self
            .workspace
            .and_then(|workspace| {
                self.workspaces
                    .iter()
                    .find(|item| item.workspace == workspace)
                    .map(|item| workspace_display_name(item, &self.workspaces))
            })
            .unwrap_or_else(|| {
                if syncing_workspaces {
                    tr("status.syncing")
                } else {
                    tr("shell.choose_workspace")
                }
            });
        // Its icon and name line up with the tree's chevrons and names above.
        let switcher = Button::new("workspace-menu")
            .ghost()
            .small()
            .w_full()
            .pl(rems(0.3125))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(if syncing_workspaces {
                        gpui_kit::component::spinner::Spinner::new()
                            .xsmall()
                            .color(cx.theme().muted_foreground)
                            .into_any_element()
                    } else {
                        Icon::new(Lucide::ChevronsUpDown)
                            .xsmall()
                            .text_color(cx.theme().muted_foreground)
                            .into_any_element()
                    })
                    .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                    .when(pending_invites > 0, |row| {
                        row.child(
                            div()
                                .id("workspace-menu-invite-badge")
                                .flex_none()
                                .px_1p5()
                                .rounded_full()
                                .bg(cx.theme().primary)
                                .text_color(cx.theme().primary_foreground)
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(pending_invites.to_string()),
                        )
                    }),
            )
            .tooltip(tr("workbench.workspace_menu"))
            .accessibility_label(tr_with("shell.workspace_named", &[("name", &name)]))
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |popup, _, cx| {
                Self::build_workspace_dropdown_menu(&this, popup, cx)
            });
        let left_control: AnyElement = if self.is_guest() {
            h_flex()
                .w_full()
                .min_w_0()
                .pl(rems(0.3125))
                .gap_2()
                .items_center()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(Icon::new(Lucide::Link2).xsmall())
                .child(div().truncate().child(name))
                .into_any_element()
        } else {
            switcher.into_any_element()
        };
        let show_footer_settings = !ribbon_shown(cx);
        let settings = show_footer_settings.then(|| {
            Button::new("open-settings")
                .ghost()
                .small()
                .icon(Icon::new(Lucide::Settings))
                .tooltip(tr("shell.settings"))
                .accessibility_label(tr("shell.settings"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_settings(None, window, cx);
                }))
        });
        h_flex()
            .id("workspace-profile")
            .flex_none()
            .min_h(rems(2.625))
            .pt_2()
            .px_2()
            .pb(px(8.) + inset_bottom)
            .gap_1()
            .items_center()
            .border_t_1()
            .border_color(cx.theme().sidebar_border)
            .themed(&chain(&["window", "sidebar", "workspace-switcher"]), cx)
            .child(div().flex_1().min_w_0().child(left_control))
            .children(B::status_actions(self, cx))
            .children(settings)
            .into_any_element()
    }
}
