//! Synchronizing a workspace with a branch (docs/plugins/git.md,
//! "Synchronization").

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::GitError;
use crate::config::{Config, Data, FileState, Settings, State, credential_name};
use crate::host::{DocumentInfo, Host};
use crate::merge::merge;
use crate::object::{self, Kind, MODE_FILE, Object, ObjectId, Signature, Store};
use crate::paths::{Claimed, document_path, document_title};
use crate::protocol::{Depth, Remote, UploadSession};
use crate::tree::{self, File};

/// What a synchronization did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Documents changed from the repository.
    pub updated: usize,
    /// Documents created from new files in the repository.
    pub created: usize,
    /// Files added or changed in the repository.
    pub exported: usize,
    /// Documents whose concurrent changes overlapped.
    pub conflicts: Vec<String>,
    /// Documents whose files were deleted in the repository.
    pub removed: Vec<String>,
    /// The commit pushed, if any.
    pub pushed: Option<String>,
}

impl Outcome {
    /// A one-line summary for the user.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.updated + self.created > 0 {
            parts.push(format!(
                "{} documents updated from Git",
                self.updated + self.created
            ));
        }
        if self.exported > 0 {
            parts.push(format!("{} files committed and pushed", self.exported));
        }
        if !self.conflicts.is_empty() {
            parts.push(format!("{} conflicts to resolve", self.conflicts.len()));
        }
        if !self.removed.is_empty() {
            parts.push(format!("{} documents no longer in Git", self.removed.len()));
        }
        if parts.is_empty() {
            "Already up to date.".into()
        } else {
            format!("{}.", parts.join(", "))
        }
    }
}

/// The effective configuration of a workspace.
pub fn config(
    host: &mut dyn Host,
    settings: &Settings,
    workspace: &str,
) -> Result<(Data, Config), GitError> {
    let data: Data = match host.data_get(workspace)? {
        Value::Null => Data::default(),
        value => serde_json::from_value(value).unwrap_or_default(),
    };
    let config = data
        .config
        .clone()
        .or_else(|| settings.workspaces.get(workspace).cloned())
        .ok_or(GitError::NotConfigured)?;
    let config = config.validated().map_err(|_| GitError::NotConfigured)?;
    Ok((data, config))
}

/// Synchronizes `workspace`, starting over when the branch moves while
/// pushing.
pub fn synchronize(
    host: &mut dyn Host,
    settings: &Settings,
    workspace: &str,
) -> Result<Outcome, GitError> {
    let mut attempts = 0;
    loop {
        attempts += 1;
        match run(host, settings, workspace) {
            Err(GitError::Rejected(_)) if attempts < 3 => continue,
            result => return result,
        }
    }
}

/// A document of the workspace with its text.
struct Local {
    info: DocumentInfo,
    text: String,
    blob: ObjectId,
}

/// What becomes of one document file.
struct Planned {
    document: Option<String>,
    /// The folder titles and title of a document to create.
    folders: Vec<String>,
    title: String,
    location: String,
    text: String,
}

/// The decoded folder titles of a file path.
fn folder_titles(path: &str) -> Vec<String> {
    let mut parts: Vec<String> = path.split('/').map(crate::paths::decode).collect();
    parts.pop();
    parts
}

/// The workspace location of a document created from a file path.
fn location(path: &str) -> String {
    let mut parts = folder_titles(path);
    parts.push(document_title(path).unwrap_or_default());
    parts.join("/")
}

fn blob_id(text: &str) -> ObjectId {
    object::hash(Kind::Blob, text.as_bytes())
}

