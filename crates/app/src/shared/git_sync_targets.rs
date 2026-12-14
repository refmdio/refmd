//! Workspace folder/document tree picker for selecting Git synchronization
//! targets individually in a dialog.

use std::collections::{BTreeMap, BTreeSet};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::{DialogAction, DialogClose, DialogFooter};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _, h_flex,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_git_sync::config::Config;

use crate::i18n::{tr, tr_with};
use crate::shared::model::{DocumentItem, ItemId};
use crate::shared::text::display_title;
use crate::shared::theme_parts::dialog_part;

/// Synchronization scope edited by the tree dialog and stored in [`Config`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TargetSelection {
    /// `None` (with empty `included_folders`) means synchronize the entire
    /// workspace. `Some(...)` restricts synchronization to explicit documents
    /// and folders.
    pub included_documents: Option<BTreeSet<String>>,
    pub included_folders: BTreeSet<String>,
}

impl TargetSelection {
    /// Synchronize the entire workspace (all current and future Markdown notes).
    pub fn all() -> Self {
        Self {
            included_documents: None,
            included_folders: BTreeSet::new(),
        }
    }

    /// Synchronize nothing until items are checked.
    pub fn none() -> Self {
        Self {
            included_documents: Some(BTreeSet::new()),
            included_folders: BTreeSet::new(),
        }
    }

    /// Extracts the current target selection from a [`Config`].
    pub fn from_config(config: &Config) -> Self {
        if !config.is_selective() {
            return Self::all();
        }
        Self {
            included_documents: Some(config.included_documents.clone().unwrap_or_default()),
            included_folders: config.included_folders.clone(),
        }
    }

    /// Whether the entire workspace is selected.
    pub fn is_all(&self) -> bool {
        self.included_documents.is_none() && self.included_folders.is_empty()
    }
}

/// Tri-state checkbox state for a folder or Markdown document node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckState {
    Unchecked,
    Indeterminate,
    Checked,
}

#[derive(Clone, Debug)]
struct TargetNode {
    id: String,
    title: String,
    is_folder: bool,
    parent: Option<String>,
    children: Vec<String>,
}

/// Hierarchical snapshot of a workspace's folders and Markdown documents.
#[derive(Clone, Debug, Default)]
pub struct TargetTree {
    nodes: BTreeMap<String, TargetNode>,
    roots: Vec<String>,
}

