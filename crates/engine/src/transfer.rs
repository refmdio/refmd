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
//! and files
//! that documents embed or link to become their attachments
//! (`attachment:{id}`). Tags in YAML front matter or written as `#tag` become
//! the documents' tags. Export reverses this: links become relative paths,
//! and attachments are written to an `attachments` directory.

use std::collections::{BTreeMap, BTreeSet};

use base64ct::{Base64UrlUnpadded, Encoding};
use refmd_protocol::wire::{Id, Timestamp};

use crate::attachments::MAX_ATTACHMENT;
use crate::document::{KIND_FOLDER, KIND_MARKDOWN};
use crate::queries::DocumentSummary;
use crate::{Engine, Error};

#[cfg(not(target_arch = "wasm32"))]
pub mod disk;
pub mod markdown;

use markdown::{
    Link, inline_tags, percent_decode, percent_encode_path, rewrite_links, split_front_matter,
    take_front_matter_tags,
};

/// The directory an export writes attachments to.
pub const ATTACHMENTS: &str = "attachments";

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
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let mut name: String = title
        .chars()
        .map(|character| match character {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            character if character.is_control() => '_',
            character => character,
        })
        .collect();
    while name.ends_with(['.', ' ']) {
        name.pop();
    }
    let name = name.trim_start().to_owned();
    if name.is_empty() {
        return "Untitled".into();
    }
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    if RESERVED
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
    {
        let end = name.find('.').unwrap_or(name.len());
        return format!("{}_{}", &name[..end], &name[end..]);
    }
    name
}

/// Picks `name`, or `name (2)`, `name (3)`, ..., so that names within one
/// directory differ regardless of case.
pub fn unique(name: String, used: &mut BTreeSet<String>) -> String {
    unique_file(name, "", used)
}

