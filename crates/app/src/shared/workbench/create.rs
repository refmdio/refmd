//! Creating documents, folders, and workspaces, search focus, tree building, and sign-out confirmation.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogAction, DialogClose, DialogFooter};
use gpui_kit::component::input::Input;
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_model::{KIND_FOLDER, KIND_MARKDOWN};

use super::{Creating, Hooks, Place, Workbench, WorkbenchEvent, notify};
use crate::i18n::{tr, tr_with};
use crate::shared::backend::settle_in;
use crate::shared::model::{DocumentItem, ItemId};
use crate::shared::sidebar_tree::TreeRow;
use crate::shared::text::display_title;
use crate::shared::theme_parts::{PartName, alert_part, chain, dialog_part, within};
use crate::shared::theme_style::States;

impl<B: Hooks> Workbench<B> {
    pub fn new_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace else {
            notify(window, tr("workbench.create_workspace_first"), cx);
            return;
        };
        if !self.can_edit_in(workspace) {
            notify(window, tr("workbench.read_only_workspace"), cx);
            return;
        }
        let reply = self.backend.create_document(
            workspace,
            String::new(),
            KIND_MARKDOWN.to_owned(),
            self.folder,
        );
        settle_in(
            self,
            window,
            cx,
            reply,
            move |this, result, window, cx| match result {
                Ok(resource) => {
                    let reply = this.backend.documents(workspace);
                    settle_in(this, window, cx, reply, move |this, result, window, cx| {
                        if this.workspace != Some(workspace) {
                            return;
                        }
                        if let Ok(documents) = result {
                            this.set_documents(documents);
                        }
                        this.send_event("document.created", Some((workspace, resource)), cx);
                        // A new document opens in a new tab.
                        this.open_in_new_tab(resource, window, cx);
                        if let Some(editor) = &this.editor {
                            editor.update(cx, |editor, cx| editor.focus_title(window, cx));
                        }
                    });
                }
                Err(error) => notify(window, error, cx),
            },
        );
    }

    pub fn new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace else {
            notify(window, tr("workbench.create_workspace_first"), cx);
            return;
        };
        if !self.can_edit_in(workspace) {
            notify(window, tr("workbench.read_only_workspace"), cx);
            return;
        }
        self.ask_name(Creating::Folder, window, cx);
    }

    pub fn new_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_name(Creating::Workspace, window, cx);
    }

    fn ask_name(&mut self, creating: Creating, window: &mut Window, cx: &mut Context<Self>) {
        self.creating = Some(creating);
        if creating == Creating::Workspace {
            self.pending_workspace_plugins = Some(self.recommended_new_workspace_plugins());
        } else {
            self.pending_workspace_plugins = None;
        }
        self.name.update(cx, |name, cx| {
            name.set_value("", window, cx);
            name.focus(window, cx);
        });
        let (title, label, action) = match creating {
            Creating::Workspace => (
                tr("workbench.new_workspace"),
                tr("workbench.workspace_name"),
                tr("workbench.create_workspace"),
            ),
            Creating::Folder => (
                tr("workbench.new_folder"),
                tr("tree.folder_name"),
                tr("workbench.create_folder"),
            ),
        };
        let name = self.name.clone();
        let this = cx.entity().downgrade();
        window.open_dialog(
            cx,
            dialog_part(move |dialog, _, cx| {
                let this_ok = this.clone();
                let mut plugin_rows = Vec::new();
                if creating == Creating::Workspace
                    && let Some(wb) = this.upgrade()
                {
                    let (pending, installed) = {
                        let read = wb.read(cx);
                        let pending = read.pending_workspace_plugins.clone().unwrap_or_default();
                        let installed = read
                            .plugin_host()
                            .map(|h| h.installed())
                            .unwrap_or_default();
                        (pending, installed)
                    };
                    for (idx, (id, checked)) in pending.plugins.into_iter().enumerate() {
                        let title = installed
                            .iter()
                            .find(|p| p.id == id)
                            .map(|p| crate::shared::plugins::localized(&p.manifest.name))
                            .unwrap_or_else(|| id.clone());
                        let wb_toggle = this.clone();
                        let toggle_id = id.clone();
                        plugin_rows.push(
                            gpui_kit::component::checkbox::Checkbox::new(SharedString::from(
                                format!("new-workspace-plugin-{idx}"),
                            ))
                            .label(title)
                            .checked(checked)
                            .on_click(move |checked, _, cx| {
                                wb_toggle
                                    .update(cx, |wb, cx| {
                                        if let Some(cfg) = wb.pending_workspace_plugins.as_mut() {
                                            cfg.set_enabled(toggle_id.clone(), *checked);
                                            cx.notify();
                                        }
                                    })
                                    .ok();
                            })
                            .into_any_element(),
                        );
                    }
                }
                // The dialog's own confirmation runs the creation, which closes
                // the dialog once it succeeds and keeps it open with the name
                // otherwise.
                dialog
                    .title(title.clone())
                    .w(px(420.))
                    .on_ok(move |_, window, cx| {
                        this_ok
                            .update(cx, |this, cx| this.commit_name(window, cx))
                            .ok();
                        false
                    })
                    .child(
                        v_flex()
                            .gap_3()
                            .child(
                                v_flex()
                                    .gap_2()
                                    .child(Label::new(label.clone()).text_sm())
                                    .child(
                                        Input::new(&name)
                                            .id("name-input")
                                            .aria_label(label.clone()),
                                    ),
                            )
                            .when(!plugin_rows.is_empty(), |box_| {
                                box_.child(
                                    v_flex()
                                        .gap_2()
                                        .pt_1()
                                        .child(
                                            Label::new(tr("workspace.new_plugins_heading"))
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground),
                                        )
                                        .children(plugin_rows),
                                )
                            }),
                    )
                    .footer(
                        DialogFooter::new()
                            .child(
                                DialogClose::new()
                                    .trigger(|button| button.label(tr("common.cancel"))),
                            )
                            .child(DialogAction::new().child(
                                Button::new("create-named").primary().label(action.clone()),
                            )),
                    )
            }),
        );
    }

    pub(super) fn commit_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(creating) = self.creating else {
            return;
        };
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            notify(window, tr("workbench.enter_name"), cx);
            return;
        }
        // Enter both confirms the dialog and submits its field: the second
        // finds nothing being created and does nothing.
        self.creating = None;
        let reply = match creating {
            Creating::Workspace => self.backend.create_workspace(name),
            Creating::Folder => {
                let Some(workspace) = self.workspace else {
                    return;
                };
                self.backend
                    .create_document(workspace, name, KIND_FOLDER.to_owned(), self.folder)
            }
        };
        settle_in(
            self,
            window,
            cx,
            reply,
            move |this, result, window, cx| match result {
                Ok(created) => {
                    match creating {
                        Creating::Workspace => {
                            this.workspace = Some(created);
                            this.editor = None;
                            this.folder = None;
                            this.place = Place::Nothing;
                            if let Some(config) = this.pending_workspace_plugins.take() {
                                this.save_workspace_plugins(created, config, cx);
                            }
                        }
                        Creating::Folder => this.folder = Some(created),
                    }
                    window.close_dialog(cx);
                    // Focus goes to what was created, in its tree (WCAG
                    // 2.4.3), rather than to the window.
                    let tree = match creating {
                        Creating::Workspace | Creating::Folder => this.document_tree.clone(),
                    };
                    tree.update(cx, |tree, _| tree.cursor = Some(created));
                    let focus = tree.read(cx).focus.clone();
                    window.focus(&focus, cx);
                    this.refresh_lists(cx);
                }
                Err(error) => {
                    // The dialog stays open with the name, to try again.
                    this.creating = Some(creating);
                    notify(window, error, cx);
                }
            },
        );
    }

    pub(crate) fn confirm_sign_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let server = self.backend.label();
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            alert_part(move |alert, _, _| {
                let this = this.clone();
                alert
                    .title(tr_with("workbench.sign_out_title", &[("server", &server)]))
                    .description(tr("workbench.sign_out_hint"))
                    .confirm()
                    .ok_text(tr("workbench.sign_out"))
                    .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                    .on_ok(move |_, _, cx| {
                        this.update(cx, |_, cx| cx.emit(WorkbenchEvent::SignedOut))
                            .ok();
                        true
                    })
            }),
        );
    }

    pub(crate) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_left_view(crate::shared::shell::LeftView::Search, cx);
        self.sidebar_open = true;
        self.search
            .update(cx, |search, cx| search.focus(window, cx));
    }

    /// Opens the search view filtered to `#tag` (used when clicking inline
    /// `#tag` spans or tag chips).
    pub fn search_for_tag(&mut self, tag: &str, window: &mut Window, cx: &mut Context<Self>) {
        let clean = tag.trim().trim_start_matches('#');
        if clean.is_empty() {
            return;
        }
        let query = format!("#{clean}");
        self.show_left_view(crate::shared::shell::LeftView::Search, cx);
        self.sidebar_open = true;
        self.search.update(cx, |search, cx| {
            search.set_value(query, window, cx);
            search.focus(window, cx);
        });
        self.update_results(cx);
        cx.notify();
    }

    /// Returns memoized [`TreeRow`]s for the active workspace, rebuilding in
    /// `O(N log N)` only when documents, sort order, selection, decorations, or
    /// language change.
    pub(crate) fn cached_tree_rows(&self, selected: Option<ItemId>) -> Vec<TreeRow> {
        let key = crate::shared::shell::TreeRowsKey {
            workspace: self.workspace,
            docs_hash: self.documents_hash(),
            sort: self.shell.sort,
            selected,
            folder: self.folder,
            decorations_gen: self.tree_decorations_gen,
            language: crate::i18n::current(),
        };
        if let Some(cached) = self.shell.tree_rows_cache.borrow().as_ref()
            && cached.key == key
        {
            return cached.rows.clone();
        }
        let rows = self.build_tree_rows(selected);
        *self.shell.tree_rows_cache.borrow_mut() = Some(crate::shared::shell::TreeRowsCache {
            key,
            rows: rows.clone(),
        });
        rows
    }

    fn build_tree_rows(&self, selected: Option<ItemId>) -> Vec<TreeRow> {
        if self.documents.is_empty() {
            return Vec::new();
        }
        struct Precomputed<'a> {
            doc: &'a DocumentItem,
            title: String,
            lower: String,
        }
        let mut by_parent: std::collections::HashMap<Option<ItemId>, Vec<Precomputed<'_>>> =
            std::collections::HashMap::new();
        for doc in &self.documents {
            let title = display_title(&doc.title);
            let lower = title.to_lowercase();
            by_parent
                .entry(doc.parent)
                .or_default()
                .push(Precomputed { doc, title, lower });
        }
        let descending = self.shell.sort == crate::shared::shell::SortOrder::NameDescending;
        for entries in by_parent.values_mut() {
            entries.sort_by(|a, b| {
                let by_name = a.lower.cmp(&b.lower);
                (!a.doc.is_folder())
                    .cmp(&!b.doc.is_folder())
                    .then(if descending {
                        by_name.reverse()
                    } else {
                        by_name
                    })
            });
        }
        let base_chain = chain(&["window", "sidebar", "tree"]);
        let has_decorations = !self.plugins.tree_decorations.is_empty();
        let mut rows = Vec::with_capacity(self.documents.len());
        struct TreeWalk<'a, B: Hooks> {
            wb: &'a Workbench<B>,
            selected: Option<ItemId>,
            by_parent: std::collections::HashMap<Option<ItemId>, Vec<Precomputed<'a>>>,
            base_chain: crate::shared::theme_parts::Chain,
            has_decorations: bool,
        }
        impl<B: Hooks> TreeWalk<'_, B> {
            fn visit(&self, parent: Option<ItemId>, depth: usize, rows: &mut Vec<TreeRow>) {
                if depth > 32 {
                    return;
                }
                let Some(entries) = self.by_parent.get(&parent) else {
                    return;
                };
                for entry in entries {
                    let document = entry.doc;
                    let folder = document.is_folder();
                    let resource = document.resource;
                    let decoration = if self.has_decorations {
                        self.wb
                            .workspace
                            .and_then(|workspace| self.wb.tree_decoration(workspace, resource))
                            .cloned()
                    } else {
                        None
                    };
                    if decoration.as_ref().is_some_and(|dec| dec.hidden) {
                        continue;
                    }
                    let active = if folder {
                        self.wb.folder == Some(resource) && self.selected.is_none()
                    } else {
                        self.selected == Some(resource)
                    };
                    let part = PartName::new("tree-item")
                        .attribute("kind", if folder { "folder" } else { "document" })
                        .state(States::SELECTED, active);
                    rows.push(TreeRow {
                        id: resource,
                        parent,
                        title: entry.title.clone().into(),
                        folder,
                        selected: active,
                        theme: Some(within(&self.base_chain, part)),
                        detail: decoration
                            .as_ref()
                            .and_then(|dec| dec.badge.clone())
                            .map(SharedString::from),
                        icon: decoration.as_ref().and_then(|dec| dec.icon.clone()),
                        color: decoration.and_then(|dec| dec.color),
                    });
                    if folder {
                        self.visit(Some(resource), depth + 1, rows);
                    }
                }
            }
        }
        let walker = TreeWalk {
            wb: self,
            selected,
            by_parent,
            base_chain,
            has_decorations,
        };
        walker.visit(None, 0, &mut rows);
        rows
    }

    /// Puts focus on a control where a person can go on: the open
    /// document's text, else the tree of documents, else the workspaces,
    /// else search, so that it is never left on the window alone (WCAG
    /// 2.4.3).
    pub fn land_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.land_pending = false;
        if self.editor.is_some() && self.editing.layout.active_tab().is_some() {
            // The open document, as it is shown.
            self.focus_active(window, cx);
        } else if !self.documents.is_empty() && self.workspace.is_some() {
            self.shell.left = crate::shared::shell::LeftView::Files;
            window.focus(&self.document_tree.read(cx).focus.clone(), cx);
        } else {
            // The empty window's action: a new workspace or document.
            window.focus(&self.empty_focus, cx);
        }
    }
}