impl TargetTree {
    /// Builds a tree from the workspace's loaded [`DocumentItem`] list,
    /// keeping non-trashed folders and standard Markdown notes.
    pub fn from_documents(workspace: ItemId, documents: &[DocumentItem]) -> Self {
        let ws_id = workspace.encode();
        let node_id = |res: ItemId| format!("{ws_id}.{}", res.encode());

        let valid_folders: BTreeSet<ItemId> = documents
            .iter()
            .filter(|doc| doc.trashed.is_none() && doc.is_folder())
            .map(|doc| doc.resource)
            .collect();

        let mut nodes: BTreeMap<String, TargetNode> = BTreeMap::new();
        for doc in documents {
            if doc.trashed.is_some() {
                continue;
            }
            let is_folder = doc.is_folder();
            let is_markdown = doc.kind.is_empty() || doc.kind == refmd_model::KIND_MARKDOWN;
            if !is_folder && !is_markdown {
                continue;
            }
            let id = node_id(doc.resource);
            let parent = doc
                .parent
                .filter(|p| valid_folders.contains(p) && *p != doc.resource)
                .map(node_id);
            nodes.insert(
                id.clone(),
                TargetNode {
                    id,
                    title: doc.title.clone(),
                    is_folder,
                    parent,
                    children: Vec::new(),
                },
            );
        }

        // Break any accidental parent cycle before populating children.
        let ids: Vec<String> = nodes.keys().cloned().collect();
        for id in &ids {
            let mut seen = BTreeSet::from([id.as_str()]);
            let mut cur = nodes.get(id).and_then(|n| n.parent.as_deref());
            let mut has_cycle = false;
            while let Some(parent_id) = cur {
                if !seen.insert(parent_id) {
                    has_cycle = true;
                    break;
                }
                cur = nodes.get(parent_id).and_then(|n| n.parent.as_deref());
            }
            if has_cycle && let Some(node) = nodes.get_mut(id) {
                node.parent = None;
            }
        }

        let mut roots = Vec::new();
        let parent_links: Vec<(String, Option<String>)> = nodes
            .values()
            .map(|n| (n.id.clone(), n.parent.clone()))
            .collect();
        for (id, parent) in parent_links {
            if let Some(parent_id) = parent
                && let Some(parent_node) = nodes.get_mut(&parent_id)
            {
                parent_node.children.push(id);
            } else {
                roots.push(id);
            }
        }

        let sort_key = |nodes: &BTreeMap<String, TargetNode>, id: &str| -> (bool, String, String) {
            match nodes.get(id) {
                Some(n) => (
                    !n.is_folder,
                    display_title(&n.title).to_lowercase(),
                    n.id.clone(),
                ),
                None => (true, String::new(), id.to_owned()),
            }
        };

        let snapshot = nodes.clone();
        roots.sort_by_key(|id| sort_key(&snapshot, id));
        for node in nodes.values_mut() {
            node.children.sort_by_key(|id| sort_key(&snapshot, id));
        }

        Self { nodes, roots }
    }

    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    /// Computes the tri-state check status of `id`.
    pub fn check_state(&self, selection: &TargetSelection, id: &str) -> CheckState {
        if selection.is_all() {
            return CheckState::Checked;
        }
        let Some(node) = self.nodes.get(id) else {
            return CheckState::Unchecked;
        };
        if self.has_selected_ancestor(selection, id) {
            return CheckState::Checked;
        }
        if !node.is_folder {
            return if selection
                .included_documents
                .as_ref()
                .is_some_and(|docs| docs.contains(id))
            {
                CheckState::Checked
            } else {
                CheckState::Unchecked
            };
        }
        if selection.included_folders.contains(id) {
            return CheckState::Checked;
        }
        if node.children.is_empty() {
            return CheckState::Unchecked;
        }
        let mut any_checked = false;
        let mut all_checked = true;
        for child_id in &node.children {
            match self.check_state(selection, child_id) {
                CheckState::Checked => any_checked = true,
                CheckState::Indeterminate => {
                    any_checked = true;
                    all_checked = false;
                }
                CheckState::Unchecked => all_checked = false,
            }
        }
        if all_checked {
            CheckState::Checked
        } else if any_checked {
            CheckState::Indeterminate
        } else {
            CheckState::Unchecked
        }
    }

    /// Returns `(selected_markdown_docs, total_markdown_docs)` across the whole
    /// workspace (`folder_id = None`) or beneath `folder_id`.
    pub fn doc_counts(
        &self,
        selection: &TargetSelection,
        folder_id: Option<&str>,
    ) -> (usize, usize) {
        let mut selected = 0usize;
        let mut total = 0usize;
        let roots: &[String] = match folder_id {
            Some(id) => match self.nodes.get(id) {
                Some(node) => &node.children,
                None => return (0, 0),
            },
            None => &self.roots,
        };
        let mut stack: Vec<&str> = roots.iter().map(String::as_str).collect();
        while let Some(id) = stack.pop() {
            let Some(node) = self.nodes.get(id) else {
                continue;
            };
            if node.is_folder {
                for child in &node.children {
                    stack.push(child.as_str());
                }
            } else {
                total += 1;
                if self.check_state(selection, id) == CheckState::Checked {
                    selected += 1;
                }
            }
        }
        (selected, total)
    }

