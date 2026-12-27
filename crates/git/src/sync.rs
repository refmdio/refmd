//! Synchronizing a workspace with a branch (docs/git-sync.md,
//! "Synchronization").

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::GitError;
use crate::config::{Config, Data, FileState, HistoryEntry, Settings, State, credential_name};
use crate::host::{DocumentInfo, Host};
use crate::merge::{ConflictSide, has_conflict_markers, merge, resolve_conflicts};
use crate::object::{self, Kind, MODE_FILE, Object, ObjectId, Signature, Store};
use crate::paths::{Claimed, document_path, document_title};
use crate::protocol::{Depth, Remote, UploadSession};
use crate::tree::{self, File};

const MAX_HISTORY_ENTRIES: usize = 15;

/// Direction of a synchronization run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SyncMode {
    /// Bidirectional sync: fetch, 3-way merge, commit & push if needed.
    #[default]
    Both,
    /// Fetch and merge remote changes into RefMD without pushing.
    PullOnly,
    /// Commit and push local changes (still fetches/merges if remote moved,
    /// and holds push if conflicts occur).
    PushOnly,
}

/// Options controlling one synchronization run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncOptions {
    pub mode: SyncMode,
    /// Optional custom commit message; falls back to `Synchronize from RefMD`.
    pub commit_message: Option<String>,
}

/// A local workspace change not yet pushed to Git.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingChange {
    /// `"A"` (added), `"M"` (modified), or `"D"` (deleted).
    pub kind: &'static str,
    pub path: String,
    pub title: String,
    pub document: Option<String>,
}

/// A local note currently containing unresolved Git conflict markers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictDoc {
    pub document: String,
    pub title: String,
    pub path: String,
}

