//! Importing Markdown files and folders, including folders of notes with
//! wiki links and embedded files, and
//! exporting documents and folders as Markdown files (requirement F-HIST-3).
//!
//! Both work on trees of files named by their paths, so that the desktop
//! reads and writes directories ([`disk`]), the command line does the same,
//! and the web client reads what the user picked and offers an archive to
//! download. An export is plaintext and only ever an explicit action.
//!
//! Import makes a document of each Markdown file and a folder of each
//! directory on the way to one. Links between the files become links between
//! the documents (`refmd://items/{workspace}/{item}`), wiki links included,
//! and files that documents embed or link to are encrypted as attachments
//! referenced by their relative path (`./attachments/<name>`). Tags in YAML
//! front matter or written as `#tag` become the documents' tags. Export keeps
//! those `./attachments/<name>` paths intact and writes each document's
//! attachments into an `attachments` directory beside that document.

use std::collections::{BTreeMap, BTreeSet};

use base64ct::{Base64UrlUnpadded, Encoding};
use refmd_protocol::wire::{Id, Timestamp};
use serde::{Deserialize, Serialize};

use crate::document::{KIND_FOLDER, KIND_MARKDOWN};
use crate::plugins::DataPlace;
use crate::queries::DocumentSummary;
use crate::{Engine, Error};

#[cfg(not(target_arch = "wasm32"))]
pub mod disk;
pub(crate) mod markdown;
pub mod zip;

use markdown::{
    Link, front_matter_aliases, inline_tags, percent_decode, percent_encode_path, rewrite_links,
    split_front_matter, take_front_matter_tags,
};

/// The directory an export writes attachments to.
pub(crate) const ATTACHMENTS: &str = "attachments";

/// Metadata manifest emitted by [`Engine::export_backup`] and automatically
/// restored by [`Engine::import_tree`] when present.
pub(crate) const BACKUP_MANIFEST: &str = "refmd-backup.json";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct BackupManifest {
    version: u32,
    #[serde(default)]
    documents: Vec<BackupDocument>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct BackupDocument {
    path: String,
    title: String,
    kind: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    comments: Vec<BackupThread>,
    #[serde(default)]
    plugin_data: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct BackupThread {
    #[serde(default)]
    resolved: bool,
    #[serde(default)]
    range: Option<(usize, usize)>,
    #[serde(default)]
    messages: Vec<String>,
}

/// A file of a tree: its path within the tree, by segments, and its bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeFile {
    pub path: Vec<String>,
    pub bytes: Vec<u8>,
}

/// Where an import reads its files.
pub trait TreeSource {
    /// The paths of the files to consider, without hidden entries.
    fn paths(&mut self) -> Vec<Vec<String>>;
    /// The bytes of a listed file.
    fn read(&mut self, path: &[String]) -> Result<Vec<u8>, String>;
    /// Entries left out while listing, with the reason.
    fn skipped(&mut self) -> Vec<(String, String)> {
        Vec::new()
    }
}

/// A tree held in memory, such as files a user picked in a browser.
#[derive(Clone, Debug, Default)]
pub struct MemoryTree {
    pub files: Vec<TreeFile>,
}

impl TreeSource for MemoryTree {
    fn paths(&mut self) -> Vec<Vec<String>> {
        self.files
            .iter()
            .filter(|file| !file.path.iter().any(|segment| is_hidden(segment)))
            .map(|file| file.path.clone())
            .collect()
    }

    fn read(&mut self, path: &[String]) -> Result<Vec<u8>, String> {
        self.files
            .iter()
            .find(|file| file.path == path)
            .map(|file| file.bytes.clone())
            .ok_or_else(|| "missing".to_owned())
    }
}

/// What an import did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportSummary {
    /// The titles of the documents written, in the order of their paths.
    pub documents: Vec<String>,
    pub folders: usize,
    pub attachments: usize,
    /// Paths left out, with the reason.
    pub skipped: Vec<(String, String)>,
    /// Links that did not match any note or file (`(source_path, target)`).
    pub unresolved_links: Vec<(String, String)>,
}

/// What an export produced.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Export {
    pub files: Vec<TreeFile>,
    /// Titles of resources that are not Markdown documents, which are left
    /// out.
    pub skipped: Vec<String>,
    /// Attachments whose data this device has not downloaded; their links
    /// are left as they are.
    pub missing_attachments: usize,
}

/// A file name for a title that is valid on every platform: characters that
/// file systems reserve become `_`, trailing dots and spaces are removed,
/// and names Windows reserves for devices, with any extension, get `_`
/// before the extension.
pub fn file_name(title: &str) -> String {
    refmd_model::sanitize_file_name(title, "Untitled")
}

/// Picks `name`, or `name (2)`, `name (3)`, ..., so that names within one
/// directory differ regardless of case.
pub fn unique(name: String, used: &mut BTreeSet<String>) -> String {
    unique_file(name, "", used)
}

