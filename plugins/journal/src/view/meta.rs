//! Persistent collaborative metadata stored beside the journal's Markdown in
//! `type_document` plugin data.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use crate::entries::Entry;

use super::state::{ContentType, Tab};

/// One reply attached to a journal entry, stored in `type_document` plugin data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub id: String,
    pub author: Option<String>,
    pub date: String,
    pub time: String,
    pub text: String,
}

impl Reply {
    pub fn from_json(value: &Value) -> Option<Self> {
        let id = value["id"].as_str()?.to_owned();
        let text = value["text"].as_str()?.to_owned();
        if id.is_empty() || text.trim().is_empty() {
            return None;
        }
        Some(Self {
            id,
            author: value["author"]
                .as_str()
                .filter(|a| !a.trim().is_empty())
                .map(str::to_owned),
            date: value["date"].as_str().unwrap_or_default().to_owned(),
            time: value["time"].as_str().unwrap_or_default().to_owned(),
            text,
        })
    }

    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "author": self.author,
            "date": self.date,
            "time": self.time,
            "text": self.text,
        })
    }
}

/// A deleted journal entry held in the Recycle Bin (Trash) for restore/purge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashedEntry {
    pub id: String,
    pub date: String,
    pub time: String,
    pub text: String,
    pub author: Option<String>,
    pub replies: Vec<Reply>,
    pub deleted_at: String,
}

impl TrashedEntry {
    pub fn from_json(value: &Value) -> Option<Self> {
        let id = value["id"].as_str()?.to_owned();
        let date = value["date"].as_str()?.to_owned();
        let time = value["time"].as_str()?.to_owned();
        let text = value["text"].as_str()?.to_owned();
        if id.is_empty() || text.trim().is_empty() {
            return None;
        }
        let replies: Vec<Reply> = value["replies"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Reply::from_json)
            .collect();
        Some(Self {
            id,
            date,
            time,
            text,
            author: value["author"]
                .as_str()
                .filter(|a| !a.trim().is_empty())
                .map(str::to_owned),
            replies,
            deleted_at: value["deleted_at"].as_str().unwrap_or_default().to_owned(),
        })
    }

    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "date": self.date,
            "time": self.time,
            "text": self.text,
            "author": self.author,
            "replies": self.replies.iter().map(Reply::to_json).collect::<Vec<_>>(),
            "deleted_at": self.deleted_at,
        })
    }
}

/// A named saved filter query shown in the left sidebar and compact drawer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedQuery {
    pub id: String,
    pub name: String,
    pub search: String,
    pub tag: Option<String>,
    pub content_type: ContentType,
    pub tab: Tab,
    pub sort_asc: bool,
}

impl SavedQuery {
    pub fn from_json(value: &Value) -> Option<Self> {
        let id = value["id"].as_str()?.to_owned();
        let name = value["name"].as_str()?.trim().to_owned();
        if id.is_empty() || name.is_empty() {
            return None;
        }
        Some(Self {
            id,
            name,
            search: value["search"].as_str().unwrap_or_default().to_owned(),
            tag: value["tag"]
                .as_str()
                .filter(|t| !t.trim().is_empty())
                .map(str::to_owned),
            content_type: ContentType::parse(value["content_type"].as_str().unwrap_or("any")),
            tab: Tab::parse(value["tab"].as_str().unwrap_or("all")),
            sort_asc: value["sort_asc"].as_bool().unwrap_or(false),
        })
    }

    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "search": self.search,
            "tag": self.tag,
            "content_type": self.content_type.as_str(),
            "tab": self.tab.as_str(),
            "sort_asc": self.sort_asc,
        })
    }
}

/// Collaborative metadata stored beside the journal's Markdown in
/// `type_document` plugin data.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Meta {
    pub authors: BTreeMap<String, String>,
    pub replies: BTreeMap<String, Vec<Reply>>,
    pub pinned: BTreeSet<String>,
    pub pinned_tags: BTreeSet<String>,
    pub archived: BTreeSet<String>,
    pub trashed: Vec<TrashedEntry>,
    pub queries: Vec<SavedQuery>,
}