fn run(host: &mut dyn Host, settings: &Settings, workspace: &str) -> Result<Outcome, GitError> {
    let (data, config) = config(host, settings, workspace)?;
    let state = data.state.clone();
    let secret = host.credential(&credential_name(workspace))?;
    let mut remote = Remote::new(&config.url, config.auth(secret));
    let (head, session) = remote.branch(host, &config.branch)?;

    // The workspace's Markdown documents.
    let mut locals: BTreeMap<String, Local> = BTreeMap::new();
    for info in host.documents(Some(workspace))? {
        if info.workspace != workspace || info.kind.is_some() {
            continue;
        }
        let text = host.document_text(&info.document)?;
        let blob = blob_id(&text);
        locals.insert(info.document.clone(), Local { info, text, blob });
    }

    let base_commit = state
        .commit
        .as_deref()
        .map(|hex| ObjectId::from_hex(hex.as_bytes()))
        .transpose()?;
    let remote_moved = head != base_commit;
    let local_moved = local_changes(&state, &locals);
    if !remote_moved && !local_moved {
        return Ok(Outcome::default());
    }

    // The tip's trees, and with enough history to include the base.
    let mut store = Store::new();
    let mut head_tree = None;
    let mut head_time = 0;
    if let Some(head) = head {
        let depth = match base_commit {
            Some(_) if remote_moved => Depth::Since(state.time.saturating_sub(1)),
            _ => Depth::One,
        };
        store = remote.fetch(host, &session, head, depth)?;
        let commit = store
            .get(&head)
            .ok_or_else(|| GitError::corrupt("the fetched commit is missing"))?;
        let commit = object::parse_commit(&commit.data)?;
        head_tree = Some(commit.tree);
        head_time = commit.time;
    }
    let remote_files = match head_tree {
        Some(tree) => tree::files(&store, tree, &config.folder)?,
        None => BTreeMap::new(),
    };

    let mut outcome = Outcome::default();
    let mut base_texts = BaseTexts {
        base_commit,
        fetched: false,
    };
    let plan = plan(
        &state,
        &locals,
        &remote_files,
        &mut store,
        &mut base_texts,
        &mut remote,
        host,
        &session,
        &mut outcome,
    )?;

    // The files of the new tree: everything that is not a document, and the
    // documents as planned.
    let mut files: BTreeMap<String, File> = remote_files
        .iter()
        .filter(|(path, _)| document_title(path).is_none())
        .map(|(path, file)| (path.clone(), file.clone()))
        .collect();
    let mut created = Vec::new();
    for (path, planned) in &plan.files {
        let blob = Object::new(Kind::Blob, planned.text.clone().into_bytes());
        let id = blob.id();
        let mode = remote_files
            .get(path)
            .map(|(mode, _)| mode.clone())
            .unwrap_or_else(|| MODE_FILE.to_owned());
        if !store.contains_key(&id) && !created.iter().any(|object: &Object| object.id() == id) {
            created.push(blob);
        }
        files.insert(path.clone(), (mode, id));
    }
    outcome.exported = plan
        .files
        .iter()
        .filter(|(path, planned)| {
            remote_files.get(*path).map(|(_, id)| *id) != Some(blob_id(&planned.text))
        })
        .count();
    let removed_files = remote_files
        .keys()
        .filter(|path| document_title(path).is_some() && !plan.files.contains_key(*path))
        .count();

    // Commit and push when the repository needs to change.
    let mut commit_id = head;
    let mut commit_time = head_time;
    if outcome.exported > 0 || removed_files > 0 || head.is_none() && !plan.files.is_empty() {
        let root = tree::write(&store, head_tree, &config.folder, &files, &mut created)?;
        if Some(root) != head_tree {
            let (name, email) = settings.author();
            let time = host
                .now()
                .or(remote.server_time)
                .unwrap_or(head_time + 1)
                .max(head_time);
            let parents: Vec<ObjectId> = head.into_iter().collect();
            let message = "Synchronize from RefMD\n";
            let commit = Object::new(
                Kind::Commit,
                object::encode_commit(root, &parents, &Signature { name, email, time }, message),
            );
            let id = commit.id();
            created.push(commit);
            created.retain(|object| !store.contains_key(&object.id()));
            remote.push(
                host,
                &config.branch,
                head.unwrap_or(ObjectId::ZERO),
                id,
                &created,
            )?;
            commit_id = Some(id);
            commit_time = time;
            outcome.pushed = Some(id.to_hex());
        }
    }

    // Apply the repository's changes to the documents, now that the commit
    // that records them is on the server.
    let mut new_files = BTreeMap::new();
    let mut created_documents = Vec::new();
    let mut folders = Folders::default();
    for (path, planned) in plan.files {
        let document = match planned.document {
            Some(document) => {
                let local = &locals[&document];
                if local.text != planned.text {
                    edit(host, &document, &local.text, &planned.text)?;
                    outcome.updated += 1;
                }
                document
            }
            None => {
                let parent = folders.parent(host, workspace, &planned.folders)?;
                let document = host.create_document(
                    workspace,
                    parent.as_deref(),
                    &planned.title,
                    &planned.text,
                )?;
                outcome.created += 1;
                created_documents.push(document.clone());
                document
            }
        };
        new_files.insert(
            path,
            FileState {
                blob: blob_id(&planned.text).to_hex(),
                document,
                location: planned.location,
            },
        );
    }
    if !created_documents.is_empty() {
        // Record where the client put the new documents.
        let locations: BTreeMap<String, String> = host
            .documents(Some(workspace))?
            .into_iter()
            .map(|info| (info.document, info.path))
            .collect();
        for file in new_files.values_mut() {
            if created_documents.contains(&file.document)
                && let Some(location) = locations.get(&file.document)
            {
                file.location = location.clone();
            }
        }
    }

    let state = State {
        commit: commit_id.map(|id| id.to_hex()),
        time: commit_time,
        files: new_files,
        excluded: plan.excluded,
    };
    host.data_set(
        workspace,
        &serde_json::to_value(Data {
            config: data.config,
            state,
        })
        .expect("JSON"),
    )?;

    if !outcome.conflicts.is_empty() {
        let body = format!(
            "Changes made in RefMD and in Git overlap in: {}. Both versions are kept between conflict markers.",
            outcome.conflicts.join(", ")
        );
        host.notify("Git conflicts", &body)?;
    }
    if !outcome.removed.is_empty() {
        let body = format!(
            "These documents were deleted in Git and are no longer synchronized: {}.",
            outcome.removed.join(", ")
        );
        host.notify("Documents removed from Git", &body)?;
    }
    Ok(outcome)
}