/// Like [`unique`] for a file name with an extension, such as `md`, which
/// stays at the end: `Plan.md`, `Plan (2).md`.
pub(crate) fn unique_file(stem: String, extension: &str, used: &mut BTreeSet<String>) -> String {
    let dot = if extension.is_empty() { "" } else { "." };
    let mut candidate = format!("{stem}{dot}{extension}");
    let mut counter = 2;
    while !used.insert(candidate.to_lowercase()) {
        candidate = format!("{stem} ({counter}){dot}{extension}");
        counter += 1;
    }
    candidate
}

/// Whether a file name is Markdown, by its extension.
pub fn is_markdown(name: &str) -> bool {
    extension(name).is_some_and(|extension| {
        extension.eq_ignore_ascii_case("md") || extension.eq_ignore_ascii_case("markdown")
    })
}

/// Whether a file name is a ZIP archive, by its extension.
pub fn is_zip(name: &str) -> bool {
    extension(name).is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
}

/// Whether a directory entry is hidden, such as an editor's settings.
pub(crate) fn is_hidden(name: &str) -> bool {
    name.starts_with('.')
}

fn extension(name: &str) -> Option<&str> {
    name.rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty())
        .map(|(_, extension)| extension)
}

fn stem(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => name,
    }
}

fn display(path: &[String]) -> String {
    path.join("/")
}

fn key(path: &[String]) -> String {
    path.join("/").to_lowercase()
}

/// Joins a relative path to a directory, resolving `.` and `..`; `None` if it
/// leaves the tree.
fn join(directory: &[String], relative: &str) -> Option<Vec<String>> {
    let mut path: Vec<String> = if relative.starts_with('/') {
        Vec::new()
    } else {
        directory.to_vec()
    };
    for segment in relative.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                path.pop()?;
            }
            segment => path.push(segment.to_owned()),
        }
    }
    Some(path)
}

/// The Markdown files and other files of an import, for resolving links.
struct Index {
    /// Documents by their path without the extension, lowercase.
    by_path: BTreeMap<String, Id>,
    /// Documents by their name without the extension, lowercase.
    by_name: BTreeMap<String, Vec<(Vec<String>, Id)>>,
    /// Documents by YAML front matter aliases, lowercase.
    by_alias: BTreeMap<String, Vec<(Vec<String>, Id)>>,
    /// Other files by their path, lowercase.
    files: BTreeMap<String, Vec<String>>,
    /// Other files by their name, lowercase.
    file_names: BTreeMap<String, Vec<Vec<String>>>,
}

impl Index {
    fn note(&self, directory: &[String], target: &str) -> Option<Id> {
        let stripped = target
            .strip_suffix(".markdown")
            .or_else(|| target.strip_suffix(".md"))
            .or_else(|| target.strip_suffix(".MD"))
            .or_else(|| target.strip_suffix(".MARKDOWN"))
            .unwrap_or(target);
        let lower = stripped.to_lowercase();
        if stripped.contains('/') {
            let relative = join(directory, stripped).map(|path| key(&path));
            return relative
                .and_then(|path| self.by_path.get(&path).copied())
                .or_else(|| self.by_path.get(&lower).copied())
                .or_else(|| {
                    let suffix = format!("/{lower}");
                    self.by_path
                        .iter()
                        .find(|(path, _)| path.ends_with(&suffix))
                        .map(|(_, id)| *id)
                });
        }
        if let Some(candidates) = self.by_name.get(&lower) {
            // The nearest of several with the same name: in the same directory
            // first.
            return candidates
                .iter()
                .find(|(path, _)| path.len() > 1 && path[..path.len() - 1] == *directory)
                .or_else(|| {
                    candidates
                        .iter()
                        .find(|(path, _)| path.len() == 1 && directory.is_empty())
                })
                .or_else(|| candidates.first())
                .map(|(_, id)| *id);
        }
        let aliases = self.by_alias.get(&lower)?;
        aliases
            .iter()
            .find(|(path, _)| path.len() > 1 && path[..path.len() - 1] == *directory)
            .or_else(|| {
                aliases
                    .iter()
                    .find(|(path, _)| path.len() == 1 && directory.is_empty())
            })
            .or_else(|| aliases.first())
            .map(|(_, id)| *id)
    }

    fn file(&self, directory: &[String], target: &str) -> Option<Vec<String>> {
        if let Some(path) = join(directory, target)
            && let Some(found) = self.files.get(&key(&path))
        {
            return Some(found.clone());
        }
        if let Some(found) = self.files.get(&target.to_lowercase()) {
            return Some(found.clone());
        }
        let name = target.rsplit('/').next().unwrap_or(target).to_lowercase();
        let candidates = self.file_names.get(&name)?;
        candidates
            .iter()
            .find(|path| path[..path.len() - 1] == *directory)
            .or_else(|| candidates.first())
            .cloned()
    }
}

/// The prefix of links to documents and folders:
/// `refmd://items/{workspace}/{item}`, with both identifiers in base64url.
pub(crate) const ITEM_LINK_PREFIX: &str = "refmd://items/";