    /// Toggles a single folder or document node in `selection`.
    pub fn toggle(&self, selection: &mut TargetSelection, id: &str) {
        let Some(node) = self.nodes.get(id) else {
            return;
        };
        let current = self.check_state(selection, id);
        if node.is_folder {
            match current {
                CheckState::Checked => {
                    self.materialize_all(selection);
                    self.expand_selected_ancestors(selection, id);
                    selection.included_folders.remove(id);
                    self.remove_descendants(selection, id);
                }
                CheckState::Unchecked | CheckState::Indeterminate => {
                    self.ensure_selective(selection);
                    self.remove_descendants(selection, id);
                    selection.included_folders.insert(id.to_owned());
                    self.normalize_upward(selection, node.parent.as_deref());
                }
            }
        } else {
            match current {
                CheckState::Checked => {
                    self.materialize_all(selection);
                    self.expand_selected_ancestors(selection, id);
                    if let Some(docs) = selection.included_documents.as_mut() {
                        docs.remove(id);
                    }
                }
                CheckState::Unchecked | CheckState::Indeterminate => {
                    self.ensure_selective(selection);
                    if let Some(docs) = selection.included_documents.as_mut() {
                        docs.insert(id.to_owned());
                    }
                    self.normalize_upward(selection, node.parent.as_deref());
                }
            }
        }
    }

    /// Returns visible `(node_id, depth)` rows in pre-order traversal.
    pub fn flatten_visible(&self, expanded: &BTreeSet<String>) -> Vec<(String, usize)> {
        let mut rows = Vec::new();
        for root in &self.roots {
            self.collect_visible(root, 0, expanded, &mut rows);
        }
        rows
    }

    /// Initial set of expanded folders when opening the dialog.
    pub fn default_expanded(&self, selection: &TargetSelection) -> BTreeSet<String> {
        let folder_ids: Vec<&String> = self
            .nodes
            .values()
            .filter(|n| n.is_folder && !n.children.is_empty())
            .map(|n| &n.id)
            .collect();
        if folder_ids.len() <= 24 {
            return folder_ids.into_iter().cloned().collect();
        }
        let mut expanded = BTreeSet::new();
        for root_id in &self.roots {
            if self
                .nodes
                .get(root_id)
                .is_some_and(|n| n.is_folder && !n.children.is_empty())
            {
                expanded.insert(root_id.clone());
            }
        }
        for id in folder_ids {
            if self.check_state(selection, id) == CheckState::Indeterminate {
                expanded.insert(id.clone());
            }
        }
        expanded
    }

    /// Human-readable one-line summary of the active selection.
    pub fn summary(&self, selection: &TargetSelection) -> String {
        let (selected_docs, total_docs) = self.doc_counts(selection, None);
        if selection.is_all() {
            if total_docs > 0 {
                let total_s = total_docs.to_string();
                return tr_with("git_sync.targets_all_count", &[("total", &total_s)]).to_string();
            }
            return tr("git_sync.targets_all").to_string();
        }
        if selected_docs == 0 {
            let folder_count = selection
                .included_folders
                .iter()
                .filter(|id| self.nodes.contains_key(*id))
                .count();
            if folder_count > 0 {
                let folders_s = folder_count.to_string();
                return tr_with("git_sync.targets_folders_only", &[("folders", &folders_s)])
                    .to_string();
            }
            return tr("git_sync.targets_none").to_string();
        }
        let sel_s = selected_docs.to_string();
        let total_s = total_docs.to_string();
        tr_with(
            "git_sync.targets_selected_count",
            &[("selected", &sel_s), ("total", &total_s)],
        )
        .to_string()
    }

    fn collect_visible(
        &self,
        id: &str,
        depth: usize,
        expanded: &BTreeSet<String>,
        out: &mut Vec<(String, usize)>,
    ) {
        let Some(node) = self.nodes.get(id) else {
            return;
        };
        out.push((node.id.clone(), depth));
        if node.is_folder && expanded.contains(id) {
            for child in &node.children {
                self.collect_visible(child, depth + 1, expanded, out);
            }
        }
    }