/// The workspace's folders by path, read when a document is first created in
/// one.
#[derive(Default)]
struct Folders {
    /// `None` until read; an empty map with `supported` false when the client
    /// does not provide folders.
    paths: Option<BTreeMap<String, String>>,
    supported: bool,
}

impl Folders {
    /// The folder for `titles`, created as needed, or `None` for the top of
    /// the workspace, which is also used when the client has no folders.
    fn parent(
        &mut self,
        host: &mut dyn Host,
        workspace: &str,
        titles: &[String],
    ) -> Result<Option<String>, GitError> {
        if titles.is_empty() {
            return Ok(None);
        }
        if self.paths.is_none() {
            let listed = host.folders(workspace)?;
            self.supported = listed.is_some();
            self.paths = Some(
                listed
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|folder| folder.workspace == workspace)
                    .map(|folder| (folder.path, folder.folder))
                    .collect(),
            );
        }
        if !self.supported {
            return Ok(None);
        }
        let paths = self.paths.as_mut().expect("read");
        let mut parent: Option<String> = None;
        for depth in 1..=titles.len() {
            let path = titles[..depth].join("/");
            let id = match paths.get(&path) {
                Some(id) => id.clone(),
                None => {
                    let id =
                        host.create_folder(workspace, parent.as_deref(), &titles[depth - 1])?;
                    paths.insert(path, id.clone());
                    id
                }
            };
            parent = Some(id);
        }
        Ok(parent)
    }
}

/// Whether the documents differ from the last synchronization.
fn local_changes(state: &State, locals: &BTreeMap<String, Local>) -> bool {
    let bound: BTreeSet<&str> = state
        .files
        .values()
        .map(|file| file.document.as_str())
        .collect();
    let changed = state
        .files
        .values()
        .any(|file| match locals.get(&file.document) {
            Some(local) => local.blob.to_hex() != file.blob || local.info.path != file.location,
            None => true,
        });
    let added = locals
        .keys()
        .any(|document| !bound.contains(document.as_str()) && !state.excluded.contains(document));
    changed || added
}

/// The planned document files and the documents no longer exported.
struct Plan {
    files: BTreeMap<String, Planned>,
    excluded: BTreeSet<String>,
}

/// Retrieves the content of base blobs, fetching the base commit once if the
/// fetched history does not include it.
struct BaseTexts {
    base_commit: Option<ObjectId>,
    fetched: bool,
}