/// The link to a document or folder.
pub(crate) fn item_link(workspace: Id, item: Id) -> String {
    format!(
        "{ITEM_LINK_PREFIX}{}/{}",
        Base64UrlUnpadded::encode_string(&workspace.0),
        Base64UrlUnpadded::encode_string(&item.0)
    )
}

/// The workspace and item a link names, ignoring any `#fragment`.
pub(crate) fn item_reference(url: &str) -> Option<(Id, Id)> {
    let head = url.get(..ITEM_LINK_PREFIX.len())?;
    if !head.eq_ignore_ascii_case(ITEM_LINK_PREFIX) {
        return None;
    }
    let rest = url[ITEM_LINK_PREFIX.len()..].split(['#', '?']).next()?;
    let (workspace, item) = rest.split_once('/')?;
    let decode = |text: &str| -> Option<Id> {
        Some(Id(Base64UrlUnpadded::decode_vec(text)
            .ok()?
            .try_into()
            .ok()?))
    };
    Some((decode(workspace)?, decode(item)?))
}

fn has_scheme(url: &str) -> bool {
    url.split_once(':').is_some_and(|(scheme, _)| {
        !scheme.is_empty()
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
            && scheme.len() > 1
    })
}

struct BackupPluginRestoreContext<'a> {
    workspace: Id,
    others: &'a [Vec<String>],
    backup_by_path: &'a BTreeMap<String, BackupDocument>,
    overwrite: bool,
    created: Timestamp,
}

fn index_existing_markdown_docs(existing_docs: &[DocumentSummary], index: &mut Index) {
    let by_id: BTreeMap<Id, &DocumentSummary> = existing_docs
        .iter()
        .map(|item| (item.resource, item))
        .collect();
    for item in existing_docs {
        if item.kind != KIND_MARKDOWN {
            continue;
        }
        let mut segments = vec![item.title.clone()];
        let mut cursor = item.parent;
        let mut depth = 0;
        while let Some(parent_id) = cursor {
            if depth > 64 {
                break;
            }
            depth += 1;
            if let Some(parent_item) = by_id.get(&parent_id) {
                segments.push(parent_item.title.clone());
                cursor = parent_item.parent;
            } else {
                break;
            }
        }
        segments.reverse();
        index.by_path.entry(key(&segments)).or_insert(item.resource);
        let name_entries = index.by_name.entry(item.title.to_lowercase()).or_default();
        if !name_entries.iter().any(|(_, id)| *id == item.resource) {
            name_entries.push((segments, item.resource));
        }
    }
}