    fn has_selected_ancestor(&self, selection: &TargetSelection, id: &str) -> bool {
        let mut cur = self.nodes.get(id).and_then(|n| n.parent.as_deref());
        let mut depth = 0usize;
        while let Some(parent_id) = cur {
            if selection.included_folders.contains(parent_id) {
                return true;
            }
            depth += 1;
            if depth > 64 {
                break;
            }
            cur = self.nodes.get(parent_id).and_then(|n| n.parent.as_deref());
        }
        false
    }

    fn ensure_selective(&self, selection: &mut TargetSelection) {
        if selection.included_documents.is_none() {
            selection.included_documents = Some(BTreeSet::new());
        }
    }

    fn materialize_all(&self, selection: &mut TargetSelection) {
        if !selection.is_all() {
            return;
        }
        let mut folders = BTreeSet::new();
        let mut documents = BTreeSet::new();
        for root_id in &self.roots {
            if let Some(node) = self.nodes.get(root_id) {
                if node.is_folder {
                    folders.insert(root_id.clone());
                } else {
                    documents.insert(root_id.clone());
                }
            }
        }
        selection.included_folders = folders;
        selection.included_documents = Some(documents);
    }

    fn expand_selected_ancestors(&self, selection: &mut TargetSelection, id: &str) {
        let mut ancestors = Vec::new();
        let mut cur = self.nodes.get(id).and_then(|n| n.parent.as_deref());
        while let Some(parent_id) = cur {
            ancestors.push(parent_id.to_owned());
            if ancestors.len() > 64 {
                break;
            }
            cur = self.nodes.get(parent_id).and_then(|n| n.parent.as_deref());
        }
        // Walk root-down so expanding a higher ancestor populates direct
        // children before expanding lower ancestors.
        ancestors.reverse();
        for ancestor_id in ancestors {
            if selection.included_folders.remove(&ancestor_id)
                && let Some(ancestor) = self.nodes.get(&ancestor_id)
            {
                let docs = selection
                    .included_documents
                    .get_or_insert_with(BTreeSet::new);
                for child_id in &ancestor.children {
                    if let Some(child) = self.nodes.get(child_id) {
                        if child.is_folder {
                            selection.included_folders.insert(child_id.clone());
                        } else {
                            docs.insert(child_id.clone());
                        }
                    }
                }
            }
        }
    }

    fn remove_descendants(&self, selection: &mut TargetSelection, folder_id: &str) {
        let Some(folder) = self.nodes.get(folder_id) else {
            return;
        };
        let mut stack: Vec<&str> = folder.children.iter().map(String::as_str).collect();
        while let Some(id) = stack.pop() {
            selection.included_folders.remove(id);
            if let Some(docs) = selection.included_documents.as_mut() {
                docs.remove(id);
            }
            if let Some(node) = self.nodes.get(id)
                && node.is_folder
            {
                for child in &node.children {
                    stack.push(child.as_str());
                }
            }
        }
    }

    fn normalize_upward(&self, selection: &mut TargetSelection, start_parent: Option<&str>) {
        let mut cur = start_parent;
        let mut depth = 0usize;
        while let Some(parent_id) = cur {
            let Some(parent) = self.nodes.get(parent_id) else {
                break;
            };
            let all_children_checked = !parent.children.is_empty()
                && parent.children.iter().all(|child_id| {
                    if let Some(child) = self.nodes.get(child_id) {
                        if child.is_folder {
                            selection.included_folders.contains(child_id)
                        } else {
                            selection
                                .included_documents
                                .as_ref()
                                .is_some_and(|docs| docs.contains(child_id))
                        }
                    } else {
                        false
                    }
                });
            if all_children_checked {
                for child_id in &parent.children {
                    selection.included_folders.remove(child_id);
                    if let Some(docs) = selection.included_documents.as_mut() {
                        docs.remove(child_id);
                    }
                }
                selection.included_folders.insert(parent_id.to_owned());
            } else {
                break;
            }
            depth += 1;
            if depth > 64 {
                break;
            }
            cur = parent.parent.as_deref();
        }

        // If every root item is now fully selected, promote to whole-workspace mode.
        if !self.roots.is_empty()
            && self
                .roots
                .iter()
                .all(|root_id| self.check_state(selection, root_id) == CheckState::Checked)
        {
            *selection = TargetSelection::all();
        }
    }
}