impl BaseTexts {
    fn text(
        &mut self,
        id: ObjectId,
        store: &mut Store,
        remote: &mut Remote,
        host: &mut dyn Host,
        session: &UploadSession,
    ) -> String {
        if !store.contains_key(&id)
            && !self.fetched
            && let Some(base) = self.base_commit
        {
            self.fetched = true;
            // Servers that allow fetching reachable commits by identifier
            // return it; others refuse, and the merge has no base.
            if let Ok(objects) = remote.fetch(host, session, base, Depth::One) {
                store.extend(objects);
            }
        }
        store
            .get(&id)
            .map(|object| String::from_utf8_lossy(&object.data).into_owned())
            .unwrap_or_default()
    }
}

fn remote_text(store: &Store, id: ObjectId) -> Result<String, GitError> {
    let object = store
        .get(&id)
        .ok_or_else(|| GitError::corrupt(format!("blob {id} missing from the fetched objects")))?;
    String::from_utf8(object.data.clone())
        .map_err(|_| GitError::corrupt("a Markdown file is not UTF-8"))
}

#[allow(clippy::too_many_arguments)]
fn plan(
    state: &State,
    locals: &BTreeMap<String, Local>,
    remote_files: &BTreeMap<String, File>,
    store: &mut Store,
    base_texts: &mut BaseTexts,
    remote: &mut Remote,
    host: &mut dyn Host,
    session: &UploadSession,
    outcome: &mut Outcome,
) -> Result<Plan, GitError> {
    let mut files: BTreeMap<String, Planned> = BTreeMap::new();
    let mut excluded = state.excluded.clone();
    let mut claimed = Claimed::default();
    let remote_documents: BTreeMap<&String, ObjectId> = remote_files
        .iter()
        .filter(|(path, _)| document_title(path).is_some())
        .map(|(path, (_, id))| (path, *id))
        .collect();
    let mut handled_remote: BTreeSet<String> = BTreeSet::new();

    // Paths that bound documents keep, and new files in the repository, are
    // claimed before new documents choose theirs.
    let bound_documents: BTreeSet<&str> = state
        .files
        .values()
        .map(|file| file.document.as_str())
        .collect();
    for (path, file) in &state.files {
        if locals
            .get(&file.document)
            .is_some_and(|local| local.info.path == file.location)
        {
            claimed.claim(path);
        }
    }
    for path in remote_documents.keys() {
        if !state.files.contains_key(*path) {
            claimed.claim(path);
        }
    }

    // Documents bound at the last synchronization.
    for (base_path, file) in &state.files {
        let base_blob = ObjectId::from_hex(file.blob.as_bytes())?;
        let local = locals
            .get(&file.document)
            .filter(|_| !excluded.contains(&file.document));
        let mut remote_path = base_path.clone();
        let mut remote_blob = remote_documents.get(base_path).copied();
        if remote_blob.is_none() {
            // A file moved in the repository keeps its content.
            if let Some((path, _)) = remote_documents.iter().find(|(path, id)| {
                **id == base_blob
                    && !state.files.contains_key(**path)
                    && !handled_remote.contains(**path)
            }) {
                remote_path = (*path).clone();
                remote_blob = Some(base_blob);
            }
        }
        if remote_blob.is_some() {
            handled_remote.insert(remote_path.clone());
        }
        let local_path = local.map(|local| {
            if local.info.path == file.location {
                base_path.clone()
            } else {
                claimed.claim_free(&document_path(&local.info.path))
            }
        });
        match (local, remote_blob) {
            (Some(local), Some(remote_blob)) => {
                let path = if local.info.path != file.location {
                    local_path.clone().expect("path")
                } else {
                    remote_path.clone()
                };
                let text = if local.blob == base_blob {
                    remote_text(store, remote_blob)?
                } else if remote_blob == base_blob || remote_blob == local.blob {
                    local.text.clone()
                } else {
                    let base = base_texts.text(base_blob, store, remote, host, session);
                    let merged = merge(&base, &local.text, &remote_text(store, remote_blob)?);
                    if merged.conflict {
                        outcome.conflicts.push(local.info.title.clone());
                    }
                    merged.text
                };
                files.insert(
                    path,
                    Planned {
                        folders: Vec::new(),
                        document: Some(local.info.document.clone()),
                        title: local.info.title.clone(),
                        location: local.info.path.clone(),
                        text,
                    },
                );
            }
            (Some(local), None) => {
                if local.blob == base_blob && local.info.path == file.location {
                    // Deleted in the repository and unchanged here.
                    excluded.insert(local.info.document.clone());
                    outcome.removed.push(local.info.title.clone());
                } else {
                    let path = local_path.expect("path");
                    files.insert(
                        path,
                        Planned {
                            folders: Vec::new(),
                            document: Some(local.info.document.clone()),
                            title: local.info.title.clone(),
                            location: local.info.path.clone(),
                            text: local.text.clone(),
                        },
                    );
                }
            }
            (None, Some(remote_blob)) => {
                if remote_blob != base_blob {
                    // Deleted here but changed in the repository: the change
                    // is kept as a new document.
                    let title = document_title(&remote_path).unwrap_or_default();
                    files.insert(
                        remote_path.clone(),
                        Planned {
                            document: None,
                            folders: folder_titles(&remote_path),
                            title: title.clone(),
                            location: location(&remote_path),
                            text: remote_text(store, remote_blob)?,
                        },
                    );
                }
                // Otherwise the file is deleted from the repository.
            }
            (None, None) => {}
        }
    }

    // Documents not synchronized before.
    let mut new_documents: Vec<&Local> = locals
        .values()
        .filter(|local| {
            !bound_documents.contains(local.info.document.as_str())
                && !excluded.contains(&local.info.document)
        })
        .collect();
    new_documents.sort_by(|left, right| {
        left.info
            .path
            .cmp(&right.info.path)
            .then(left.info.document.cmp(&right.info.document))
    });
    for local in new_documents {
        let wanted = document_path(&local.info.path);
        // A file added in the repository with the same content becomes the
        // document's file.
        if remote_documents.get(&wanted) == Some(&local.blob) && !handled_remote.contains(&wanted) {
            handled_remote.insert(wanted.clone());
            files.insert(
                wanted,
                Planned {
                    folders: Vec::new(),
                    document: Some(local.info.document.clone()),
                    title: local.info.title.clone(),
                    location: local.info.path.clone(),
                    text: local.text.clone(),
                },
            );
            continue;
        }
        let path = claimed.claim_free(&wanted);
        files.insert(
            path,
            Planned {
                folders: Vec::new(),
                document: Some(local.info.document.clone()),
                title: local.info.title.clone(),
                location: local.info.path.clone(),
                text: local.text.clone(),
            },
        );
    }

    // Files added in the repository become documents.
    for (path, id) in &remote_documents {
        if handled_remote.contains(*path)
            || files.contains_key(*path)
            || state.files.contains_key(*path)
        {
            continue;
        }
        let Ok(text) = remote_text(store, *id) else {
            continue;
        };
        let title = document_title(path).unwrap_or_default();
        files.insert(
            (*path).clone(),
            Planned {
                document: None,
                folders: folder_titles(path),
                title: title.clone(),
                location: location(path),
                text,
            },
        );
    }
    Ok(Plan { files, excluded })
}

