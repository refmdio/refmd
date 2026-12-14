//! Workspace folder/note path resolution, Daily Notes lookup, and template
//! discovery.

use super::dates::{DailyNotesConfig, TemplatesConfig};
use crate::shared::model::{DocumentItem, ItemId};

fn normalize_path(raw: &str) -> String {
    raw.trim()
        .trim_matches('/')
        .split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

/// Builds the full slash-separated path of `id` inside `documents` (e.g.
/// `"Templates/Meetings/Standup"`).
pub fn document_path(documents: &[DocumentItem], id: ItemId) -> String {
    let mut segments = Vec::new();
    let mut current = Some(id);
    for _ in 0..32 {
        let Some(cur_id) = current else {
            break;
        };
        let Some(doc) = documents.iter().find(|d| d.resource == cur_id) else {
            break;
        };
        segments.push(doc.title.trim().to_owned());
        current = doc.parent;
    }
    segments.reverse();
    segments.join("/")
}

/// Returns whether `parent` is `ancestor` or a nested descendant of `ancestor`.
pub fn is_descendant_of(
    documents: &[DocumentItem],
    mut parent: Option<ItemId>,
    ancestor: ItemId,
) -> bool {
    for _ in 0..32 {
        let Some(p) = parent else {
            return false;
        };
        if p == ancestor {
            return true;
        }
        parent = documents
            .iter()
            .find(|d| d.resource == p)
            .and_then(|d| d.parent);
    }
    false
}

/// Returns all folders in `documents` sorted by their full path.
pub fn all_folder_paths(documents: &[DocumentItem]) -> Vec<(ItemId, String)> {
    let mut out: Vec<(ItemId, String)> = documents
        .iter()
        .filter(|d| d.is_folder())
        .map(|d| (d.resource, document_path(documents, d.resource)))
        .filter(|(_, p)| !p.is_empty())
        .collect();
    out.sort_by_key(|a| a.1.to_lowercase());
    out
}

/// Returns all Markdown notes in `documents` sorted by their full path.
pub fn all_note_paths(documents: &[DocumentItem]) -> Vec<(ItemId, String)> {
    let mut out: Vec<(ItemId, String)> = documents
        .iter()
        .filter(|d| !d.is_folder() && d.kind == refmd_model::KIND_MARKDOWN)
        .map(|d| (d.resource, document_path(documents, d.resource)))
        .filter(|(_, p)| !p.is_empty())
        .collect();
    out.sort_by_key(|a| a.1.to_lowercase());
    out
}

/// Resolves a folder by slash-separated path (case-insensitive).
pub fn resolve_folder_by_path(documents: &[DocumentItem], path: &str) -> Option<ItemId> {
    let needle = normalize_path(path).to_lowercase();
    if needle.is_empty() {
        return None;
    }
    documents.iter().find_map(|doc| {
        if !doc.is_folder() {
            return None;
        }
        (normalize_path(&document_path(documents, doc.resource)).to_lowercase() == needle)
            .then_some(doc.resource)
    })
}

/// Resolves a Markdown note by full path (with optional `.md` suffix stripped,
/// case-insensitive) or bare title fallback.
pub fn resolve_note_by_path(documents: &[DocumentItem], path: &str) -> Option<ItemId> {
    let cleaned = normalize_path(path);
    let stripped = cleaned
        .strip_suffix(".md")
        .or_else(|| cleaned.strip_suffix(".MD"))
        .unwrap_or(&cleaned);
    let needle = stripped.to_lowercase();
    if needle.is_empty() {
        return None;
    }
    if let Some(exact) = documents.iter().find(|doc| {
        !doc.is_folder()
            && normalize_path(&document_path(documents, doc.resource)).to_lowercase() == needle
    }) {
        return Some(exact.resource);
    }
    if !needle.contains('/') {
        return documents
            .iter()
            .find(|doc| !doc.is_folder() && doc.title.trim().to_lowercase() == needle)
            .map(|doc| doc.resource);
    }
    None
}

/// Finds the folder where daily notes should be created/looked up, honoring
/// `config.folder` first and falling back to the conventional `Daily` / `デイリー`
/// folder when left empty.
pub fn find_daily_folder_with_config(
    documents: &[DocumentItem],
    config: &DailyNotesConfig,
) -> Option<ItemId> {
    if !config.folder.trim().is_empty() {
        return resolve_folder_by_path(documents, &config.folder);
    }
    find_daily_folder(documents)
}

/// Finds a dedicated daily-notes folder (`Daily`, `Daily Notes`, `デイリー`, `デイリーノート`).
pub fn find_daily_folder(documents: &[DocumentItem]) -> Option<ItemId> {
    documents.iter().find_map(|doc| {
        if !doc.is_folder() {
            return None;
        }
        let lower = doc.title.trim().to_ascii_lowercase();
        matches!(
            lower.as_str(),
            "daily" | "daily notes" | "daily-notes" | "デイリー" | "デイリーノート"
        )
        .then_some(doc.resource)
    })
}

/// Finds an existing daily note for `date_title`, preferring the configured
/// (or conventional) daily folder.
pub fn find_daily_note_with_config(
    documents: &[DocumentItem],
    date_title: &str,
    config: &DailyNotesConfig,
) -> Option<ItemId> {
    let daily_folder = find_daily_folder_with_config(documents, config);
    if let Some(folder) = daily_folder
        && let Some(doc) = documents.iter().find(|doc| {
            !doc.is_folder() && doc.parent == Some(folder) && doc.title.trim() == date_title
        })
    {
        return Some(doc.resource);
    }
    documents
        .iter()
        .find(|doc| !doc.is_folder() && doc.title.trim() == date_title)
        .map(|doc| doc.resource)
}

/// Finds the template folders for `templates_config` (explicit path if set,
/// otherwise conventional `Templates` / `Template` / `テンプレート` folders).
fn resolve_template_folders(
    documents: &[DocumentItem],
    templates_config: &TemplatesConfig,
) -> Vec<ItemId> {
    if !templates_config.folder.trim().is_empty() {
        return resolve_folder_by_path(documents, &templates_config.folder)
            .into_iter()
            .collect();
    }
    documents
        .iter()
        .filter(|doc| {
            doc.is_folder()
                && matches!(
                    doc.title.trim().to_ascii_lowercase().as_str(),
                    "templates" | "template" | "テンプレート"
                )
        })
        .map(|doc| doc.resource)
        .collect()
}

/// Lists candidate template notes for the template picker, recursively
/// including notes in subfolders of the configured (or conventional) template
/// folder. Returns `(resource, display_label)` sorted by label.
pub fn list_templates(
    documents: &[DocumentItem],
    templates_config: &TemplatesConfig,
) -> Vec<(ItemId, String)> {
    let folders = resolve_template_folders(documents, templates_config);
    if !folders.is_empty() {
        let mut in_folder: Vec<(ItemId, String)> = documents
            .iter()
            .filter(|doc| {
                !doc.is_folder()
                    && doc.kind == refmd_model::KIND_MARKDOWN
                    && folders
                        .iter()
                        .any(|&folder| is_descendant_of(documents, doc.parent, folder))
            })
            .map(|doc| {
                let full = document_path(documents, doc.resource);
                let label = folders
                    .iter()
                    .find(|&&f| is_descendant_of(documents, doc.parent, f))
                    .map(|&f| {
                        let prefix = format!("{}/", document_path(documents, f));
                        full.strip_prefix(&prefix).unwrap_or(&full).to_owned()
                    })
                    .unwrap_or(full);
                (doc.resource, label)
            })
            .collect();
        in_folder.sort_by_key(|a| a.1.to_lowercase());
        if !in_folder.is_empty() || !templates_config.folder.trim().is_empty() {
            return in_folder;
        }
    }
    all_note_paths(documents)
}

/// Finds the daily-note template, honoring `daily_config.template` first and
/// falling back to a note containing `daily` / `デイリー` inside the templates
/// folder (including subfolders).
pub fn find_daily_template_with_config(
    documents: &[DocumentItem],
    daily_config: &DailyNotesConfig,
    templates_config: &TemplatesConfig,
) -> Option<ItemId> {
    if !daily_config.template.trim().is_empty() {
        return resolve_note_by_path(documents, &daily_config.template);
    }
    let folders = resolve_template_folders(documents, templates_config);
    if folders.is_empty() {
        return None;
    }
    documents.iter().find_map(|doc| {
        if doc.is_folder() {
            return None;
        }
        let in_templates = folders
            .iter()
            .any(|&folder| is_descendant_of(documents, doc.parent, folder));
        if !in_templates {
            return None;
        }
        let lower = doc.title.trim().to_ascii_lowercase();
        (lower.contains("daily") || lower.contains("デイリー")).then_some(doc.resource)
    })
}