/// Interactive workspace tree view rendered inside the Git sync target dialog.
pub struct GitSyncTargetPicker {
    tree: TargetTree,
    selection: TargetSelection,
    expanded: BTreeSet<String>,
}

impl GitSyncTargetPicker {
    pub fn new(tree: TargetTree, selection: TargetSelection) -> Self {
        let expanded = tree.default_expanded(&selection);
        Self {
            tree,
            selection,
            expanded,
        }
    }

    pub fn selection(&self) -> &TargetSelection {
        &self.selection
    }

    fn toggle_expand(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.expanded.remove(id) {
            self.expanded.insert(id.to_owned());
        }
        cx.notify();
    }

    fn toggle_check(&mut self, id: &str, cx: &mut Context<Self>) {
        self.tree.toggle(&mut self.selection, id);
        cx.notify();
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        self.selection = TargetSelection::all();
        cx.notify();
    }

    fn clear_all(&mut self, cx: &mut Context<Self>) {
        self.selection = TargetSelection::none();
        cx.notify();
    }
}

impl Render for GitSyncTargetPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let summary = self.tree.summary(&self.selection);
        let rows = self.tree.flatten_visible(&self.expanded);

        let header = h_flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(summary),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("git-targets-select-all")
                            .ghost()
                            .xsmall()
                            .disabled(self.tree.is_empty() || self.selection.is_all())
                            .label(tr("git_sync.targets_select_all"))
                            .on_click(cx.listener(|this, _, _, cx| this.select_all(cx))),
                    )
                    .child(
                        Button::new("git-targets-clear-all")
                            .ghost()
                            .xsmall()
                            .disabled(self.tree.is_empty())
                            .label(tr("git_sync.targets_clear_all"))
                            .on_click(cx.listener(|this, _, _, cx| this.clear_all(cx))),
                    ),
            );

        let body = if self.tree.is_empty() {
            div()
                .py_6()
                .px_3()
                .rounded(rems(0.375))
                .border_1()
                .border_color(theme.border)
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(tr("git_sync.targets_empty"))
                .into_any_element()
        } else {
            let mut list = v_flex()
                .id("git-sync-target-tree")
                .max_h(px(360.))
                .overflow_y_scroll()
                .rounded(rems(0.375))
                .border_1()
                .border_color(theme.border)
                .p_1()
                .gap_0p5();

            for (id, depth) in rows {
                let Some(node) = self.tree.nodes.get(&id) else {
                    continue;
                };
                let state = self.tree.check_state(&self.selection, &id);
                let is_folder = node.is_folder;
                let has_children = is_folder && !node.children.is_empty();
                let is_expanded = self.expanded.contains(&id);
                let title = display_title(&node.title).to_string();
                let folder_badge = if is_folder {
                    let (sel, tot) = self.tree.doc_counts(&self.selection, Some(&id));
                    (tot > 0).then(|| format!("{sel}/{tot}"))
                } else {
                    None
                };

                let exp_id = id.clone();
                let chk_id = id.clone();
                let row_click_id = id.clone();

                let mut row = h_flex()
                    .id(SharedString::from(format!("git-target-row-{id}")))
                    .items_center()
                    .gap_1p5()
                    .pr_2()
                    .py_1()
                    .pl(px(6.0 + depth as f32 * 18.0))
                    .rounded(rems(0.25))
                    .hover(|s| s.bg(theme.list_hover));

                if has_children {
                    row = row.child(
                        Button::new(SharedString::from(format!("git-target-exp-{id}")))
                            .ghost()
                            .xsmall()
                            .icon(if is_expanded {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_expand(&exp_id, cx);
                            })),
                    );
                } else {
                    row = row.child(div().w(px(22.)).flex_shrink_0());
                }

                row = row
                    .child(
                        Checkbox::new(SharedString::from(format!("git-target-chk-{id}")))
                            .small()
                            .checked(state == CheckState::Checked)
                            .indeterminate(state == CheckState::Indeterminate)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_check(&chk_id, cx);
                            })),
                    )
                    .child(
                        h_flex()
                            .id(SharedString::from(format!("git-target-label-{id}")))
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_1p5()
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if has_children {
                                    this.toggle_expand(&row_click_id, cx);
                                } else {
                                    this.toggle_check(&row_click_id, cx);
                                }
                            }))
                            .child(
                                Icon::new(if is_folder {
                                    IconName::Folder
                                } else {
                                    IconName::File
                                })
                                .xsmall()
                                .text_color(theme.muted_foreground),
                            )
                            .child(div().flex_1().min_w_0().truncate().text_sm().child(title)),
                    )
                    .when_some(folder_badge, |row, badge| {
                        row.child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(badge),
                        )
                    });

                list = list.child(row);
            }
            list.into_any_element()
        };

        v_flex()
            .gap_3()
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(tr("git_sync.targets_dialog_hint")),
            )
            .child(header)
            .child(body)
            .into_any_element()
    }
}