/// Edits a document from `old` to `new`, replacing only the part between
/// their common prefix and suffix, so that collaborators' cursors elsewhere
/// stay in place.
fn edit(host: &mut dyn Host, document: &str, old: &str, new: &str) -> Result<(), GitError> {
    let (start, old_end, new_end) = changed_range(old, new);
    host.edit_document(document, start, old_end, &new[start..new_end])
}

/// The byte range `start..old_end` of `old` that becomes `start..new_end` of
/// `new`, at character boundaries.
pub fn changed_range(old: &str, new: &str) -> (usize, usize, usize) {
    let mut start = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(start) || !new.is_char_boundary(start) {
        start -= 1;
    }
    let mut suffix = old.as_bytes()[start..]
        .iter()
        .rev()
        .zip(new.as_bytes()[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(old.len() - suffix) || !new.is_char_boundary(new.len() - suffix) {
        suffix -= 1;
    }
    (start, old.len() - suffix, new.len() - suffix)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_replace_only_the_changed_range() {
        assert_eq!(changed_range("abcdef", "abXYef"), (2, 4, 4));
        assert_eq!(changed_range("same", "same"), (4, 4, 4));
        assert_eq!(changed_range("", "new"), (0, 0, 3));
        // Multi-byte characters are not split.
        let (start, old_end, new_end) = changed_range("日本語", "日本人");
        assert_eq!(&"日本語"[start..old_end], "語");
        assert_eq!(&"日本人"[start..new_end], "人");
        let (start, old_end, _) = changed_range("aé", "aè");
        assert!("aé".is_char_boundary(start) && "aé".is_char_boundary(old_end));
    }
}
