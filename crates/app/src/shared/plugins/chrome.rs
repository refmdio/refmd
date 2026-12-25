//! What plugins add to the workbench's chrome (docs/plugins.md, sections
//! 6.13, 6.14, and 6.15): status bar items, document headers above Markdown
//! documents, and decorations and folder clicks in the file tree and tabs.

use std::collections::HashMap;
use std::hash::{Hash as _, Hasher as _};

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::icon::PluginIcon;
use super::view::PluginView;
use super::{
    StatusBarItem, document_headers, document_id, enabled, folder_listeners, status_bar_items,
    tree_decorators,
};
use crate::shared::model::ItemId;
use crate::shared::workbench::{Hooks, Workbench};

/// A theme color or parsed hex color for a file tree or tab item (6.15).
#[derive(Clone, Debug, PartialEq)]
pub enum TreeColor {
    Accent,
    Success,
    Warning,
    Danger,
    Muted,
    Hex(Hsla),
}

impl TreeColor {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "accent" => Some(Self::Accent),
            "success" => Some(Self::Success),
            "warning" => Some(Self::Warning),
            "danger" => Some(Self::Danger),
            "muted" => Some(Self::Muted),
            other => crate::shared::theme_values::parse_color(other).map(Self::Hex),
        }
    }

    pub fn resolve(&self, cx: &App) -> Hsla {
        let theme = cx.theme();
        match self {
            Self::Accent => theme.primary,
            Self::Success => theme.success,
            Self::Warning => theme.warning,
            Self::Danger => theme.danger,
            Self::Muted => theme.muted_foreground,
            Self::Hex(color) => *color,
        }
    }
}

/// What a plugin adds to a row of the file tree or a tab (section 6.15).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TreeDecoration {
    pub icon: Option<PluginIcon>,
    pub color: Option<TreeColor>,
    pub badge: Option<String>,
    pub hidden: bool,
}

impl<B: Hooks> Workbench<B> {
    /// Keeps status bar items in sync with enabled plugins and feeds the
    /// active document's text and selection to those that follow it (6.13).
    pub(crate) fn sync_status_items(&mut self, cx: &mut Context<Self>) {
        let Some(host) = self.plugin_host() else {
            self.plugins.status_items.clear();
            self.status_items_sent.clear();
            return;
        };
        let wanted = status_bar_items(&enabled(host.as_ref()));
        if wanted.is_empty() {
            self.plugins.status_items.clear();
            self.status_items_sent.clear();
            return;
        }
        self.plugins.status_items.retain(|(existing, _)| {
            wanted
                .iter()
                .any(|item| item.plugin == existing.plugin && item.id == existing.id)
        });
        self.status_items_sent.retain(|(plugin, id), _| {
            wanted
                .iter()
                .any(|item| &item.plugin == plugin && &item.id == id)
        });
        let any_follows = wanted.iter().any(|item| item.follows_selection);
        let active = any_follows
            .then(|| {
                let editor = self.editor.as_ref()?.read(cx);
                if editor.is_scratch() {
                    return None;
                }
                let doc = document_id(editor.workspace(), editor.resource());
                let body = editor.body().read(cx);
                let text = body.value();
                let range = body.selected_range();
                Some((doc, text, (range.start, range.end)))
            })
            .flatten();
        for item in wanted {
            let exists = self
                .plugins
                .status_items
                .iter()
                .any(|(existing, _)| existing.plugin == item.plugin && existing.id == item.id);
            if !exists {
                let doc = item
                    .follows_selection
                    .then(|| active.as_ref().map(|(doc, _, _)| doc.clone()))
                    .flatten();
                let id = format!("plugin-status-{}-{}", item.plugin, item.id);
                let view = cx.new(|cx| {
                    PluginView::open(
                        host.clone(),
                        item.plugin.clone(),
                        item.id.clone(),
                        "status",
                        doc,
                        id,
                        cx,
                    )
                });
                self.watch_view(&view, cx);
                self.plugins.status_items.push((item, view));
            }
        }
        if !any_follows {
            return;
        }
        if let Some((doc, text, selection)) = active {
            let readable_plugins: std::collections::HashSet<String> = enabled(host.as_ref())
                .into_iter()
                .filter(|info| {
                    info.grants
                        .allows(&refmd_plugins::capability::Capability::ReadDocuments)
                })
                .map(|info| info.id)
                .collect();
            let views: Vec<(StatusBarItem, Entity<PluginView>)> = self.plugins.status_items.clone();
            for (item, view) in views {
                if item.follows_selection {
                    let can_read = readable_plugins.contains(&item.plugin);
                    let key = (item.plugin.clone(), item.id.clone());
                    let unchanged = self.status_items_sent.get(&key).is_some_and(
                        |(prev_doc, prev_text, prev_sel, prev_can_read)| {
                            prev_doc == &doc
                                && *prev_sel == selection
                                && *prev_can_read == can_read
                                && crate::shared::shell::same_shared_str(prev_text, &text)
                        },
                    );
                    if unchanged {
                        continue;
                    }
                    view.update(cx, |view, cx| {
                        view.set_document(Some(doc.clone()), cx);
                        // C10: Only push active document plaintext to ambient
                        // status bar widgets whose plugin holds `documents:read`.
                        if can_read {
                            view.send_text(&text, selection, cx);
                        }
                    });
                    self.status_items_sent
                        .insert(key, (doc.clone(), text.clone(), selection, can_read));
                }
            }
        } else {
            self.status_items_sent.clear();
            let views: Vec<(StatusBarItem, Entity<PluginView>)> = self.plugins.status_items.clone();
            for (item, view) in views {
                if item.follows_selection {
                    view.update(cx, |view, cx| {
                        view.set_document(None, cx);
                    });
                }
            }
        }
    }