/// Opens the tree dialog for choosing which workspace folders and Markdown
/// notes are synchronized with Git.
pub fn open_target_picker_dialog(
    tree: TargetTree,
    initial: TargetSelection,
    on_apply: impl Fn(TargetSelection, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let picker = cx.new(|_| GitSyncTargetPicker::new(tree, initial));
    let on_apply = std::rc::Rc::new(on_apply);
    window.open_dialog(
        cx,
        dialog_part(move |dialog, window, _| {
            let picker_ok = picker.clone();
            let on_apply = on_apply.clone();
            dialog
                .title(tr("git_sync.targets_dialog_title"))
                .w(crate::shared::settings_view::clamp_dialog_width(
                    px(480.),
                    window,
                ))
                .on_ok(move |_, window, cx| {
                    let selection = picker_ok.read(cx).selection().clone();
                    on_apply(selection, window, cx);
                    true
                })
                .child(picker.clone())
                .footer(
                    DialogFooter::new()
                        .child(
                            DialogClose::new().trigger(|button| button.label(tr("common.cancel"))),
                        )
                        .child(
                            DialogAction::new().child(
                                Button::new("git-targets-apply")
                                    .primary()
                                    .label(tr("git_sync.targets_apply")),
                            ),
                        ),
                )
        }),
    );
}

/// Icon used by the "Select from tree…" trigger button in Git sync settings.
pub fn tree_button_icon() -> Icon {
    Icon::new(Lucide::ListTree).xsmall()
}

#[cfg(test)]
mod tests {
    use super::{CheckState, TargetSelection, TargetTree};
    use crate::shared::model::{DocumentItem, ItemId};

    fn id(byte: u8) -> ItemId {
        ItemId([byte; 16])
    }

    fn ws_node(ws: ItemId, item: ItemId) -> String {
        format!("{}.{}", ws.encode(), item.encode())
    }

    fn sample_docs() -> (ItemId, Vec<DocumentItem>) {
        let ws = id(1);
        let docs = vec![
            DocumentItem {
                resource: id(10),
                title: "Notes".into(),
                kind: refmd_model::KIND_FOLDER.into(),
                parent: None,
                trashed: None,
            },
            DocumentItem {
                resource: id(11),
                title: "Deep".into(),
                kind: refmd_model::KIND_FOLDER.into(),
                parent: Some(id(10)),
                trashed: None,
            },
            DocumentItem {
                resource: id(20),
                title: "Alpha".into(),
                kind: refmd_model::KIND_MARKDOWN.into(),
                parent: Some(id(10)),
                trashed: None,
            },
            DocumentItem {
                resource: id(21),
                title: "Beta".into(),
                kind: refmd_model::KIND_MARKDOWN.into(),
                parent: Some(id(11)),
                trashed: None,
            },
            DocumentItem {
                resource: id(22),
                title: "Root Note".into(),
                kind: refmd_model::KIND_MARKDOWN.into(),
                parent: None,
                trashed: None,
            },
            // Trashed and non-Markdown items must be excluded from the tree.
            DocumentItem {
                resource: id(23),
                title: "Trashed".into(),
                kind: refmd_model::KIND_MARKDOWN.into(),
                parent: None,
                trashed: Some(123),
            },
            DocumentItem {
                resource: id(24),
                title: "Board".into(),
                kind: "org.refmd.canvas/canvas".into(),
                parent: None,
                trashed: None,
            },
        ];
        (ws, docs)
    }

    #[test]
    fn tree_filters_non_markdown_and_handles_tri_state_toggles() {
        let (ws, docs) = sample_docs();
        let tree = TargetTree::from_documents(ws, &docs);

        let f_notes = ws_node(ws, id(10));
        let f_deep = ws_node(ws, id(11));
        let d_alpha = ws_node(ws, id(20));
        let d_beta = ws_node(ws, id(21));
        let d_root = ws_node(ws, id(22));
        let d_trashed = ws_node(ws, id(23));
        let d_canvas = ws_node(ws, id(24));

        assert!(!tree.nodes.contains_key(&d_trashed));
        assert!(!tree.nodes.contains_key(&d_canvas));
        assert_eq!(tree.roots, vec![f_notes.clone(), d_root.clone()]);

        let mut sel = TargetSelection::all();
        assert_eq!(tree.doc_counts(&sel, None), (3, 3));
        assert_eq!(tree.check_state(&sel, &f_notes), CheckState::Checked);

        // Unchecking a nested document expands ancestor folders cleanly.
        tree.toggle(&mut sel, &d_beta);
        assert!(!sel.is_all());
        assert_eq!(tree.check_state(&sel, &d_beta), CheckState::Unchecked);
        assert_eq!(tree.check_state(&sel, &d_alpha), CheckState::Checked);
        assert_eq!(tree.check_state(&sel, &d_root), CheckState::Checked);
        assert_eq!(tree.check_state(&sel, &f_deep), CheckState::Unchecked);
        assert_eq!(tree.check_state(&sel, &f_notes), CheckState::Indeterminate);
        assert_eq!(tree.doc_counts(&sel, None), (2, 3));
        assert_eq!(tree.doc_counts(&sel, Some(&f_notes)), (1, 2));

        // Clicking an indeterminate folder selects the entire folder and promotes back to All.
        tree.toggle(&mut sel, &f_notes);
        assert!(sel.is_all());
        assert_eq!(tree.doc_counts(&sel, None), (3, 3));

        // Starting from empty and checking documents one-by-one promotes folders upward.
        sel = TargetSelection::none();
        assert_eq!(tree.doc_counts(&sel, None), (0, 3));
        tree.toggle(&mut sel, &d_beta);
        assert!(sel.included_folders.contains(&f_deep));
        assert_eq!(tree.check_state(&sel, &f_notes), CheckState::Indeterminate);
        tree.toggle(&mut sel, &d_alpha);
        assert!(sel.included_folders.contains(&f_notes));
        assert!(!sel.included_folders.contains(&f_deep));
        assert_eq!(tree.check_state(&sel, &f_notes), CheckState::Checked);
        assert_eq!(tree.check_state(&sel, &d_root), CheckState::Unchecked);
        tree.toggle(&mut sel, &d_root);
        assert!(sel.is_all());
    }
}