/// Like [`unique`] for a file name with an extension, such as `md`, which
/// stays at the end: `Plan.md`, `Plan (2).md`.
pub fn unique_file(stem: String, extension: &str, used: &mut BTreeSet<String>) -> String {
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

/// Whether a directory entry is hidden, such as an editor's settings.
pub fn is_hidden(name: &str) -> bool {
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
    /// Other files by their path, lowercase.
    files: BTreeMap<String, Vec<String>>,
    /// Other files by their name, lowercase.
    file_names: BTreeMap<String, Vec<Vec<String>>>,
}

impl Index {
    fn note(&self, directory: &[String], target: &str) -> Option<Id> {
        let target = target.trim_end_matches(".md").trim_end_matches(".markdown");
        if target.contains('/') {
            let relative = join(directory, target).map(|path| key(&path));
            return relative
                .and_then(|path| self.by_path.get(&path).copied())
                .or_else(|| self.by_path.get(&target.to_lowercase()).copied())
                .or_else(|| {
                    let suffix = format!("/{}", target.to_lowercase());
                    self.by_path
                        .iter()
                        .find(|(path, _)| path.ends_with(&suffix))
                        .map(|(_, id)| *id)
                });
        }
        let candidates = self.by_name.get(&target.to_lowercase())?;
        // The nearest of several with the same name: in the same directory
        // first.
        candidates
            .iter()
            .find(|(path, _)| path[..path.len() - 1] == *directory)
            .or_else(|| candidates.first())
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
pub const ITEM_LINK_PREFIX: &str = "refmd://items/";

/// The link to a document or folder.
pub fn item_link(workspace: Id, item: Id) -> String {
    format!(
        "{ITEM_LINK_PREFIX}{}/{}",
        Base64UrlUnpadded::encode_string(&workspace.0),
        Base64UrlUnpadded::encode_string(&item.0)
    )
}

/// The workspace and item a link names, ignoring any `#fragment`.
pub fn item_reference(url: &str) -> Option<(Id, Id)> {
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

fn attachment_url(attachment: Id) -> String {
    format!(
        "attachment:{}",
        Base64UrlUnpadded::encode_string(&attachment.0)
    )
}

/// The attachment an `attachment:{id}` URL names.
pub fn attachment_reference(url: &str) -> Option<Id> {
    reference(url, "attachment")
}

fn reference(url: &str, scheme: &str) -> Option<Id> {
    let encoded = url.strip_prefix(scheme)?.strip_prefix(':')?;
    let encoded = encoded.split(['#', '?']).next()?;
    let bytes = Base64UrlUnpadded::decode_vec(encoded).ok()?;
    Some(Id(bytes.try_into().ok()?))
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
        let (notes, others): (Vec<_>, Vec<_>) = paths
            .into_iter()
            .filter(|path| !path.is_empty())
            .partition(|path| is_markdown(path.last().expect("not empty")));

        // Documents and the folders on the way to them.
        let mut folders: BTreeMap<Vec<String>, Option<Id>> = BTreeMap::new();
        folders.insert(Vec::new(), parent);
        let mut index = Index {
            by_path: BTreeMap::new(),
            by_name: BTreeMap::new(),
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
            let Some(folder) =
                self.import_folders(workspace, &directory, &mut folders, &mut summary, created)?
            else {
                summary.skipped.push((
                    display(&path),
                    "a document has the title of a folder on its path".into(),
                ));
                continue;
            };
            let title = stem(&name).to_owned();
            let siblings = self.documents(workspace)?;
            let existing = siblings
                .iter()
                .find(|item| item.parent == folder && item.title == title);
            let resource = match existing {
                Some(item) if item.kind == KIND_FOLDER => {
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
                Some(item) => item.resource,
                None => self.create_document(workspace, &title, KIND_MARKDOWN, folder, created)?,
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
            imported.push((path, resource, text));
        }

        // Their text, with links and embeds pointing at what was imported.
        let mut embedded: BTreeSet<String> = BTreeSet::new();
        for (path, resource, text) in imported {
            let directory = path[..path.len() - 1].to_vec();
            let (text, tags) = self.convert_import(
                workspace,
                resource,
                &directory,
                &text,
                &index,
                source,
                &mut embedded,
                &mut summary,
                created,
            )?;
            self.set_document_text(workspace, resource, &text, created)?;
            if !tags.is_empty() {
                self.set_document_tags(workspace, resource, &tags, created)?;
            }
            summary
                .documents
                .push(stem(path.last().expect("not empty")).to_owned());
        }
        for path in others {
            if !embedded.contains(&key(&path)) {
                summary
                    .skipped
                    .push((display(&path), "not a Markdown file".into()));
            }
        }
        Ok(summary)
    }

    /// The folder for a directory of an import, creating the folders on the
    /// way; `None` if a document has the title of one of them.
    fn import_folders(
        &mut self,
        workspace: Id,
        directory: &[String],
        folders: &mut BTreeMap<Vec<String>, Option<Id>>,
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
            let documents = self.documents(workspace)?;
            let existing = documents
                .iter()
                .find(|item| item.parent == parent && item.title == *title);
            let folder = match existing {
                Some(item) if item.kind == KIND_FOLDER => item.resource,
                Some(_) => return Ok(None),
                None => {
                    summary.folders += 1;
                    self.create_document(workspace, title, KIND_FOLDER, parent, created)?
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

        // Attachments are added as their links are found.
        let mut attachments: BTreeMap<String, Option<Id>> = BTreeMap::new();
        let mut failure = None;
        let mut attach = |engine: &mut Engine, path: &[String]| -> Option<Id> {
            let file_key = key(path);
            if let Some(known) = attachments.get(&file_key) {
                return *known;
            }
            let attached = match source.read(path) {
                Ok(bytes) if bytes.len() > MAX_ATTACHMENT => {
                    summary
                        .skipped
                        .push((display(path), "larger than 100 MiB".into()));
                    None
                }
                Ok(bytes) => match engine.add_attachment(workspace, resource, &bytes, created) {
                    Ok(attachment) => {
                        summary.attachments += 1;
                        embedded.insert(file_key.clone());
                        Some(attachment)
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
            attachments.insert(file_key, attached);
            attached
        };

        let converted = {
            let engine = &mut *self;
            rewrite_links(body, |link| {
                match link {
                    Link::Wiki {
                        embed,
                        target,
                        label,
                    } => {
                        let (name, heading) = match target.split_once('#') {
                            Some((name, heading)) => (name, Some(heading)),
                            None => (target, None),
                        };
                        let is_note = extension(name).is_none() || is_markdown(name);
                        if is_note {
                            let resource = index.note(directory, name)?;
                            let shown = label.unwrap_or(target);
                            let mut url = item_link(workspace, resource);
                            if let Some(heading) = heading.filter(|h| !h.is_empty()) {
                                url.push('#');
                                url.push_str(&percent_encode_path(heading));
                            }
                            Some(format!("[{shown}]({url})"))
                        } else {
                            let path = index.file(directory, name)?;
                            let attachment = attach(engine, &path)?;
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
                            let bang = if embed { "!" } else { "" };
                            Some(format!("{bang}[{shown}]({})", attachment_url(attachment)))
                        }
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
                        if is_markdown(&target) {
                            let resource = index.note(directory, &target)?;
                            let mut new = item_link(workspace, resource);
                            if let Some(fragment) = fragment.filter(|f| !f.is_empty()) {
                                new.push('#');
                                new.push_str(fragment);
                            }
                            Some(format!("{bang}[{text}]({new}{rest})"))
                        } else {
                            let path = index.file(directory, &target)?;
                            let attachment = attach(engine, &path)?;
                            Some(format!(
                                "{bang}[{text}]({}{rest})",
                                attachment_url(attachment)
                            ))
                        }
                    }
                }
            })
        };
        if let Some(error) = failure {
            return Err(error);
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
                    );
                }
            }
        }
        let attachments_directory = unique(ATTACHMENTS.to_owned(), &mut used_at_root);
        let mut attachment_paths: BTreeMap<Id, Option<String>> = BTreeMap::new();
        let mut used_attachment_names = BTreeSet::new();
        let mut attachment_files = Vec::new();
        let mut missing = 0;

        let kinds: BTreeMap<Id, &DocumentSummary> =
            documents.iter().map(|item| (item.resource, item)).collect();
        for (resource, path) in &paths {
            if kinds
                .get(resource)
                .is_some_and(|item| item.kind == KIND_FOLDER)
            {
                continue;
            }
            let directory = &path[..path.len() - 1];
            let text = self.document_text(workspace, *resource)?;
            let converted = rewrite_links(&text, |link| {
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
                if let Some((_, target)) =
                    item_reference(url).filter(|(linked, _)| *linked == workspace)
                {
                    let fragment = url.split_once('#').map(|(_, fragment)| fragment);
                    return Some(match paths.get(&target) {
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
                    });
                }
                let attachment = reference(url, "attachment")?;
                let name = attachment_paths.entry(attachment).or_insert_with(|| {
                    match self.attachment_data(workspace, attachment).ok().flatten() {
                        Some(data) => {
                            let name = file_name(&attachment_name(text, attachment, &data));
                            let name = match name.rsplit_once('.') {
                                Some((stem, extension)) if !stem.is_empty() => unique_file(
                                    stem.to_owned(),
                                    extension,
                                    &mut used_attachment_names,
                                ),
                                _ => unique(name, &mut used_attachment_names),
                            };
                            attachment_files.push(TreeFile {
                                path: vec![attachments_directory.clone(), name.clone()],
                                bytes: data.to_vec(),
                            });
                            Some(name)
                        }
                        None => {
                            missing += 1;
                            None
                        }
                    }
                });
                let name = name.clone()?;
                let relative = relative_path(directory, &[attachments_directory.clone(), name]);
                Some(format!("{bang}[{text}]({relative}{rest})"))
            });
            export.files.push(TreeFile {
                path: path.clone(),
                bytes: converted.into_bytes(),
            });
        }
        export.files.sort_by(|a, b| a.path.cmp(&b.path));
        export.files.extend(attachment_files);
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
) {
    let mut path = directory.to_vec();
    if item.kind == KIND_FOLDER {
        path.push(unique(file_name(&item.title), used));
        paths.insert(item.resource, path.clone());
        let mut inner = BTreeSet::new();
        for child in sorted_children(documents, Some(item.resource)) {
            layout(documents, &child, &path, &mut inner, paths, export);
        }
    } else if item.kind == KIND_MARKDOWN {
        path.push(unique_file(file_name(&item.title), "md", used));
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

/// A file name for an attachment: its link's text when that names a file,
/// otherwise one made from its identifier and the type of its data.
fn attachment_name(text: &str, attachment: Id, data: &[u8]) -> String {
    let text = text.trim();
    if extension(text).is_some_and(|extension| extension.len() <= 5) {
        return text.to_owned();
    }
    let extension = if data.starts_with(b"\x89PNG") {
        "png"
    } else if data.starts_with(&[0xff, 0xd8]) {
        "jpg"
    } else if data.starts_with(b"GIF8") {
        "gif"
    } else if data.len() > 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        "webp"
    } else if data.starts_with(b"%PDF") {
        "pdf"
    } else if String::from_utf8_lossy(&data[..data.len().min(512)]).contains("<svg") {
        "svg"
    } else {
        "bin"
    };
    let base = if text.is_empty() {
        format!(
            "attachment-{}",
            &Base64UrlUnpadded::encode_string(&attachment.0)[..8]
        )
    } else {
        text.to_owned()
    };
    format!("{base}.{extension}")
}

#[cfg(test)]
#[path = "transfer_tests.rs"]
mod tests;