impl Meta {
    pub fn from_json(value: &Value) -> Self {
        let mut meta = Self::default();
        if let Some(authors) = value["authors"].as_object() {
            for (id, name) in authors {
                if let Some(name) = name.as_str().filter(|n| !n.trim().is_empty()) {
                    meta.authors.insert(id.clone(), name.to_owned());
                }
            }
        }
        if let Some(replies) = value["replies"].as_object() {
            for (id, list) in replies {
                let parsed: Vec<Reply> = list
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Reply::from_json)
                    .collect();
                if !parsed.is_empty() {
                    meta.replies.insert(id.clone(), parsed);
                }
            }
        }
        if let Some(pinned) = value["pinned"].as_array() {
            for id in pinned.iter().filter_map(Value::as_str) {
                if !id.is_empty() {
                    meta.pinned.insert(id.to_owned());
                }
            }
        }
        if let Some(pinned_tags) = value["pinned_tags"].as_array() {
            for tag in pinned_tags.iter().filter_map(Value::as_str) {
                if !tag.is_empty() {
                    meta.pinned_tags.insert(tag.to_owned());
                }
            }
        }
        if let Some(archived) = value["archived"].as_array() {
            for id in archived.iter().filter_map(Value::as_str) {
                if !id.is_empty() {
                    meta.archived.insert(id.to_owned());
                }
            }
        }
        if let Some(trashed) = value["trashed"].as_array() {
            meta.trashed = trashed.iter().filter_map(TrashedEntry::from_json).collect();
        }
        if let Some(queries) = value["queries"].as_array() {
            meta.queries = queries.iter().filter_map(SavedQuery::from_json).collect();
        }
        meta
    }

    pub fn to_json(&self) -> Value {
        let replies: BTreeMap<&String, Vec<Value>> = self
            .replies
            .iter()
            .filter(|(_, list)| !list.is_empty())
            .map(|(id, list)| (id, list.iter().map(Reply::to_json).collect()))
            .collect();
        let pinned: Vec<&String> = self.pinned.iter().collect();
        let pinned_tags: Vec<&String> = self.pinned_tags.iter().collect();
        let archived: Vec<&String> = self.archived.iter().collect();
        let trashed: Vec<Value> = self.trashed.iter().map(TrashedEntry::to_json).collect();
        let queries: Vec<Value> = self.queries.iter().map(SavedQuery::to_json).collect();
        json!({
            "authors": self.authors,
            "replies": replies,
            "pinned": pinned,
            "pinned_tags": pinned_tags,
            "archived": archived,
            "trashed": trashed,
            "queries": queries,
        })
    }

    pub fn show_authors(&self, current_author: Option<&str>) -> bool {
        let mut first: Option<&str> = None;
        for author in self.authors.values() {
            if let Some(current) = current_author
                && author != current
            {
                return true;
            }
            match first {
                None => first = Some(author.as_str()),
                Some(prev) if prev != author => return true,
                _ => {}
            }
        }
        false
    }

    pub fn rename_entry(&mut self, old_id: &str, new_id: &str) {
        if old_id == new_id {
            return;
        }
        if let Some(author) = self.authors.remove(old_id) {
            self.authors.insert(new_id.to_owned(), author);
        }
        if let Some(replies) = self.replies.remove(old_id) {
            self.replies
                .entry(new_id.to_owned())
                .or_default()
                .extend(replies);
        }
        if self.pinned.remove(old_id) {
            self.pinned.insert(new_id.to_owned());
        }
        if self.archived.remove(old_id) {
            self.archived.insert(new_id.to_owned());
        }
    }

    pub fn remove_entry(&mut self, id: &str) {
        self.authors.remove(id);
        self.replies.remove(id);
        self.pinned.remove(id);
        self.archived.remove(id);
    }

    /// Re-attaches orphaned metadata IDs (e.g. after an entry's text was edited
    /// directly in Markdown) when an unmatched metadata key shares a unique
    /// `YYYY-MM-DDTHH:MM` timestamp prefix with exactly one unmatched live entry.
    pub fn reconcile_for_entries(&mut self, live_entries: &[&Entry]) -> bool {
        let live_ids: BTreeSet<&str> = live_entries.iter().map(|e| e.id.as_str()).collect();
        let mut all_meta_ids: BTreeSet<String> = BTreeSet::new();
        all_meta_ids.extend(self.authors.keys().cloned());
        all_meta_ids.extend(self.replies.keys().cloned());
        all_meta_ids.extend(self.pinned.iter().cloned());
        all_meta_ids.extend(self.archived.iter().cloned());

        let orphans: Vec<String> = all_meta_ids
            .iter()
            .filter(|id| !live_ids.contains(id.as_str()))
            .cloned()
            .collect();
        if orphans.is_empty() {
            return false;
        }
        let unmatched_entries: Vec<&Entry> = live_entries
            .iter()
            .copied()
            .filter(|e| !all_meta_ids.contains(&e.id))
            .collect();
        if unmatched_entries.is_empty() {
            return false;
        }
        let mut orphans_by_prefix: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for old_id in &orphans {
            if let Some(prefix) = old_id.get(..16) {
                orphans_by_prefix
                    .entry(prefix)
                    .or_default()
                    .push(old_id.as_str());
            }
        }
        let mut entries_by_prefix: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for entry in &unmatched_entries {
            if let Some(prefix) = entry.id.get(..16) {
                entries_by_prefix
                    .entry(prefix)
                    .or_default()
                    .push(entry.id.as_str());
            }
        }
        let mut remaps: Vec<(String, String)> = Vec::new();
        for (prefix, old_ids) in orphans_by_prefix {
            if old_ids.len() == 1
                && let Some(new_ids) = entries_by_prefix.get(prefix)
                && new_ids.len() == 1
            {
                remaps.push((old_ids[0].to_owned(), new_ids[0].to_owned()));
            }
        }
        if remaps.is_empty() {
            return false;
        }
        for (old_id, new_id) in remaps {
            self.rename_entry(&old_id, &new_id);
        }
        true
    }
}