/// Zero-network inspection of local pending changes and unresolved conflicts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceInspection {
    pub tracked_count: usize,
    pub changes: Vec<PendingChange>,
    pub conflicts: Vec<ConflictDoc>,
}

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
    /// Whether pushing was held back because conflicts remain unresolved.
    pub push_held_for_conflicts: bool,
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
            parts.push(format!(
                "{} conflicts to resolve (push paused)",
                self.conflicts.len()
            ));
        } else if self.push_held_for_conflicts {
            parts.push("push paused until conflicts are resolved".into());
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

/// Returns whether a document listed by the host is a plain Markdown note
/// eligible for `.md` Git synchronization.
///
/// `refmd-engine` reports standard Markdown documents with `type: "markdown"`,
/// while minimal test hosts may omit `type` (`None`). Custom plugin document
/// types (e.g. `org.refmd.canvas/canvas`) and folders are skipped.
fn is_markdown_document(kind: Option<&str>) -> bool {
    matches!(kind, None | Some("" | "markdown"))
}

/// Evaluated workspace selection scope for a single inspection or sync run.
#[derive(Clone, Debug, Default)]
struct WorkspaceScope {
    selective: bool,
    explicitly_included_docs: BTreeSet<String>,
    selected_docs: BTreeSet<String>,
    all_docs: BTreeSet<String>,
    selected_folder_paths: Vec<Vec<String>>,
}

impl WorkspaceScope {
    async fn load(
        host: &mut dyn Host,
        config: Option<&Config>,
        workspace: &str,
        docs: &[DocumentInfo],
    ) -> Result<Self, GitError> {
        let mut all_docs = BTreeSet::new();
        for info in docs {
            if info.workspace == workspace && is_markdown_document(info.kind.as_deref()) {
                all_docs.insert(info.document.clone());
            }
        }
        let Some(cfg) = config.filter(|c| c.is_selective()) else {
            return Ok(Self {
                selective: false,
                selected_docs: all_docs.clone(),
                all_docs,
                ..Self::default()
            });
        };

        let mut folder_parents: BTreeMap<String, Option<String>> = BTreeMap::new();
        let mut selected_folder_paths: Vec<Vec<String>> = Vec::new();
        if !cfg.included_folders.is_empty()
            && let Some(folders) = host.folders(workspace).await?
        {
            for folder in folders {
                if folder.workspace != workspace {
                    continue;
                }
                if cfg.included_folders.contains(&folder.folder) {
                    let segments: Vec<String> = folder
                        .path
                        .split('/')
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect();
                    if !segments.is_empty() {
                        selected_folder_paths.push(segments);
                    }
                }
                folder_parents.insert(folder.folder, folder.parent);
            }
        }

        let mut selected_docs = BTreeSet::new();
        for info in docs {
            if info.workspace != workspace || !is_markdown_document(info.kind.as_deref()) {
                continue;
            }
            if cfg.includes_document(&info.document, info.parent.as_deref(), &folder_parents) {
                selected_docs.insert(info.document.clone());
            }
        }

        Ok(Self {
            selective: true,
            explicitly_included_docs: cfg.included_documents.clone().unwrap_or_default(),
            selected_docs,
            all_docs,
            selected_folder_paths,
        })
    }

    fn includes_local(&self, document_id: &str) -> bool {
        !self.selective || self.selected_docs.contains(document_id)
    }

    fn folder_segments_selected(&self, folders: &[String]) -> bool {
        self.selected_folder_paths
            .iter()
            .any(|prefix| folders.len() >= prefix.len() && folders[..prefix.len()] == prefix[..])
    }

    /// Whether a previously tracked `state.files` entry is currently in scope.
    ///
    /// Existing workspace notes that were unchecked in the tree dialog return
    /// `false` so they are left untouched on both RefMD and Git instead of
    /// being deleted from the repository.
    fn tracks_file_state(&self, file: &FileState) -> bool {
        if !self.selective {
            return true;
        }
        if self.all_docs.contains(&file.document) {
            return self.selected_docs.contains(&file.document);
        }
        if self.explicitly_included_docs.contains(&file.document) {
            return true;
        }
        let mut parts: Vec<String> = file.location.split('/').map(str::to_owned).collect();
        parts.pop();
        self.folder_segments_selected(&parts)
    }

    /// Whether a newly seen remote `.md` file path should be imported into
    /// RefMD. In selective mode only files inside a selected folder are
    /// imported; unrelated remote `.md` files (such as `README.md`) are
    /// preserved untouched in Git.
    fn includes_remote_path(&self, remote_path: &str) -> bool {
        if !self.selective {
            return true;
        }
        let folders = folder_titles(remote_path);
        self.folder_segments_selected(&folders)
    }
}

/// Inspects local documents against the last synchronized state without making
/// any network requests, returning any host read error instead of reporting
/// false deletions.
pub async fn try_inspect_workspace(
    host: &mut dyn Host,
    config: Option<&Config>,
    state: &State,
    workspace: &str,
) -> Result<WorkspaceInspection, GitError> {
    let docs = host.documents(Some(workspace)).await?;
    let scope = WorkspaceScope::load(host, config, workspace, &docs).await?;
    let mut locals: BTreeMap<String, Local> = BTreeMap::new();
    for info in docs {
        if info.workspace != workspace
            || !is_markdown_document(info.kind.as_deref())
            || !scope.includes_local(&info.document)
        {
            continue;
        }
        let text = host.document_text(&info.document).await?;
        let blob = blob_id(&text);
        locals.insert(info.document.clone(), Local { info, text, blob });
    }

    let mut tracked_by_doc: BTreeMap<&str, (&str, &FileState)> = BTreeMap::new();
    let mut tracked_count = 0usize;
    for (path, file) in &state.files {
        if scope.tracks_file_state(file) {
            tracked_by_doc.insert(file.document.as_str(), (path.as_str(), file));
            tracked_count += 1;
        }
    }

    let mut changes = Vec::new();
    let mut conflicts = Vec::new();

    for (doc_id, local) in &locals {
        if has_conflict_markers(&local.text) {
            let path = tracked_by_doc
                .get(doc_id.as_str())
                .map(|(p, _)| (*p).to_owned())
                .unwrap_or_else(|| format!("{}.md", local.info.path));
            conflicts.push(ConflictDoc {
                document: doc_id.clone(),
                title: local.info.title.clone(),
                path,
            });
        }
        if state.excluded.contains(doc_id) {
            continue;
        }
        match tracked_by_doc.get(doc_id.as_str()) {
            Some((path, file)) => {
                if local.blob.to_hex() != file.blob || local.info.path != file.location {
                    changes.push(PendingChange {
                        kind: "M",
                        path: (*path).to_owned(),
                        title: local.info.title.clone(),
                        document: Some(doc_id.clone()),
                    });
                }
            }
            None => {
                changes.push(PendingChange {
                    kind: "A",
                    path: format!("{}.md", local.info.path),
                    title: local.info.title.clone(),
                    document: Some(doc_id.clone()),
                });
            }
        }
    }

    for (path, file) in &state.files {
        if scope.tracks_file_state(file) && !locals.contains_key(&file.document) {
            changes.push(PendingChange {
                kind: "D",
                path: path.clone(),
                title: document_title(path).unwrap_or_else(|| file.location.clone()),
                document: None,
            });
        }
    }

    changes.sort_by(|a, b| a.path.cmp(&b.path));
    conflicts.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(WorkspaceInspection {
        tracked_count,
        changes,
        conflicts,
    })
}

/// Inspects local documents against the last synchronized state without making
/// any network requests. Returns an empty inspection if reading the host fails.
pub async fn inspect_workspace(
    host: &mut dyn Host,
    config: Option<&Config>,
    state: &State,
    workspace: &str,
) -> WorkspaceInspection {
    try_inspect_workspace(host, config, state, workspace)
        .await
        .unwrap_or_default()
}

/// Resolves all conflict markers in `document` by keeping `side` (`Ours` = RefMD
/// or `Theirs` = Git).
pub async fn resolve_document_conflict(
    host: &mut dyn Host,
    document: &str,
    side: ConflictSide,
) -> Result<bool, GitError> {
    let text = host.document_text(document).await?;
    if !has_conflict_markers(&text) {
        return Ok(false);
    }
    let resolved = resolve_conflicts(&text, side);
    if resolved != text {
        edit(host, document, &text, &resolved).await?;
    }
    Ok(true)
}

/// The effective configuration of a workspace.
pub async fn config(
    host: &mut dyn Host,
    settings: &Settings,
    workspace: &str,
) -> Result<(Data, Config), GitError> {
    let data: Data = match host.data_get(workspace).await? {
        Value::Null => Data::default(),
        value => serde_json::from_value(value)
            .map_err(|err| GitError::corrupt(format!("corrupt git sync state: {err}")))?,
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
pub async fn synchronize(
    host: &mut dyn Host,
    settings: &Settings,
    workspace: &str,
) -> Result<Outcome, GitError> {
    synchronize_with(host, settings, workspace, SyncOptions::default()).await
}

/// Synchronizes `workspace` with explicit [`SyncOptions`] (`Both`, `PullOnly`,
/// `PushOnly`, and optional custom commit message).
pub async fn synchronize_with(
    host: &mut dyn Host,
    settings: &Settings,
    workspace: &str,
    options: SyncOptions,
) -> Result<Outcome, GitError> {
    let mut attempts = 0;
    loop {
        attempts += 1;
        match run(host, settings, workspace, &options).await {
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

async fn run(
    host: &mut dyn Host,
    settings: &Settings,
    workspace: &str,
    options: &SyncOptions,
) -> Result<Outcome, GitError> {
    let (data, config) = config(host, settings, workspace).await?;
    let state = data.state.clone();
    let secret = host.credential(&credential_name(workspace)).await?;
    let mut remote = Remote::from_config(&config, secret)?;
    let (head, session) = remote.branch(host, &config.branch).await?;

    let (scope, locals) = load_local_documents(host, workspace, &config).await?;
    let base_commit = state
        .commit
        .as_deref()
        .map(|hex| ObjectId::from_hex(hex.as_bytes()))
        .transpose()?;
    let remote_moved = head != base_commit;
    let local_moved = local_changes(&state, &locals, &scope);
    let has_existing_conflicts = locals.values().any(|l| has_conflict_markers(&l.text));
    if options.mode == SyncMode::PullOnly && !remote_moved {
        return Ok(Outcome::default());
    }
    if !remote_moved && !local_moved {
        return Ok(Outcome {
            push_held_for_conflicts: has_existing_conflicts,
            ..Outcome::default()
        });
    }

    let (mut store, head_tree, head_time, pulled_commits) = fetch_head_state(
        host,
        &mut remote,
        &session,
        head,
        base_commit,
        remote_moved,
        state.time,
    )
    .await?;
    let remote_files = match head_tree {
        Some(tree) => tree::files(&store, tree, &config.folder)?,
        None => BTreeMap::new(),
    };

    let mut outcome = Outcome::default();
    let mut base_texts = BaseTexts {
        base_commit,
        fetched: false,
    };
    let plan = plan(PlanContext {
        state: &state,
        scope: &scope,
        locals: &locals,
        remote_files: &remote_files,
        store: &mut store,
        base_texts: &mut base_texts,
        remote: &mut remote,
        host,
        session: &session,
        outcome: &mut outcome,
    })
    .await?;

    let (commit_id, commit_time, pushed_entry) = maybe_commit_and_push(
        PushParams {
            host,
            settings,
            config: &config,
            options,
            remote: &mut remote,
            store: &store,
            remote_files: &remote_files,
            plan: &plan,
            head,
            head_tree,
            head_time,
        },
        &mut outcome,
    )
    .await?;

    let pushed_to_remote = outcome.pushed.is_some();
    let new_files = apply_plan_to_workspace(
        ApplyPlanParams {
            host,
            workspace,
            locals: &locals,
            remote_files: &remote_files,
            pushed_to_remote,
        },
        plan.files,
        plan.retained_state,
        &mut outcome,
    )
    .await?;

    let history = merge_history(pushed_entry, pulled_commits, state.history);
    let synced_at = host.now().or(remote.server_time).or(Some(commit_time));
    let state = State {
        commit: commit_id.map(|id| id.to_hex()),
        time: commit_time,
        synced_at,
        files: new_files,
        excluded: plan.excluded,
        history,
    };
    host.data_set(
        workspace,
        &serde_json::to_value(Data {
            config: data.config,
            state,
        })
        .expect("JSON"),
    )
    .await?;

    notify_sync_outcome(host, &outcome).await?;
    Ok(outcome)
}

async fn load_local_documents(
    host: &mut dyn Host,
    workspace: &str,
    config: &Config,
) -> Result<(WorkspaceScope, BTreeMap<String, Local>), GitError> {
    let all_docs = host.documents(Some(workspace)).await?;
    let scope = WorkspaceScope::load(host, Some(config), workspace, &all_docs).await?;
    let mut locals: BTreeMap<String, Local> = BTreeMap::new();
    for info in all_docs {
        if info.workspace != workspace
            || !is_markdown_document(info.kind.as_deref())
            || !scope.includes_local(&info.document)
        {
            continue;
        }
        let text = host.document_text(&info.document).await?;
        let blob = blob_id(&text);
        locals.insert(info.document.clone(), Local { info, text, blob });
    }
    Ok((scope, locals))
}

async fn fetch_head_state(
    host: &mut dyn Host,
    remote: &mut Remote,
    session: &UploadSession,
    head: Option<ObjectId>,
    base_commit: Option<ObjectId>,
    remote_moved: bool,
    state_time: i64,
) -> Result<(Store, Option<ObjectId>, i64, Vec<HistoryEntry>), GitError> {
    let Some(head) = head else {
        return Ok((Store::new(), None, 0, Vec::new()));
    };
    let depth = match base_commit {
        Some(_) if remote_moved => Depth::Since(state_time.saturating_sub(1)),
        _ => Depth::One,
    };
    let store = remote.fetch(host, session, head, depth).await?;
    let commit = store
        .get(&head)
        .ok_or_else(|| GitError::corrupt("the fetched commit is missing"))?;
    let commit = object::parse_commit(&commit.data)?;
    let pulled_commits = collect_commit_history(&store, head, 10);
    Ok((store, Some(commit.tree), commit.time, pulled_commits))
}

struct PushParams<'a> {
    host: &'a mut dyn Host,
    settings: &'a Settings,
    config: &'a Config,
    options: &'a SyncOptions,
    remote: &'a mut Remote,
    store: &'a Store,
    remote_files: &'a BTreeMap<String, File>,
    plan: &'a Plan,
    head: Option<ObjectId>,
    head_tree: Option<ObjectId>,
    head_time: i64,
}

async fn maybe_commit_and_push(
    params: PushParams<'_>,
    outcome: &mut Outcome,
) -> Result<(Option<ObjectId>, i64, Option<HistoryEntry>), GitError> {
    let PushParams {
        host,
        settings,
        config,
        options,
        remote,
        store,
        remote_files,
        plan,
        head,
        head_tree,
        head_time,
    } = params;

    let any_unresolved_conflicts = !outcome.conflicts.is_empty()
        || plan
            .files
            .values()
            .any(|planned| has_conflict_markers(&planned.text));

    let mut files: BTreeMap<String, File> = remote_files
        .iter()
        .filter(|(path, _)| document_title(path).is_none() || plan.preserved_remote.contains(*path))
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
    let pending_exports = plan
        .files
        .iter()
        .filter(|(path, planned)| {
            remote_files.get(*path).map(|(_, id)| *id) != Some(blob_id(&planned.text))
        })
        .count();
    let removed_files = remote_files
        .keys()
        .filter(|path| {
            document_title(path).is_some()
                && !plan.files.contains_key(*path)
                && !plan.preserved_remote.contains(*path)
        })
        .count();

    let want_push = options.mode != SyncMode::PullOnly
        && (pending_exports > 0 || removed_files > 0 || (head.is_none() && !plan.files.is_empty()));
    if want_push && any_unresolved_conflicts {
        outcome.push_held_for_conflicts = true;
        return Ok((head, head_time, None));
    }
    if !want_push {
        return Ok((head, head_time, None));
    }

    let root = tree::write(store, head_tree, &config.folder, &files, &mut created)?;
    if Some(root) == head_tree {
        return Ok((head, head_time, None));
    }

    let (name, email) = settings.author();
    let time = host
        .now()
        .or(remote.server_time)
        .unwrap_or(head_time + 1)
        .max(head_time);
    let parents: Vec<ObjectId> = head.into_iter().collect();
    let subject = options
        .commit_message
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Synchronize from RefMD");
    let message = format!("{subject}\n");
    let commit = Object::new(
        Kind::Commit,
        object::encode_commit(
            root,
            &parents,
            &Signature {
                name: name.clone(),
                email,
                time,
            },
            &message,
        ),
    );
    let id = commit.id();
    created.push(commit);
    created.retain(|object| !store.contains_key(&object.id()));
    remote
        .push(
            host,
            &config.branch,
            head.unwrap_or(ObjectId::ZERO),
            id,
            &created,
        )
        .await?;
    outcome.exported = pending_exports;
    outcome.pushed = Some(id.to_hex());
    let pushed_entry = HistoryEntry {
        commit: id.to_hex(),
        subject: subject.to_owned(),
        author: name,
        time,
    };
    Ok((Some(id), time, Some(pushed_entry)))
}

struct ApplyPlanParams<'a> {
    host: &'a mut dyn Host,
    workspace: &'a str,
    locals: &'a BTreeMap<String, Local>,
    remote_files: &'a BTreeMap<String, File>,
    pushed_to_remote: bool,
}

async fn apply_plan_to_workspace(
    params: ApplyPlanParams<'_>,
    planned_files: BTreeMap<String, Planned>,
    mut new_files: BTreeMap<String, FileState>,
    outcome: &mut Outcome,
) -> Result<BTreeMap<String, FileState>, GitError> {
    let ApplyPlanParams {
        host,
        workspace,
        locals,
        remote_files,
        pushed_to_remote,
    } = params;
    let mut created_documents = Vec::new();
    let mut folders = Folders::default();
    for (path, planned) in planned_files {
        let document = match planned.document {
            Some(document) => {
                let local = &locals[&document];
                if local.text != planned.text {
                    edit(host, &document, &local.text, &planned.text).await?;
                    outcome.updated += 1;
                }
                document
            }
            None => {
                let parent = folders.parent(host, workspace, &planned.folders).await?;
                let document = host
                    .create_document(workspace, parent.as_deref(), &planned.title, &planned.text)
                    .await?;
                outcome.created += 1;
                created_documents.push(document.clone());
                document
            }
        };
        if pushed_to_remote {
            new_files.insert(
                path,
                FileState {
                    blob: blob_id(&planned.text).to_hex(),
                    document,
                    location: planned.location,
                },
            );
        } else if let Some((_, remote_id)) = remote_files.get(&path) {
            // When Push was skipped (PullOnly or held for conflicts), record
            // the remote blob so unresolved/unpushed local edits remain marked
            // as pending changes for the next Push/Sync.
            new_files.insert(
                path,
                FileState {
                    blob: remote_id.to_hex(),
                    document,
                    location: planned.location,
                },
            );
        }
    }
    if !created_documents.is_empty() {
        // Record where the client put the new documents.
        let locations: BTreeMap<String, String> = host
            .documents(Some(workspace))
            .await?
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
    Ok(new_files)
}

fn merge_history(
    pushed_entry: Option<HistoryEntry>,
    pulled_commits: Vec<HistoryEntry>,
    previous_history: Vec<HistoryEntry>,
) -> Vec<HistoryEntry> {
    let mut history = Vec::new();
    if let Some(entry) = pushed_entry {
        history.push(entry);
    }
    for entry in pulled_commits {
        if !history.iter().any(|h| h.commit == entry.commit) {
            history.push(entry);
        }
    }
    for entry in previous_history {
        if !history.iter().any(|h| h.commit == entry.commit) {
            history.push(entry);
        }
    }
    history.truncate(MAX_HISTORY_ENTRIES);
    history
}

async fn notify_sync_outcome(host: &mut dyn Host, outcome: &Outcome) -> Result<(), GitError> {
    if !outcome.conflicts.is_empty() {
        let body = format!(
            "Changes made in RefMD and in Git overlap in: {}. Both versions are kept between conflict markers and pushing is paused until resolved.",
            outcome.conflicts.join(", ")
        );
        host.notify("Git conflicts", &body).await?;
    }
    if !outcome.removed.is_empty() {
        let body = format!(
            "These documents were deleted in Git and are no longer synchronized: {}.",
            outcome.removed.join(", ")
        );
        host.notify("Documents removed from Git", &body).await?;
    }
    Ok(())
}

fn collect_commit_history(store: &Store, tip: ObjectId, max: usize) -> Vec<HistoryEntry> {
    let mut entries = Vec::new();
    let mut cursor = Some(tip);
    while let Some(id) = cursor {
        if entries.len() >= max {
            break;
        }
        let Some(obj) = store.get(&id) else {
            break;
        };
        let Ok(commit) = object::parse_commit(&obj.data) else {
            break;
        };
        entries.push(HistoryEntry {
            commit: id.to_hex(),
            subject: if commit.subject.is_empty() {
                "(no message)".into()
            } else {
                commit.subject
            },
            author: commit.author,
            time: commit.time,
        });
        cursor = commit.parents.first().copied();
    }
    entries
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
    async fn parent(
        &mut self,
        host: &mut dyn Host,
        workspace: &str,
        titles: &[String],
    ) -> Result<Option<String>, GitError> {
        if titles.is_empty() {
            return Ok(None);
        }
        if self.paths.is_none() {
            let listed = host.folders(workspace).await?;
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
                    let id = host
                        .create_folder(workspace, parent.as_deref(), &titles[depth - 1])
                        .await?;
                    paths.insert(path, id.clone());
                    id
                }
            };
            parent = Some(id);
        }
        Ok(parent)
    }
}

/// Whether the in-scope documents differ from the last synchronization.
fn local_changes(state: &State, locals: &BTreeMap<String, Local>, scope: &WorkspaceScope) -> bool {
    let bound: BTreeSet<&str> = state
        .files
        .values()
        .filter(|file| scope.tracks_file_state(file))
        .map(|file| file.document.as_str())
        .collect();
    let changed = state
        .files
        .values()
        .filter(|file| scope.tracks_file_state(file))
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
    /// Remote `.md` paths outside the active selection that must be preserved
    /// untouched in the Git tree.
    preserved_remote: BTreeSet<String>,
    /// Previously tracked `state.files` entries outside the active selection,
    /// retained so re-selecting them later keeps their 3-way merge base.
    retained_state: BTreeMap<String, FileState>,
}

/// Retrieves the content of base blobs, fetching the base commit once if the
/// fetched history does not include it.
struct BaseTexts {
    base_commit: Option<ObjectId>,
    fetched: bool,
}

impl BaseTexts {
    async fn text(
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
            if let Ok(objects) = remote.fetch(host, session, base, Depth::One).await {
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

struct PlanContext<'a> {
    state: &'a State,
    scope: &'a WorkspaceScope,
    locals: &'a BTreeMap<String, Local>,
    remote_files: &'a BTreeMap<String, File>,
    store: &'a mut Store,
    base_texts: &'a mut BaseTexts,
    remote: &'a mut Remote,
    host: &'a mut dyn Host,
    session: &'a UploadSession,
    outcome: &'a mut Outcome,
}

async fn plan(ctx: PlanContext<'_>) -> Result<Plan, GitError> {
    let PlanContext {
        state,
        scope,
        locals,
        remote_files,
        store,
        base_texts,
        remote,
        host,
        session,
        outcome,
    } = ctx;
    let mut files: BTreeMap<String, Planned> = BTreeMap::new();
    let mut excluded = state.excluded.clone();
    let mut preserved_remote: BTreeSet<String> = BTreeSet::new();
    let mut retained_state: BTreeMap<String, FileState> = BTreeMap::new();
    let mut claimed = Claimed::default();
    let remote_documents: BTreeMap<&String, ObjectId> = remote_files
        .iter()
        .filter(|(path, _)| document_title(path).is_some())
        .map(|(path, (_, id))| (path, *id))
        .collect();
    let mut handled_remote: BTreeSet<String> = BTreeSet::new();

    // Paths that bound documents keep, preserved unselected paths, and new
    // files in the repository, are claimed before new documents choose theirs.
    let bound_documents: BTreeSet<&str> = state
        .files
        .values()
        .filter(|file| scope.tracks_file_state(file))
        .map(|file| file.document.as_str())
        .collect();
    for (path, file) in &state.files {
        if !scope.tracks_file_state(file)
            || locals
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
        if !scope.tracks_file_state(file) {
            if remote_documents.contains_key(base_path) {
                handled_remote.insert(base_path.clone());
                preserved_remote.insert(base_path.clone());
            }
            retained_state.insert(base_path.clone(), file.clone());
            continue;
        }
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
                    let base = base_texts
                        .text(base_blob, store, remote, host, session)
                        .await;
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

    // Files added in the repository become documents (when inside the active
    // sync scope; out-of-scope remote files are preserved verbatim in Git).
    for (path, id) in &remote_documents {
        if handled_remote.contains(*path)
            || files.contains_key(*path)
            || state.files.contains_key(*path)
        {
            continue;
        }
        if !scope.includes_remote_path(path) {
            preserved_remote.insert((*path).clone());
            continue;
        }
        let object = store.get(id).ok_or_else(|| {
            GitError::corrupt(format!("blob {id} missing from the fetched objects"))
        })?;
        if object.kind != Kind::Blob {
            return Err(GitError::corrupt(format!(
                "expected blob for {id}, found {:?}",
                object.kind
            )));
        }
        let Ok(text) = String::from_utf8(object.data.clone()) else {
            preserved_remote.insert((*path).clone());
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
    Ok(Plan {
        files,
        excluded,
        preserved_remote,
        retained_state,
    })
}

/// Edits a document from `old` to `new`, replacing only the part between
/// their common prefix and suffix, so that collaborators' cursors elsewhere
/// stay in place.
async fn edit(host: &mut dyn Host, document: &str, old: &str, new: &str) -> Result<(), GitError> {
    let (start, old_end, new_end) = changed_range(old, new);
    host.edit_document(document, start, old_end, &new[start..new_end])
        .await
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

    #[test]
    fn markdown_document_filter_accepts_engine_markdown_kind_and_skips_custom_types() {
        assert!(is_markdown_document(None));
        assert!(is_markdown_document(Some("")));
        assert!(is_markdown_document(Some("markdown")));
        assert!(!is_markdown_document(Some("folder")));
        assert!(!is_markdown_document(Some("org.refmd.canvas/canvas")));
        assert!(!is_markdown_document(Some("org.refmd.bases/base")));
    }

    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        match future.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(out) => out,
            std::task::Poll::Pending => panic!("stub test future unexpectedly yielded Pending"),
        }
    }

    #[test]
    fn selective_scope_inspects_only_selected_documents_and_folders() {
        use crate::host::{FolderInfo, HostFuture, HttpRequest, HttpResponse};

        struct StubHost {
            docs: Vec<DocumentInfo>,
            folders: Vec<FolderInfo>,
            texts: BTreeMap<String, String>,
        }

        impl Host for StubHost {
            fn documents<'a>(
                &'a mut self,
                _workspace: Option<&'a str>,
            ) -> HostFuture<'a, Vec<DocumentInfo>> {
                let docs = self.docs.clone();
                Box::pin(async move { Ok(docs) })
            }
            fn document_text<'a>(&'a mut self, document: &'a str) -> HostFuture<'a, String> {
                let text = self.texts.get(document).cloned().unwrap_or_default();
                Box::pin(async move { Ok(text) })
            }
            fn folders<'a>(
                &'a mut self,
                _workspace: &'a str,
            ) -> HostFuture<'a, Option<Vec<FolderInfo>>> {
                let folders = self.folders.clone();
                Box::pin(async move { Ok(Some(folders)) })
            }
            fn create_folder<'a>(
                &'a mut self,
                _: &'a str,
                _: Option<&'a str>,
                _: &'a str,
            ) -> HostFuture<'a, String> {
                Box::pin(async { unreachable!() })
            }
            fn create_document<'a>(
                &'a mut self,
                _: &'a str,
                _: Option<&'a str>,
                _: &'a str,
                _: &'a str,
            ) -> HostFuture<'a, String> {
                Box::pin(async { unreachable!() })
            }
            fn edit_document<'a>(
                &'a mut self,
                _: &'a str,
                _: usize,
                _: usize,
                _: &'a str,
            ) -> HostFuture<'a, ()> {
                Box::pin(async { Ok(()) })
            }
            fn data_get<'a>(&'a mut self, _: &'a str) -> HostFuture<'a, Value> {
                Box::pin(async { Ok(Value::Null) })
            }
            fn data_set<'a>(&'a mut self, _: &'a str, _: &'a Value) -> HostFuture<'a, ()> {
                Box::pin(async { Ok(()) })
            }
            fn fetch<'a>(&'a mut self, _: &'a HttpRequest) -> HostFuture<'a, HttpResponse> {
                Box::pin(async { unreachable!() })
            }
            fn credential<'a>(&'a mut self, _: &'a str) -> HostFuture<'a, Option<String>> {
                Box::pin(async { Ok(None) })
            }
            fn set_credential<'a>(
                &'a mut self,
                _: &'a str,
                _: Option<&'a str>,
            ) -> HostFuture<'a, ()> {
                Box::pin(async { Ok(()) })
            }
            fn notify<'a>(&'a mut self, _: &'a str, _: &'a str) -> HostFuture<'a, ()> {
                Box::pin(async { Ok(()) })
            }
            fn now(&mut self) -> Option<i64> {
                Some(1)
            }
        }

        let mut host = StubHost {
            folders: vec![
                FolderInfo {
                    workspace: "ws".into(),
                    folder: "ws.f1".into(),
                    parent: None,
                    path: "Notes".into(),
                    title: "Notes".into(),
                },
                FolderInfo {
                    workspace: "ws".into(),
                    folder: "ws.f2".into(),
                    parent: Some("ws.f1".into()),
                    path: "Notes/Deep".into(),
                    title: "Deep".into(),
                },
            ],
            docs: vec![
                DocumentInfo {
                    workspace: "ws".into(),
                    document: "ws.d1".into(),
                    parent: None,
                    path: "Picked".into(),
                    title: "Picked".into(),
                    kind: Some("markdown".into()),
                },
                DocumentInfo {
                    workspace: "ws".into(),
                    document: "ws.d2".into(),
                    parent: None,
                    path: "Skipped".into(),
                    title: "Skipped".into(),
                    kind: Some("markdown".into()),
                },
                DocumentInfo {
                    workspace: "ws".into(),
                    document: "ws.d3".into(),
                    parent: Some("ws.f2".into()),
                    path: "Notes/Deep/Nested".into(),
                    title: "Nested".into(),
                    kind: Some("markdown".into()),
                },
            ],
            texts: BTreeMap::from([
                ("ws.d1".into(), "one".into()),
                ("ws.d2".into(), "two".into()),
                ("ws.d3".into(), "three".into()),
            ]),
        };

        // Previously synced `ws.d2`, now unchecked -> must NOT appear as deleted (`D`).
        let mut state = State::default();
        state.files.insert(
            "Skipped.md".into(),
            FileState {
                blob: blob_id("two").to_hex(),
                document: "ws.d2".into(),
                location: "Skipped".into(),
            },
        );
        let cfg = Config {
            url: "https://example.com/org/repo.git".into(),
            branch: "main".into(),
            included_documents: Some(BTreeSet::from(["ws.d1".into()])),
            included_folders: BTreeSet::from(["ws.f1".into()]),
            ..Config::default()
        };

        let inspection = block_on(inspect_workspace(&mut host, Some(&cfg), &state, "ws"));
        assert_eq!(inspection.tracked_count, 0);
        let paths: Vec<(&str, &str)> = inspection
            .changes
            .iter()
            .map(|c| (c.kind, c.path.as_str()))
            .collect();
        assert_eq!(
            paths,
            vec![("A", "Notes/Deep/Nested.md"), ("A", "Picked.md")]
        );

        // Scope also filters remote paths: inside `Notes` is included, `README.md` is not.
        let docs = host.docs.clone();
        let scope = block_on(WorkspaceScope::load(&mut host, Some(&cfg), "ws", &docs)).unwrap();
        assert!(scope.includes_remote_path("Notes/FromGit.md"));
        assert!(scope.includes_remote_path("Notes/Deep/Sub.md"));
        assert!(!scope.includes_remote_path("README.md"));
        assert!(!scope.includes_remote_path("Other/Doc.md"));
        assert!(!scope.tracks_file_state(&state.files["Skipped.md"]));
    }
}