    /// Status bar items drawn beside the client's counts and sync state.
    pub(crate) fn render_status_items(&self) -> Vec<AnyElement> {
        self.plugins
            .status_items
            .iter()
            .enumerate()
            .map(|(index, (item, view))| {
                let view_for_click = view.clone();
                let target = item.id.clone();
                div()
                    .id(("plugin-status-item", index))
                    .test_support()
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        view_for_click.update(cx, |view, cx| {
                            view.event(&target, "click", Value::Null, cx);
                        });
                    })
                    .child(view.clone())
                    .into_any_element()
            })
            .collect()
    }

    /// Keeps document header views in sync with open Markdown documents
    /// whose front matter or tags match `when` (section 6.14).
    pub(crate) fn sync_document_headers(&mut self, cx: &mut Context<Self>) {
        let Some(host) = self.plugin_host() else {
            self.plugins.doc_headers.clear();
            self.doc_headers_tags_cache.clear();
            return;
        };
        let offered = document_headers(&enabled(host.as_ref()));
        if offered.is_empty() {
            self.plugins.doc_headers.clear();
            self.doc_headers_tags_cache.clear();
            return;
        }
        let raw_docs: Vec<((ItemId, ItemId), SharedString)> = self
            .editing
            .open
            .iter()
            .filter(|(key, open)| {
                open.view.is_none() && !crate::shared::scratch::is_scratch_workspace(key.1)
            })
            .map(|(&(_, workspace, resource), open)| {
                let text = open.editor.read(cx).body().read(cx).value();
                ((workspace, resource), text)
            })
            .collect();
        self.plugins
            .doc_headers
            .retain(|doc, _| raw_docs.iter().any(|(open, _)| open == doc));
        self.doc_headers_tags_cache
            .retain(|doc, _| raw_docs.iter().any(|(open, _)| open == doc));
        for (doc, text) in raw_docs {
            let tags = match self.doc_headers_tags_cache.get(&doc) {
                Some((cached_text, cached_tags))
                    if crate::shared::shell::same_shared_str(cached_text, &text) =>
                {
                    cached_tags.clone()
                }
                _ => {
                    let extracted = crate::shared::tags::extract_markdown_tags(&text);
                    self.doc_headers_tags_cache
                        .insert(doc, (text.clone(), extracted.clone()));
                    extracted
                }
            };
            let matching: Vec<(String, String)> = offered
                .iter()
                .filter(|header| {
                    header
                        .when
                        .as_ref()
                        .is_none_or(|when| when.matches(&text, &tags))
                })
                .map(|header| (header.plugin.clone(), header.id.clone()))
                .collect();
            let entry = self.plugins.doc_headers.entry(doc).or_default();
            entry.retain(|(plugin, id, _)| {
                matching
                    .iter()
                    .any(|(m_plugin, m_id)| m_plugin == plugin && m_id == id)
            });
            let mut created = Vec::new();
            for (plugin, id) in matching {
                let exists = entry
                    .iter()
                    .any(|(e_plugin, e_id, _)| e_plugin == &plugin && e_id == &id);
                if !exists {
                    let elem = format!("plugin-header-{plugin}-{id}");
                    let view = cx.new(|cx| {
                        PluginView::open(
                            host.clone(),
                            plugin.clone(),
                            id.clone(),
                            "header",
                            Some(document_id(doc.0, doc.1)),
                            elem,
                            cx,
                        )
                    });
                    created.push((plugin, id, view));
                }
            }
            for (plugin, id, view) in created {
                self.watch_view(&view, cx);
                self.plugins
                    .doc_headers
                    .entry(doc)
                    .or_default()
                    .push((plugin, id, view));
            }
        }
    }

    /// Document header views for a Markdown document.
    pub(crate) fn render_document_headers(&self, document: (ItemId, ItemId)) -> Vec<AnyElement> {
        self.plugins
            .doc_headers
            .get(&document)
            .map(|headers| {
                headers
                    .iter()
                    .map(|(_, _, view)| div().w_full().child(view.clone()).into_any_element())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Asks tree-decorating plugins for icons, colors, badges, and hidden
    /// flags when the file tree or open tabs change (section 6.15).
    pub(crate) fn sync_tree_decorations(&mut self, cx: &mut Context<Self>) {
        let Some(host) = self.plugin_host() else {
            if !self.plugins.tree_decorations.is_empty() {
                self.plugins.tree_decorations.clear();
                self.tree_decorations_gen = self.tree_decorations_gen.wrapping_add(1);
            }
            return;
        };
        let decorators = tree_decorators(&enabled(host.as_ref()));
        if decorators.is_empty() {
            if !self.plugins.tree_decorations.is_empty() {
                self.plugins.tree_decorations.clear();
                self.tree_decorations_gen = self.tree_decorations_gen.wrapping_add(1);
            }
            return;
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        decorators.hash(&mut hasher);
        self.workspace.hash(&mut hasher);
        self.documents.len().hash(&mut hasher);
        for doc in &self.documents {
            doc.resource.hash(&mut hasher);
        }
        for (_, _, tab) in self.editing.layout.tabs() {
            if let Some(doc) = tab.document() {
                doc.hash(&mut hasher);
            }
        }
        let key = hasher.finish();
        if self.plugins.tree_decorations_key == key {
            return;
        }
        self.plugins.tree_decorations_key = key;
        let mut items: Vec<String> = Vec::with_capacity(self.documents.len());
        let mut seen_pairs: std::collections::HashSet<(ItemId, ItemId)> =
            std::collections::HashSet::with_capacity(self.documents.len());
        if let Some(workspace) = self.workspace {
            for doc in &self.documents {
                if seen_pairs.insert((workspace, doc.resource)) {
                    items.push(document_id(workspace, doc.resource));
                }
            }
        }
        for (_, _, tab) in self.editing.layout.tabs() {
            if let Some((workspace, resource)) = tab.document()
                && seen_pairs.insert((workspace, resource))
            {
                items.push(document_id(workspace, resource));
            }
        }
        let workspace = self.workspace.map(|ws| ws.encode());
        // C10: `tree.decorate` runs automatically for every document in the
        // workspace; mark document IDs `DATA_ONLY` so plugins without
        // `documents:read` can read plugin data (`data.get`) without gaining
        // implicit plaintext `document.get` / `attachments.*` reads.
        let mut context: Vec<String> = items
            .iter()
            .map(|id| format!("{}{id}", super::DATA_ONLY))
            .collect();
        if let Some(ws) = &workspace {
            context.push(ws.clone());
        }
        let params = json!({ "items": items, "workspace": workspace });
        let replies: Vec<_> = decorators
            .into_iter()
            .map(|plugin| {
                host.request(
                    &plugin,
                    "tree.decorate",
                    params.clone(),
                    context.clone(),
                    cx,
                )
            })
            .collect();
        cx.spawn(async move |this, cx| {
            let mut merged: HashMap<String, TreeDecoration> = HashMap::new();
            for reply in replies {
                let Ok(answer) = reply.await else {
                    continue;
                };
                let Some(entries) = answer["items"].as_array() else {
                    continue;
                };
                for entry in entries {
                    let Some(item) = entry["item"].as_str() else {
                        continue;
                    };
                    let dec = merged.entry(item.to_owned()).or_default();
                    if dec.icon.is_none() && entry.get("icon").is_some_and(|icon| !icon.is_null()) {
                        dec.icon = Some(PluginIcon::parse(&entry["icon"]));
                    }
                    if dec.color.is_none()
                        && let Some(color) = entry["color"].as_str().and_then(TreeColor::parse)
                    {
                        dec.color = Some(color);
                    }
                    if dec.badge.is_none()
                        && let Some(badge) = entry["badge"].as_str()
                        && !badge.is_empty()
                    {
                        dec.badge = Some(badge.chars().take(16).collect());
                    }
                    if entry["hidden"] == Value::Bool(true) {
                        dec.hidden = true;
                    }
                }
            }
            this.update(cx, |this, cx| {
                if this.plugins.tree_decorations_key == key {
                    this.plugins.tree_decorations = merged;
                    this.tree_decorations_gen = this.tree_decorations_gen.wrapping_add(1);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// The decoration plugins returned for a document or folder, if any.
    pub(crate) fn tree_decoration(
        &self,
        workspace: ItemId,
        resource: ItemId,
    ) -> Option<&TreeDecoration> {
        self.plugins
            .tree_decorations
            .get(&document_id(workspace, resource))
    }

    /// Tells plugins that listen for folder clicks (`folder.opened`, 6.15).
    pub(crate) fn notify_folder_opened(
        &mut self,
        workspace: ItemId,
        folder: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.plugin_host() else {
            return;
        };
        let listeners = folder_listeners(&enabled(host.as_ref()));
        if listeners.is_empty() {
            return;
        }
        let folder_id = document_id(workspace, folder);
        let ws = workspace.encode();
        let params = json!({
            "event": "folder.opened",
            "folder": folder_id,
            "workspace": ws,
        });
        let context = vec![ws, folder_id];
        for plugin in listeners {
            let reply = host.request(&plugin, "event", params.clone(), context.clone(), cx);
            cx.spawn_in(window, async move |this, cx| {
                let _ = reply.await;
                this.update_in(cx, |this, window, cx| {
                    this.after_plugin_request(window, cx);
                })
                .ok();
            })
            .detach();
        }
    }
}