impl Engine {
    /// Imports a tree of files into a workspace, beneath the folder
    /// `parent` or at the top level. Existing documents with the same title
    /// in the same folder are replaced only with `overwrite`.
    pub fn import_tree(
        &mut self,
        workspace: Id,
        parent: Option<Id>,
        source: &mut dyn TreeSource,
        overwrite: bool,
        created: Timestamp,
    ) -> Result<ImportSummary, Error> {
        let mut summary = ImportSummary {
            skipped: source.skipped(),
            ..ImportSummary::default()
        };
        let mut paths = source.paths();
        paths.sort();
        let backup_manifest: Option<BackupManifest> = paths
            .iter()
            .find(|p| p.len() == 1 && p[0] == BACKUP_MANIFEST)
            .and_then(|p| source.read(p).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        let backup_by_path: BTreeMap<String, BackupDocument> = backup_manifest
            .as_ref()
            .map(|m| {
                m.documents
                    .iter()
                    .map(|doc| (doc.path.to_lowercase(), doc.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let (notes, others): (Vec<_>, Vec<_>) = paths
            .into_iter()
            .filter(|path| !path.is_empty())
            .partition(|path| is_markdown(path.last().expect("not empty")));

        // Load existing workspace items once (O(N) lookup instead of per-note queries).
        let existing_docs = self.documents(workspace)?;
        let mut existing_items: BTreeMap<(Option<Id>, String), (Id, String)> = existing_docs
            .iter()
            .map(|item| {
                (
                    (item.parent, item.title.clone()),
                    (item.resource, item.kind.clone()),
                )
            })
            .collect();

        // Documents and the folders on the way to them.
        let mut folders: BTreeMap<Vec<String>, Option<Id>> = BTreeMap::new();
        folders.insert(Vec::new(), parent);
        let mut index = Index {
            by_path: BTreeMap::new(),
            by_name: BTreeMap::new(),
            by_alias: BTreeMap::new(),
            files: BTreeMap::new(),
            file_names: BTreeMap::new(),
        };
        for path in &others {
            index.files.insert(key(path), path.clone());
            index
                .file_names
                .entry(path.last().expect("not empty").to_lowercase())
                .or_default()
                .push(path.clone());
        }
        let mut imported: Vec<(Vec<String>, Id, String)> = Vec::new();
        for path in notes {
            let name = path.last().expect("not empty").clone();
            let bytes = match source.read(&path) {
                Ok(bytes) => bytes,
                Err(error) => {
                    summary.skipped.push((display(&path), error));
                    continue;
                }
            };
            let Ok(text) = String::from_utf8(bytes) else {
                summary
                    .skipped
                    .push((display(&path), "not UTF-8 text".into()));
                continue;
            };
            let directory = path[..path.len() - 1].to_vec();
            let Some(folder) = self.import_folders(
                workspace,
                &directory,
                &mut folders,
                &mut existing_items,
                &mut summary,
                created,
            )?
            else {
                summary.skipped.push((
                    display(&path),
                    "a document has the title of a folder on its path".into(),
                ));
                continue;
            };
            let title = stem(&name).to_owned();
            let existing = existing_items.get(&(folder, title.clone())).cloned();
            let resource = match existing {
                Some((_, kind)) if kind == KIND_FOLDER => {
                    summary
                        .skipped
                        .push((display(&path), format!("a folder is titled {title}")));
                    continue;
                }
                Some(_) if !overwrite => {
                    summary
                        .skipped
                        .push((display(&path), "a document with this title exists".into()));
                    continue;
                }
                Some((id, _)) => id,
                None => {
                    let id =
                        self.create_document(workspace, &title, KIND_MARKDOWN, folder, created)?;
                    existing_items.insert((folder, title.clone()), (id, KIND_MARKDOWN.into()));
                    id
                }
            };
            let without = key(&path);
            let without = without
                .strip_suffix(".markdown")
                .or_else(|| without.strip_suffix(".md"))
                .unwrap_or(&without)
                .to_owned();
            index.by_path.insert(without, resource);
            index
                .by_name
                .entry(title.to_lowercase())
                .or_default()
                .push((path.clone(), resource));
            if let (Some(front), _) = split_front_matter(&text) {
                for alias in front_matter_aliases(front) {
                    index
                        .by_alias
                        .entry(alias.to_lowercase())
                        .or_default()
                        .push((path.clone(), resource));
                }
            }
            imported.push((path, resource, text));
        }

        // Index pre-existing workspace Markdown documents as fallback targets
        // so incremental imports can link to already-present notes.
        index_existing_markdown_docs(&existing_docs, &mut index);

        // Their text, with links and embeds pointing at what was imported.
        let mut embedded: BTreeSet<String> = BTreeSet::new();
        for (path, resource, text) in imported {
            let directory = path[..path.len() - 1].to_vec();
            let (text, tags) = self.convert_import(
                workspace,
                resource,
                &path,
                &directory,
                &text,
                &index,
                source,
                &mut embedded,
                &mut summary,
                created,
            )?;
            self.set_document_text(workspace, resource, &text, created)?;
            let mut merged_tags = tags;
            if let Some(meta) = backup_by_path.get(&key(&path)) {
                for tag in &meta.tags {
                    if !merged_tags.contains(tag) {
                        merged_tags.push(tag.clone());
                    }
                }
            }
            if !merged_tags.is_empty() {
                self.set_document_tags(workspace, resource, &merged_tags, created)?;
            }
            if let Some(meta) = backup_by_path.get(&key(&path)) {
                self.restore_backup_metadata(workspace, resource, meta, created)?;
            }
            summary
                .documents
                .push(stem(path.last().expect("not empty")).to_owned());
        }
        // Restore non-Markdown plugin documents referenced by `refmd-backup.json`.
        self.restore_backup_plugin_documents(
            BackupPluginRestoreContext {
                workspace,
                others: &others,
                backup_by_path: &backup_by_path,
                overwrite,
                created,
            },
            source,
            &mut folders,
            &mut existing_items,
            &mut embedded,
            &mut summary,
        )?;
        for path in others {
            if !embedded.contains(&key(&path)) {
                summary
                    .skipped
                    .push((display(&path), "not a Markdown file".into()));
            }
        }
        Ok(summary)
    }

    fn restore_backup_plugin_documents(
        &mut self,
        ctx: BackupPluginRestoreContext<'_>,
        source: &mut dyn TreeSource,
        folders: &mut BTreeMap<Vec<String>, Option<Id>>,
        existing_items: &mut BTreeMap<(Option<Id>, String), (Id, String)>,
        embedded: &mut BTreeSet<String>,
        summary: &mut ImportSummary,
    ) -> Result<(), Error> {
        let BackupPluginRestoreContext {
            workspace,
            others,
            backup_by_path,
            overwrite,
            created,
        } = ctx;
        for path in others {
            if path.len() == 1 && path[0] == BACKUP_MANIFEST {
                embedded.insert(key(path));
                continue;
            }
            let Some(meta) = backup_by_path.get(&key(path)) else {
                continue;
            };
            if meta.kind == KIND_MARKDOWN || meta.kind == KIND_FOLDER {
                continue;
            }
            let bytes = match source.read(path) {
                Ok(bytes) => bytes,
                Err(error) => {
                    summary.skipped.push((display(path), error));
                    continue;
                }
            };
            let Ok(text) = String::from_utf8(bytes) else {
                summary
                    .skipped
                    .push((display(path), "not UTF-8 text".into()));
                continue;
            };
            let directory = path[..path.len() - 1].to_vec();
            let Some(folder) = self.import_folders(
                workspace,
                &directory,
                folders,
                existing_items,
                summary,
                created,
            )?
            else {
                summary.skipped.push((
                    display(path),
                    "a document has the title of a folder on its path".into(),
                ));
                continue;
            };
            let title = meta.title.trim().to_owned();
            let kind = meta.kind.trim().to_owned();
            if title.is_empty() || kind.is_empty() || kind == KIND_MARKDOWN || kind == KIND_FOLDER {
                summary.skipped.push((
                    display(path),
                    "invalid backup metadata (empty title or unsupported kind)".into(),
                ));
                continue;
            }
            let existing = existing_items.get(&(folder, title.clone())).cloned();
            let resource = match existing {
                Some((_, existing_kind)) if existing_kind == KIND_FOLDER => {
                    summary
                        .skipped
                        .push((display(path), format!("a folder is titled {title}")));
                    continue;
                }
                Some((_, existing_kind)) if existing_kind != kind => {
                    summary.skipped.push((
                        display(path),
                        format!("existing document has a different kind ({existing_kind})"),
                    ));
                    continue;
                }
                Some(_) if !overwrite => {
                    embedded.insert(key(path));
                    summary
                        .skipped
                        .push((display(path), "a document with this title exists".into()));
                    continue;
                }
                Some((id, _)) => id,
                None => {
                    let id = self.create_document(workspace, &title, &kind, folder, created)?;
                    existing_items.insert((folder, title.clone()), (id, kind.clone()));
                    id
                }
            };
            self.set_document_text(workspace, resource, &text, created)?;
            if !meta.tags.is_empty() {
                self.set_document_tags(workspace, resource, &meta.tags, created)?;
            }
            self.restore_backup_metadata(workspace, resource, meta, created)?;
            embedded.insert(key(path));
            summary.documents.push(title);
        }
        Ok(())
    }

    fn restore_backup_metadata(
        &mut self,
        workspace: Id,
        resource: Id,
        meta: &BackupDocument,
        created: Timestamp,
    ) -> Result<(), Error> {
        for (plugin, value) in &meta.plugin_data {
            self.set_plugin_data(
                workspace,
                DataPlace::Document(resource),
                plugin,
                Some(value.as_str()),
                created,
            )?;
        }
        let existing_threads: Vec<Vec<String>> = self
            .comments(workspace, resource)
            .unwrap_or_default()
            .into_iter()
            .map(|t| {
                t.comments
                    .into_iter()
                    .filter(|c| !c.deleted)
                    .map(|c| c.text)
                    .collect()
            })
            .collect();
        for thread in &meta.comments {
            let non_empty: Vec<String> = thread
                .messages
                .iter()
                .filter(|b| !b.trim().is_empty())
                .cloned()
                .collect();
            if non_empty.is_empty() || existing_threads.contains(&non_empty) {
                continue;
            }
            let mut thread_id = None;
            for (idx, body) in non_empty.iter().enumerate() {
                let range = if idx == 0 {
                    thread.range.map(|(s, e)| s..e)
                } else {
                    None
                };
                match self.post_comment(workspace, resource, thread_id, range, body, created) {
                    Ok(comment_id) => {
                        if thread_id.is_none() {
                            thread_id = Some(comment_id);
                        }
                    }
                    Err(_) if idx == 0 && thread.range.is_some() => {
                        if let Ok(comment_id) =
                            self.post_comment(workspace, resource, None, None, body, created)
                        {
                            thread_id = Some(comment_id);
                        }
                    }
                    Err(_) => {}
                }
            }
            if thread.resolved
                && let Some(tid) = thread_id
            {
                let _ = self.resolve_thread(workspace, resource, tid, true, created);
            }
        }
        Ok(())
    }

    /// The folder for a directory of an import, creating the folders on the
    /// way; `None` if a document has the title of one of them.
    fn import_folders(
        &mut self,
        workspace: Id,
        directory: &[String],
        folders: &mut BTreeMap<Vec<String>, Option<Id>>,
        existing_items: &mut BTreeMap<(Option<Id>, String), (Id, String)>,
        summary: &mut ImportSummary,
        created: Timestamp,
    ) -> Result<Option<Option<Id>>, Error> {
        for depth in 1..=directory.len() {
            let path = directory[..depth].to_vec();
            if folders.contains_key(&path) {
                continue;
            }
            let parent = folders[&directory[..depth - 1].to_vec()];
            let title = &directory[depth - 1];
            let existing = existing_items.get(&(parent, title.clone())).cloned();
            let folder = match existing {
                Some((id, kind)) if kind == KIND_FOLDER => id,
                Some(_) => return Ok(None),
                None => {
                    summary.folders += 1;
                    let id =
                        self.create_document(workspace, title, KIND_FOLDER, parent, created)?;
                    existing_items.insert((parent, title.clone()), (id, KIND_FOLDER.into()));
                    id
                }
            };
            folders.insert(path, Some(folder));
        }
        Ok(Some(folders[directory]))
    }

    #[allow(clippy::too_many_arguments)]
    fn convert_import(
        &mut self,
        workspace: Id,
        resource: Id,
        source_path: &[String],
        directory: &[String],
        text: &str,
        index: &Index,
        source: &mut dyn TreeSource,
        embedded: &mut BTreeSet<String>,
        summary: &mut ImportSummary,
        created: Timestamp,
    ) -> Result<(String, Vec<String>), Error> {
        let (front, body) = split_front_matter(text);
        let mut tags = Vec::new();
        let mut kept_front = None;
        if let Some(front) = front {
            let (found, kept) = take_front_matter_tags(front);
            tags = found;
            if !kept.trim().is_empty() {
                kept_front = Some(kept);
            }
        }
        for tag in inline_tags(body) {
            if !tags.contains(&tag) {
                tags.push(tag);
            }
        }

        // Attachments are added as their links are found, keyed by source path
        // to their relative `./attachments/<name>` URL in the document.
        let mut attachments: BTreeMap<String, Option<String>> = BTreeMap::new();
        let mut failure = None;
        let mut attach = |engine: &mut Engine, path: &[String]| -> Option<String> {
            let file_key = key(path);
            if let Some(known) = attachments.get(&file_key) {
                return known.clone();
            }
            let preferred = path.last().map(String::as_str).unwrap_or("attachment");
            let max_attachment = engine.max_attachment_bytes();
            let attached = match source.read(path) {
                Ok(bytes) if bytes.len() > max_attachment => {
                    summary.skipped.push((
                        display(path),
                        format!("larger than {} MiB", max_attachment / (1024 * 1024)),
                    ));
                    None
                }
                Ok(bytes) => match engine
                    .add_named_attachment(workspace, resource, preferred, &bytes, created)
                {
                    Ok((_, relative_path)) => {
                        summary.attachments += 1;
                        embedded.insert(file_key.clone());
                        Some(relative_path)
                    }
                    Err(error) => {
                        failure = Some(error);
                        None
                    }
                },
                Err(error) => {
                    summary.skipped.push((display(path), error));
                    None
                }
            };
            attachments.insert(file_key, attached.clone());
            attached
        };

        let mut unresolved = Vec::new();
        let converted = {
            let engine = &mut *self;
            rewrite_links(body, |link| {
                match link {
                    Link::Wiki {
                        embed,
                        target,
                        label,
                    } => {
                        let bang = if embed { "!" } else { "" };
                        let (name, heading) = match target.split_once('#') {
                            Some((name, heading)) => (name.trim(), Some(heading.trim())),
                            None => (target.trim(), None),
                        };
                        // Same-document heading link: `[[#Heading]]` or `![[#Heading]]`.
                        if name.is_empty() {
                            if let Some(heading) = heading.filter(|h| !h.is_empty()) {
                                let shown = label.unwrap_or(heading);
                                let mut url = item_link(workspace, resource);
                                url.push('#');
                                url.push_str(&percent_encode_path(heading));
                                return Some(format!("{bang}[{shown}]({url})"));
                            }
                            unresolved.push(target.to_owned());
                            return None;
                        }
                        // Check notes first (handles dotted titles like `v2.0 設計書`
                        // and YAML aliases) before falling back to attachments.
                        if let Some(target_resource) = index.note(directory, name) {
                            let shown = label.unwrap_or(target);
                            let mut url = item_link(workspace, target_resource);
                            if let Some(heading) = heading.filter(|h| !h.is_empty()) {
                                url.push('#');
                                url.push_str(&percent_encode_path(heading));
                            }
                            return Some(format!("{bang}[{shown}]({url})"));
                        }
                        if !is_markdown(name)
                            && let Some(path) = index.file(directory, name)
                        {
                            let relative_path = attach(engine, &path)?;
                            let shown = match label {
                                // A label of digits, or digits around an `x`,
                                // is the image's size.
                                Some(label)
                                    if !label.chars().all(|c| c.is_ascii_digit() || c == 'x') =>
                                {
                                    label
                                }
                                _ => path.last().map(String::as_str).unwrap_or(name),
                            };
                            return Some(format!("{bang}[{shown}]({relative_path})"));
                        }
                        unresolved.push(target.to_owned());
                        None
                    }
                    Link::Markdown {
                        image,
                        text,
                        url,
                        rest,
                    } => {
                        if url.is_empty() || url.starts_with('#') || has_scheme(url) {
                            return None;
                        }
                        let (target, fragment) = match url.split_once('#') {
                            Some((target, fragment)) => (target, Some(fragment)),
                            None => (url, None),
                        };
                        let target = percent_decode(target);
                        let bang = if image { "!" } else { "" };
                        if is_markdown(&target)
                            || (extension(&target).is_none()
                                && index.note(directory, &target).is_some())
                        {
                            let Some(target_resource) = index.note(directory, &target) else {
                                unresolved.push(url.to_owned());
                                return None;
                            };
                            let mut new = item_link(workspace, target_resource);
                            if let Some(fragment) = fragment.filter(|f| !f.is_empty()) {
                                new.push('#');
                                new.push_str(fragment);
                            }
                            Some(format!("{bang}[{text}]({new}{rest})"))
                        } else if let Some(path) = index.file(directory, &target) {
                            let relative_path = attach(engine, &path)?;
                            Some(format!("{bang}[{text}]({relative_path}{rest})"))
                        } else {
                            unresolved.push(url.to_owned());
                            None
                        }
                    }
                }
            })
        };
        if let Some(error) = failure {
            return Err(error);
        }
        let source_display = display(source_path);
        for target in unresolved {
            summary
                .unresolved_links
                .push((source_display.clone(), target));
        }
        let text = match kept_front {
            Some(front) => format!("---\n{front}---\n{converted}"),
            None => converted,
        };
        Ok((text, tags))
    }

    /// Exports a workspace's documents as Markdown files: those beneath the
    /// folder `root`, a single document `root`, or the whole workspace.
    pub fn export_tree(&self, workspace: Id, root: Option<Id>) -> Result<Export, Error> {
        self.export_tree_inner(workspace, root, false)
    }

    /// Exports a full-fidelity backup of `workspace` (or `root`), including
    /// non-Markdown plugin document types, attachments, and a `refmd-backup.json`
    /// manifest preserving CRDT tags, comments, and per-document plugin data so
    /// [`Self::import_tree`] can restore them cleanly.
    pub fn export_backup(&self, workspace: Id, root: Option<Id>) -> Result<Export, Error> {
        self.export_tree_inner(workspace, root, true)
    }

    fn export_tree_inner(
        &self,
        workspace: Id,
        root: Option<Id>,
        full_backup: bool,
    ) -> Result<Export, Error> {
        let allowed = self.permissions(workspace).is_some_and(|permissions| {
            permissions.contains(refmd_protocol::authorization::Permission::Export)
        });
        if !allowed {
            return Err(Error::Refused("export is not permitted in this workspace"));
        }
        let documents = self.documents(workspace)?;
        let mut export = Export::default();
        // The path of each exported document and folder.
        let mut paths: BTreeMap<Id, Vec<String>> = BTreeMap::new();
        let mut used_at_root = BTreeSet::new();
        match root.and_then(|root| documents.iter().find(|item| item.resource == root)) {
            Some(item) if item.kind != KIND_FOLDER => {
                layout(
                    &documents,
                    item,
                    &[],
                    &mut used_at_root,
                    &mut paths,
                    &mut export,
                    full_backup,
                );
            }
            _ => {
                for child in sorted_children(&documents, root) {
                    layout(
                        &documents,
                        &child,
                        &[],
                        &mut used_at_root,
                        &mut paths,
                        &mut export,
                        full_backup,
                    );
                }
            }
        }
        let mut emitted_attachments: BTreeSet<Vec<String>> = BTreeSet::new();
        let mut attachment_files = Vec::new();
        let mut missing = 0;
        let mut manifest_docs = Vec::new();
        let certificate = if full_backup {
            self.own_certificate()?
        } else {
            None
        };

        let kinds: BTreeMap<Id, &DocumentSummary> =
            documents.iter().map(|item| (item.resource, item)).collect();
        for (resource, path) in &paths {
            let Some(summary_item) = kinds.get(resource).copied() else {
                continue;
            };
            if summary_item.kind == KIND_FOLDER {
                continue;
            }
            let directory = &path[..path.len() - 1];
            let text = self.document_text(workspace, *resource)?;
            let doc_attachments = self.document_attachments(workspace, *resource)?;
            for (rel_key, attachment) in &doc_attachments {
                let Some(name) = rel_key.strip_prefix("attachments/") else {
                    continue;
                };
                let mut out_path = directory.to_vec();
                out_path.push(ATTACHMENTS.to_owned());
                out_path.push(name.to_owned());
                if !emitted_attachments.insert(out_path.clone()) {
                    continue;
                }
                match self.attachment_data(workspace, *attachment).ok().flatten() {
                    Some(data) => {
                        attachment_files.push(TreeFile {
                            path: out_path,
                            bytes: data.to_vec(),
                        });
                    }
                    None => {
                        missing += 1;
                    }
                }
            }
            let converted = if summary_item.kind == KIND_MARKDOWN {
                rewrite_links(&text, |link| {
                    let Link::Markdown {
                        image,
                        text,
                        url,
                        rest,
                    } = link
                    else {
                        return None;
                    };
                    let bang = if image { "!" } else { "" };
                    let (_, target) =
                        item_reference(url).filter(|(linked, _)| *linked == workspace)?;
                    let fragment = url.split_once('#').map(|(_, fragment)| fragment);
                    Some(match paths.get(&target) {
                        Some(target_path) => {
                            let mut relative = relative_path(directory, target_path);
                            if let Some(fragment) = fragment {
                                relative.push('#');
                                relative.push_str(fragment);
                            }
                            format!("{bang}[{text}]({relative}{rest})")
                        }
                        // A document outside the export keeps its text.
                        None => text.to_owned(),
                    })
                })
            } else {
                text
            };
            if full_backup {
                let tags = self.document_tags(workspace, *resource).unwrap_or_default();
                let comments = self
                    .comments(workspace, *resource)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|thread| BackupThread {
                        resolved: thread.resolved,
                        range: thread.range.map(|r| (r.start, r.end)),
                        messages: thread.comments.into_iter().map(|c| c.text).collect(),
                    })
                    .collect();
                let plugin_data = certificate
                    .as_ref()
                    .and_then(|cert| {
                        crate::document::load(self.store().connection(), workspace, *resource, cert)
                            .ok()
                    })
                    .map(|doc| doc.all_plugin_data())
                    .unwrap_or_default();
                manifest_docs.push(BackupDocument {
                    path: display(path),
                    title: summary_item.title.clone(),
                    kind: summary_item.kind.clone(),
                    tags,
                    comments,
                    plugin_data,
                });
            }
            export.files.push(TreeFile {
                path: path.clone(),
                bytes: converted.into_bytes(),
            });
        }
        export.files.sort_by(|a, b| a.path.cmp(&b.path));
        attachment_files.sort_by(|a, b| a.path.cmp(&b.path));
        export.files.extend(attachment_files);
        if full_backup {
            manifest_docs.sort_by(|a, b| a.path.cmp(&b.path));
            let manifest = BackupManifest {
                version: 1,
                documents: manifest_docs,
            };
            if let Ok(bytes) = serde_json::to_vec_pretty(&manifest) {
                export.files.push(TreeFile {
                    path: vec![BACKUP_MANIFEST.to_owned()],
                    bytes,
                });
            }
        }
        export.missing_attachments = missing;
        Ok(export)
    }

    /// A document's tags, in order.
    pub fn document_tags(&self, workspace: Id, resource: Id) -> Result<Vec<String>, Error> {
        let (_, certificate, _, _) = self.identity()?;
        Ok(
            crate::document::load(self.store().connection(), workspace, resource, &certificate)?
                .tags(),
        )
    }

    /// Replaces a document's tags.
    pub fn set_document_tags(
        &mut self,
        workspace: Id,
        resource: Id,
        tags: &[String],
        created: Timestamp,
    ) -> Result<(), Error> {
        let tags: Vec<String> = tags
            .iter()
            .filter_map(|tag| markdown::normalize_tag(tag))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        self.edit_document(workspace, resource, created, |document| {
            document.set_tags(&tags)
        })
    }
}

fn sorted_children(documents: &[DocumentSummary], parent: Option<Id>) -> Vec<DocumentSummary> {
    let mut children: Vec<DocumentSummary> = documents
        .iter()
        .filter(|item| item.parent == parent)
        .cloned()
        .collect();
    children.sort_by(|a, b| a.title.cmp(&b.title).then(a.resource.cmp(&b.resource)));
    children
}

/// Gives a document or folder, and what is beneath a folder, its path.
fn layout(
    documents: &[DocumentSummary],
    item: &DocumentSummary,
    directory: &[String],
    used: &mut BTreeSet<String>,
    paths: &mut BTreeMap<Id, Vec<String>>,
    export: &mut Export,
    full_backup: bool,
) {
    let mut path = directory.to_vec();
    if item.kind == KIND_FOLDER {
        path.push(unique(file_name(&item.title), used));
        paths.insert(item.resource, path.clone());
        let mut inner = BTreeSet::new();
        for child in sorted_children(documents, Some(item.resource)) {
            layout(
                documents,
                &child,
                &path,
                &mut inner,
                paths,
                export,
                full_backup,
            );
        }
    } else if item.kind == KIND_MARKDOWN {
        path.push(unique_file(file_name(&item.title), "md", used));
        paths.insert(item.resource, path);
    } else if full_backup {
        let suffix = item
            .kind
            .rsplit('.')
            .next()
            .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric()))
            .unwrap_or("plugin");
        let ext = format!("{suffix}.json");
        path.push(unique_file(file_name(&item.title), &ext, used));
        paths.insert(item.resource, path);
    } else {
        export.skipped.push(item.title.clone());
    }
}

/// The relative link from a file in `directory` to `target`.
fn relative_path(directory: &[String], target: &[String]) -> String {
    let common = directory
        .iter()
        .zip(target)
        .take_while(|(a, b)| a == b)
        .count();
    let mut parts: Vec<&str> = vec![".."; directory.len() - common];
    parts.extend(target[common..].iter().map(String::as_str));
    percent_encode_path(&parts.join("/"))
}

#[cfg(test)]
mod tests;
