//! Reads that the user interface needs, and the re-evaluation of objects that
//! waited for other logs.

use std::collections::BTreeSet;

use refmd_protocol::authorization::{Operation, PrivateSettings};
use refmd_protocol::sync::{AnyObject, Object};
use refmd_protocol::wire::{Id, decode};
use rusqlite::params;

use crate::engine::{Changes, Status};
use crate::{Engine, Error, Scope, account, outbox};

/// A workspace this account belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceSummary {
    pub workspace: Id,
    /// The workspace's name, once this device holds the key that decrypts it.
    pub name: Option<String>,
    /// Created on this device and not yet stored by the server.
    pub pending: bool,
    /// Whether this device may change its documents: the member's role and,
    /// for a device with limited access, its scope allow editing.
    pub can_edit: bool,
    /// Whether this workspace has no other members besides this account.
    pub personal: bool,
    /// Bitmask of [`refmd_protocol::authorization::Permission`] granted to this
    /// device in the workspace.
    pub permissions: u16,
    /// Whether another account holds the Owner role in this workspace.
    pub owned_by_other: bool,
    /// Display name or attested email of an owner other than this account,
    /// when known on this device.
    pub owner_name: Option<String>,
}

/// A document or folder of a workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentSummary {
    pub resource: Id,
    pub title: String,
    pub kind: String,
    pub parent: Option<Id>,
    /// When it was moved to the trash, if it is there.
    pub trashed: Option<u64>,
}

/// A search hit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub workspace: Id,
    pub resource: Id,
    pub title: String,
    /// Optional matching body excerpt around the first matched line.
    pub snippet: Option<String>,
    /// 1-based line number of the first body match, when matched in body text.
    pub line: Option<usize>,
}

/// How many changed documents a search indexes before it answers, at most.
const SEARCH_INDEX_STEP: usize = 32;
/// Cumulative body byte ceiling for synchronous pre-search indexing (`search()`),
/// always indexing at least 1 pending document so tiny notes finish in < 1 ms
/// while 100 KiB+ notes never stall interactive search RPCs.
const SEARCH_INDEX_BYTE_BUDGET: usize = 128 * 1024;

/// Maximum documents indexed in one background FTS5 slice (`index_in_background`).
const BACKGROUND_INDEX_STEP: usize = 8;
/// Cumulative body byte ceiling per background FTS5 slice (`index_in_background`),
/// keeping each Web Worker turn under ~25 ms even on 100 KiB–1 MiB documents.
const BACKGROUND_INDEX_BYTE_BUDGET: usize = 256 * 1024;

impl Engine {
    /// The account of this device, once it exists.
    pub fn account(&self) -> Result<Option<Id>, Error> {
        account::account_id(self.store())
    }

    /// The workspaces whose latest verified state has this account as a
    /// member, by name.
    pub fn workspaces(&self) -> Result<Vec<WorkspaceSummary>, Error> {
        let Some(account) = self.account()? else {
            return Ok(Vec::new());
        };
        let mut workspaces: Vec<WorkspaceSummary> = self
            .workspace_ids()
            .into_iter()
            .filter(|workspace| {
                self.workspace(workspace).is_some_and(|view| {
                    let current = view.current_state();
                    !current.deleted && current.members.contains_key(&account)
                })
            })
            .map(|workspace| {
                let (personal, owned_by_other, owner_name) = self
                    .workspace(&workspace)
                    .map(|view| {
                        let members = &view.current_state().members;
                        let personal = members.len() <= 1;
                        let mut other_owners: Vec<Id> = members
                            .iter()
                            .filter(|(member_id, member)| {
                                **member_id != account && member.role == Id::OWNER_ROLE
                            })
                            .map(|(member_id, _)| *member_id)
                            .collect();
                        other_owners.sort();
                        let owned_by_other = !other_owners.is_empty();
                        let owner_name = other_owners
                            .iter()
                            .find_map(|owner| self.person_name(*owner));
                        (personal, owned_by_other, owner_name)
                    })
                    .unwrap_or((false, false, None));
                let perms = self
                    .permissions(workspace)
                    .unwrap_or(refmd_protocol::authorization::Permissions::NONE);
                WorkspaceSummary {
                    workspace,
                    name: self.workspace_name(workspace),
                    pending: false,
                    can_edit: perms.contains(refmd_protocol::authorization::Permission::Edit),
                    personal,
                    permissions: perms.bits(),
                    owned_by_other,
                    owner_name,
                }
            })
            .collect();
        for (workspace, name) in self.pending_workspaces()? {
            if !workspaces.iter().any(|known| known.workspace == workspace) {
                workspaces.push(WorkspaceSummary {
                    workspace,
                    name,
                    pending: true,
                    can_edit: true,
                    personal: true,
                    permissions: refmd_protocol::authorization::Permissions::ALL.bits(),
                    owned_by_other: false,
                    owner_name: None,
                });
            }
        }
        workspaces.sort_by(|a, b| {
            a.name
                .cmp(&b.name)
                .then(b.personal.cmp(&a.personal))
                .then(a.owned_by_other.cmp(&b.owned_by_other))
                .then(a.owner_name.cmp(&b.owner_name))
                .then(a.workspace.cmp(&b.workspace))
        });
        Ok(workspaces)
    }

    /// Workspaces whose creation entry waits in the outbox, with the names
    /// this device gave them.
    fn pending_workspaces(&self) -> Result<Vec<(Id, Option<String>)>, Error> {
        let mut pending = Vec::new();
        for scope in self.scopes_with_outbox()? {
            let Scope::Workspace(workspace) = scope else {
                continue;
            };
            if self.workspace(&workspace).is_some() {
                continue;
            }
            for queued in outbox::pending(self.store().connection(), scope)? {
                for object in &queued.submission.objects {
                    match object.parse() {
                        Ok(AnyObject::AuthorizationEntry(entry))
                            if matches!(entry.tbs.operation, Operation::CreateWorkspace(_)) =>
                        {
                            if let Operation::CreateWorkspace(creation) = &entry.tbs.operation {
                                let name = self
                                    .decrypt_legacy_workspace_metadata(
                                        workspace,
                                        &creation.settings.private_settings,
                                    )
                                    .ok()
                                    .and_then(|plaintext| {
                                        decode::<PrivateSettings>(&plaintext).ok()
                                    })
                                    .and_then(|settings| String::from_utf8(settings.name).ok());
                                pending.push((workspace, name));
                            }
                        }
                        Ok(AnyObject::AuthorizationEntryV2(entry)) => {
                            if let refmd_protocol::federation::OperationV2::CreateWorkspace(
                                creation,
                            ) = &entry.tbs.operation
                            {
                                let name = self
                                    .decrypt_workspace_metadata(
                                        workspace,
                                        &creation.settings.private_settings,
                                    )
                                    .ok()
                                    .and_then(|plaintext| {
                                        decode::<PrivateSettings>(&plaintext).ok()
                                    })
                                    .and_then(|settings| String::from_utf8(settings.name).ok());
                                pending.push((workspace, name));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        Ok(pending)
    }

    /// The name of a workspace, decrypted from its settings.
    pub fn workspace_name(&self, workspace: Id) -> Option<String> {
        String::from_utf8(self.private_settings(workspace)?.name).ok()
    }

    pub(crate) fn private_settings(&self, workspace: Id) -> Option<PrivateSettings> {
        let view = self.workspace(&workspace)?;
        let metadata = &view.current_state().private_settings;
        let plaintext = self.decrypt_resolved_metadata(workspace, metadata).ok()?;
        decode(&plaintext).ok()
    }

    /// The documents and folders of a workspace stored on this device, by
    /// title.
    pub fn documents(&self, workspace: Id) -> Result<Vec<DocumentSummary>, Error> {
        visible_documents_in(self.store().connection(), workspace)
    }

    /// Every document and folder of a workspace stored on this device,
    /// including those in the trash.
    pub fn all_documents(&self, workspace: Id) -> Result<Vec<DocumentSummary>, Error> {
        all_documents_in(self.store().connection(), workspace)
    }

    /// Searches the titles and bodies of every document on this device.
    pub fn search(&self, query: &str) -> Result<Vec<SearchHit>, Error> {
        // Only the workspaces the account belongs to are searched: a device
        // keeps what it held of a workspace its account was removed from,
        // and its search must not reveal it. Documents in the trash, or
        // beneath a folder there, are not found.
        let member: BTreeSet<Id> = self
            .workspaces()?
            .into_iter()
            .map(|workspace| workspace.workspace)
            .collect();
        search_in(self.store().connection(), query, &member)
    }

    /// Whether this device holds the collaborative state of a document. A
    /// document of a workspace the catch-up has not reached yet is fetched
    /// when it is opened (sync, section 8.2).
    pub fn holds_document(&self, workspace: Id, resource: Id) -> Result<bool, Error> {
        Ok(crate::document::is_stored(
            self.store().connection(),
            workspace,
            resource,
        )?)
    }

    /// Indexes the documents changed since they were last indexed for
    /// search, and returns how many it indexed. Searching does this first.
    pub fn index_documents(&self) -> Result<usize, Error> {
        crate::document::index_pending(self.store().connection(), None)
    }

    /// Indexes the next changed documents, for clients that index while
    /// idle: bounded to at most 8 documents and 256 KiB of body text per slice
    /// (always advancing by at least 1 document). Clients call it again at once
    /// while it returns true, yielding in between, so that the engine worker
    /// is never held long.
    pub fn index_in_background(&self) -> Result<bool, Error> {
        let pending = self.index_pending_count()?;
        if pending == 0 {
            return Ok(false);
        }
        let indexed = crate::document::index_pending_bounded(
            self.store().connection(),
            Some(BACKGROUND_INDEX_STEP),
            Some(BACKGROUND_INDEX_BYTE_BUDGET),
        )?;
        Ok(pending > indexed as u64)
    }

    /// How many changed documents wait to be indexed for search. Until none
    /// do, searches may miss some of them.
    pub fn index_pending_count(&self) -> Result<u64, Error> {
        index_pending_count_in(self.store().connection())
    }

    /// Indexes at most `limit` of the documents changed since they were last
    /// indexed, for clients that index a few at a time while idle so that
    /// searches stay fast. Returns how many it indexed.
    pub fn index_some_documents(&self, limit: usize) -> Result<usize, Error> {
        crate::document::index_pending(self.store().connection(), Some(limit))
    }

    /// The stored records of an account's log, in order.
    pub fn account_records(
        &self,
        account: Id,
    ) -> Result<Vec<refmd_protocol::account::AccountRecord>, Error> {
        let mut statement = self
            .store()
            .connection()
            .prepare("SELECT record FROM account_records WHERE account = ?1 ORDER BY sequence")?;
        let rows =
            statement.query_map(params![account.0.to_vec()], |row| row.get::<_, Vec<u8>>(0))?;
        let mut records = Vec::new();
        for row in rows {
            records.push(decode(&row?)?);
        }
        Ok(records)
    }

    /// The scopes with submissions waiting in the outbox.
    pub fn scopes_with_outbox(&self) -> Result<Vec<Scope>, Error> {
        let mut statement = self
            .store()
            .connection()
            .prepare("SELECT DISTINCT scope_kind, scope_id FROM outbox ORDER BY scope_kind")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        let mut scopes = Vec::new();
        for row in rows {
            let (kind, id) = row?;
            let Ok(id) = id.try_into() else { continue };
            scopes.push(match kind {
                0 => Scope::Account(Id(id)),
                _ => Scope::Workspace(Id(id)),
            });
        }
        Ok(scopes)
    }

    /// Whether a scope has submissions waiting in the outbox.
    pub fn has_outbox(&self, scope: Scope) -> Result<bool, Error> {
        Ok(!outbox::pending(self.store().connection(), scope)?.is_empty())
    }

    /// The workspaces this device has stored objects or queued submissions
    /// for, whether or not it has verified their logs yet.
    pub fn known_workspaces(&self) -> Result<Vec<Id>, Error> {
        let mut known: BTreeSet<Id> = self.workspace_ids().into_iter().collect();
        let mut statement = self.store().connection().prepare(
            "SELECT scope_id FROM cursors WHERE scope_kind = 1
             UNION SELECT scope_id FROM outbox WHERE scope_kind = 1",
        )?;
        let rows = statement.query_map([], |row| row.get::<_, Vec<u8>>(0))?;
        for row in rows {
            if let Ok(id) = row?.try_into() {
                known.insert(Id(id));
            }
        }
        Ok(known.into_iter().collect())
    }

    /// The accounts that a workspace's authorization entries name and whose
    /// logs this device does not hold, so that it can request them.
    pub fn missing_accounts(&self, workspace: Id) -> Result<Vec<Id>, Error> {
        use refmd_protocol::sync::ObjectType;
        let mut objects: Vec<Object> = self
            .stored_objects(workspace, Some(ObjectType::AuthorizationEntry.value()))?
            .into_iter()
            .map(|(_, object, _)| object)
            .collect();
        objects.extend(
            self.stored_objects(workspace, Some(ObjectType::AuthorizationEntryV2.value()))?
                .into_iter()
                .map(|(_, object, _)| object),
        );
        Ok(missing_accounts_from(objects, |account| {
            self.account_log(account).is_some()
        }))
    }

    /// The accounts whose logs a workspace's principals need, with the number
    /// of records this device holds for each.
    pub fn principal_record_counts(&self, workspace: Id) -> Vec<(Id, u64)> {
        self.workspace(&workspace)
            .map(|view| {
                view.directory()
                    .accounts
                    .keys()
                    .map(|account| {
                        let count = self
                            .account_log(account)
                            .map_or(0, |log| log.sequence() + 1);
                        (*account, count)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Evaluates again, in order, the objects of a workspace that waited for
    /// account logs or earlier objects. It does nothing unless an account
    /// record or an object that changes what the workspace accepts arrived
    /// since the last time, and repeats only while such objects are accepted,
    /// so that objects that stay pending are not verified again and again.
    pub fn retry_pending(&mut self, workspace: Id) -> Result<Changes, Error> {
        if self.retried.get(&workspace) == Some(&self.unblocked) {
            return Ok(Changes::default());
        }
        let mut resolved_pending = 0usize;
        let changes = self.in_batch(|engine| {
            let mut changes = Changes::default();
            loop {
                let before = engine.unblocked;
                let pending = engine.pending_objects(workspace)?;
                for (position, object) in pending {
                    let evaluation = engine.evaluate_scope_object(
                        Scope::Workspace(workspace),
                        position,
                        &object,
                        &mut changes,
                    )?;
                    if evaluation.status != Status::Pending {
                        resolved_pending += 1;
                        engine.store().connection().execute(
                            "UPDATE objects SET status = ?1, reason = ?2, unread = ?3
                             WHERE scope_kind = 1 AND scope_id = ?4 AND position = ?5",
                            params![
                                evaluation.status as i64,
                                evaluation.reason,
                                evaluation.unread as i64,
                                workspace.0.to_vec(),
                                position as i64
                            ],
                        )?;
                    }
                }
                if engine.unblocked == before {
                    break;
                }
            }
            engine.retried.insert(workspace, engine.unblocked);
            Ok(changes)
        })?;
        if resolved_pending > 0 {
            self.maybe_save_workspace_checkpoint(workspace)?;
        }
        Ok(changes)
    }

    /// The objects of a workspace that wait, in order.
    fn pending_objects(&self, workspace: Id) -> Result<Vec<(u64, Object)>, Error> {
        let mut statement = self.store().connection().prepare_cached(
            "SELECT position, object FROM objects INDEXED BY objects_pending
             WHERE scope_kind = 1 AND scope_id = ?1 AND status = 0 ORDER BY position",
        )?;
        let rows = statement.query_map(params![workspace.0.to_vec()], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        let mut objects = Vec::new();
        for row in rows {
            let (position, bytes) = row?;
            // An object this client cannot read is skipped, not fatal.
            if let Ok(object) = decode(&bytes) {
                objects.push((position as u64, object));
            }
        }
        Ok(objects)
    }

    fn stored_objects(
        &self,
        workspace: Id,
        object_type: Option<u16>,
    ) -> Result<Vec<(u64, Object, i64)>, Error> {
        let connection = self.store().connection();
        let mut objects = Vec::new();
        match object_type {
            Some(ty) => {
                let mut statement = connection.prepare_cached(
                    "SELECT position, object, status FROM objects
                     WHERE scope_kind = 1 AND scope_id = ?1 AND object_type = ?2
                     ORDER BY position, part",
                )?;
                let rows =
                    statement.query_map(params![workspace.0.as_slice(), i64::from(ty)], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, Vec<u8>>(1)?,
                            row.get::<_, i64>(2)?,
                        ))
                    })?;
                for row in rows {
                    let (position, bytes, status) = row?;
                    if let Ok(object) = decode(&bytes) {
                        objects.push((position as u64, object, status));
                    }
                }
            }
            None => {
                let mut statement = connection.prepare_cached(
                    "SELECT position, object, status FROM objects
                     WHERE scope_kind = 1 AND scope_id = ?1
                     ORDER BY position, part",
                )?;
                let rows = statement.query_map([workspace.0.as_slice()], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Vec<u8>>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })?;
                for row in rows {
                    let (position, bytes, status) = row?;
                    if let Ok(object) = decode(&bytes) {
                        objects.push((position as u64, object, status));
                    }
                }
            }
        }
        Ok(objects)
    }
}

/// Number of changed documents awaiting FTS5 search indexing in `connection`.
pub(crate) fn index_pending_count_in(connection: &rusqlite::Connection) -> Result<u64, Error> {
    Ok(
        connection.query_row("SELECT count(*) FROM search_pending", [], |row| {
            row.get::<_, i64>(0)
        })? as u64,
    )
}

/// Maximum search results returned per query.
const SEARCH_RESULT_LIMIT: usize = 200;
/// Maximum FTS5 candidate rows scored per query.
const FTS_CANDIDATE_LIMIT: usize = 256;
/// Maximum indexed document count for falling back to a full fuzzy body scan
/// when FTS5 trigram lookup finds no exact substring hits.
const SMALL_VAULT_FUZZY_BODY_LIMIT: i64 = 250;

/// Searches documents in `connection` using `fzf`-style extended fuzzy queries,
/// `#tag` / `!#tag` filters, structured operators (`folder:`, `type:`, `prop:`,
/// `before:`, `after:`, `"exact phrase"`, `/regex/`), and FTS5 trigram + short-term
/// body search, restricted to visible (non-trashed) documents inside
/// `allowed_workspaces`. Shared by [`Engine`] and [`crate::guest::GuestEngine`].
pub(crate) fn search_in(
    connection: &rusqlite::Connection,
    query: &str,
    allowed_workspaces: &BTreeSet<Id>,
) -> Result<Vec<SearchHit>, Error> {
    crate::document::index_pending_bounded(
        connection,
        Some(SEARCH_INDEX_STEP),
        Some(SEARCH_INDEX_BYTE_BUDGET),
    )?;
    if query.trim().is_empty() || allowed_workspaces.is_empty() {
        return Ok(Vec::new());
    }

    let parsed = parse_structured_query(query)?;
    let fzf_query = refmd_model::fuzzy::Query::parse_case_insensitive(&parsed.fuzzy_raw);

    if parsed.positive_tags.is_empty()
        && parsed.negated_tags.is_empty()
        && parsed.folders.is_empty()
        && parsed.kinds.is_empty()
        && parsed.props.is_empty()
        && parsed.before.is_none()
        && parsed.after.is_none()
        && parsed.phrases.is_empty()
        && parsed.regexes.is_empty()
        && fzf_query.is_empty()
    {
        return Ok(Vec::new());
    }

    // Load visible documents across allowed workspaces and build folder paths.
    let mut visible_docs: std::collections::BTreeMap<(Id, Id), VisibleDoc> =
        std::collections::BTreeMap::new();
    for &workspace in allowed_workspaces {
        let docs = visible_documents_in(connection, workspace)?;
        let parents: std::collections::HashMap<Id, (String, Option<Id>)> = docs
            .iter()
            .map(|d| (d.resource, (d.title.clone(), d.parent)))
            .collect();
        for doc in docs {
            let path = folder_path(doc.parent, &parents);
            visible_docs.insert(
                (workspace, doc.resource),
                VisibleDoc {
                    title: doc.title,
                    path,
                    kind: doc.kind,
                },
            );
        }
    }

    // Apply `#tag`, `!#tag`, `folder:`, and `type:` filters.
    for tag in &parsed.positive_tags {
        let tagged = crate::references::tagged_documents_in(connection, tag)?;
        visible_docs.retain(|key, _| tagged.contains(key));
        if visible_docs.is_empty() {
            return Ok(Vec::new());
        }
    }
    for tag in &parsed.negated_tags {
        let tagged = crate::references::tagged_documents_in(connection, tag)?;
        visible_docs.retain(|key, _| !tagged.contains(key));
        if visible_docs.is_empty() {
            return Ok(Vec::new());
        }
    }
    if !parsed.folders.is_empty() {
        visible_docs.retain(|_, doc| {
            let lower_path = doc.path.to_lowercase();
            parsed.folders.iter().all(|wanted| {
                let norm = wanted.replace('/', " / ");
                lower_path.contains(wanted) || lower_path.contains(&norm)
            })
        });
        if visible_docs.is_empty() {
            return Ok(Vec::new());
        }
    }
    if !parsed.kinds.is_empty() {
        visible_docs.retain(|_, doc| {
            let lower_kind = doc.kind.to_ascii_lowercase();
            let short_kind = lower_kind.rsplit(['/', '.']).next().unwrap_or(&lower_kind);
            parsed
                .kinds
                .iter()
                .any(|wanted| lower_kind == *wanted || short_kind == *wanted)
        });
        if visible_docs.is_empty() {
            return Ok(Vec::new());
        }
    }

    let needs_body_filter = !parsed.props.is_empty()
        || parsed.before.is_some()
        || parsed.after.is_some()
        || !parsed.phrases.is_empty()
        || !parsed.regexes.is_empty();

    // Pure metadata-only query (tags/folder/type): return matching visible docs by title.
    if fzf_query.is_empty() && !needs_body_filter {
        let mut hits: Vec<SearchHit> = visible_docs
            .into_iter()
            .map(|((workspace, resource), doc)| SearchHit {
                workspace,
                resource,
                title: doc.title,
                snippet: None,
                line: None,
            })
            .collect();
        hits.sort_by(|a, b| {
            a.title
                .cmp(&b.title)
                .then(a.workspace.cmp(&b.workspace))
                .then(a.resource.cmp(&b.resource))
        });
        hits.truncate(SEARCH_RESULT_LIMIT);
        return Ok(hits);
    }

    // Retrieve indexed (tags, body) candidates from FTS5 when any positive term
    // or quoted phrase has >= 3 chars (SQLite FTS5 trigram minimum length).
    let mut indexed_bodies: std::collections::BTreeMap<(Id, Id), (String, String)> =
        std::collections::BTreeMap::new();
    let has_trigram_positive = fzf_query.clauses.iter().any(|clause| {
        clause
            .alternatives
            .iter()
            .any(|term| !term.negated && term.pattern.chars().count() >= 3)
    });

    if let Some(fts_expr) = build_fts_match_expr(&fzf_query, true) {
        for (workspace, resource, tags, body) in query_fts_candidates(connection, &fts_expr)? {
            if visible_docs.contains_key(&(workspace, resource)) {
                indexed_bodies.insert((workspace, resource), (tags, body));
            }
        }
        if indexed_bodies.is_empty()
            && let Some(or_expr) = build_fts_match_expr(&fzf_query, false)
            && or_expr != fts_expr
        {
            for (workspace, resource, tags, body) in query_fts_candidates(connection, &or_expr)? {
                if visible_docs.contains_key(&(workspace, resource)) {
                    indexed_bodies.insert((workspace, resource), (tags, body));
                }
            }
        }
    }

    // Phrase FTS5 acceleration for >= 3-char exact phrases.
    if indexed_bodies.is_empty()
        && let Some(phrase) = parsed.phrases.iter().find(|p| p.chars().count() >= 3)
    {
        let escaped = phrase.replace('"', "\"\"");
        let expr = format!("\"{escaped}\"");
        for (workspace, resource, tags, body) in query_fts_candidates(connection, &expr)? {
            if visible_docs.contains_key(&(workspace, resource)) {
                indexed_bodies.insert((workspace, resource), (tags, body));
            }
        }
    }

    // Support <3-char body queries (e.g. `AI`, `Go`, 2-char CJK `検索`) even on
    // vaults with >250 documents using a bounded SQLite LIKE scan scoped to
    // visible workspaces so other workspaces never starve the candidate limit.
    let visible_workspaces: Vec<Id> = visible_docs
        .keys()
        .map(|(ws, _)| *ws)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    if indexed_bodies.is_empty()
        && !has_trigram_positive
        && let Some(short_needle) = first_short_positive_pattern(&fzf_query, &parsed.phrases)
    {
        for (workspace, resource, tags, body) in
            query_like_candidates(connection, &short_needle, &visible_workspaces)?
        {
            if visible_docs.contains_key(&(workspace, resource)) {
                indexed_bodies.insert((workspace, resource), (tags, body));
            }
        }
    }

    // For small vaults (or when prop:/date:/regex requires inspecting bodies),
    // scan indexed rows in `search` if no FTS/LIKE candidates were collected.
    if indexed_bodies.is_empty() && (has_trigram_positive || needs_body_filter) {
        let scan_limit = if needs_body_filter {
            FTS_CANDIDATE_LIMIT as i64 * 4
        } else {
            SMALL_VAULT_FUZZY_BODY_LIMIT
        };
        let total_indexed: i64 =
            connection.query_row("SELECT count(*) FROM search", [], |row| row.get(0))?;
        if total_indexed <= scan_limit || needs_body_filter {
            for (workspace, resource, tags, body) in
                scan_indexed_search(connection, scan_limit, &visible_workspaces)?
            {
                if visible_docs.contains_key(&(workspace, resource)) {
                    indexed_bodies.insert((workspace, resource), (tags, body));
                }
            }
        }
    }

    let has_negation = fzf_query.has_negation();
    let mut scored: Vec<(i32, SearchHit)> = Vec::new();

    for (&(workspace, resource), doc) in &visible_docs {
        let mut loaded_pair = indexed_bodies.get(&(workspace, resource)).cloned();
        if loaded_pair.is_none() && needs_body_filter {
            let (tags, body) = load_indexed_text(connection, workspace, resource)?;
            loaded_pair = Some((tags, body));
        }

        if let Some((tags, body)) = loaded_pair {
            if !matches_structured_body(&doc.title, &body, &parsed) {
                continue;
            }
            let score = if fzf_query.is_empty() {
                100
            } else {
                let Some(m) = fzf_query.match_fields(&[
                    (&doc.title, 48),
                    (&doc.path, 20),
                    (tags.as_str(), 12),
                    (body.as_str(), 0),
                ]) else {
                    continue;
                };
                m.score
            };
            let (line, snippet) = extract_match_snippet(&body, &parsed, &fzf_query);
            scored.push((
                score,
                SearchHit {
                    workspace,
                    resource,
                    title: doc.title.clone(),
                    snippet,
                    line,
                },
            ));
        } else if !fzf_query.is_empty()
            && let Some(m) = fzf_query.match_fields(&[(&doc.title, 48), (&doc.path, 20)])
        {
            if has_negation {
                let (tags, body) = load_indexed_text(connection, workspace, resource)?;
                let Some(full) = fzf_query.match_fields(&[
                    (&doc.title, 48),
                    (&doc.path, 20),
                    (tags.as_str(), 12),
                    (body.as_str(), 0),
                ]) else {
                    continue;
                };
                let (line, snippet) = extract_match_snippet(&body, &parsed, &fzf_query);
                scored.push((
                    full.score,
                    SearchHit {
                        workspace,
                        resource,
                        title: doc.title.clone(),
                        snippet,
                        line,
                    },
                ));
            } else {
                scored.push((
                    m.score,
                    SearchHit {
                        workspace,
                        resource,
                        title: doc.title.clone(),
                        snippet: None,
                        line: None,
                    },
                ));
            }
        }
    }

    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.title.to_lowercase().cmp(&b.1.title.to_lowercase()))
            .then_with(|| a.1.workspace.cmp(&b.1.workspace))
            .then_with(|| a.1.resource.cmp(&b.1.resource))
    });
    scored.truncate(SEARCH_RESULT_LIMIT);
    Ok(scored.into_iter().map(|(_, hit)| hit).collect())
}

struct VisibleDoc {
    title: String,
    path: String,
    kind: String,
}

#[derive(Default)]
struct ParsedSearch {
    positive_tags: Vec<String>,
    negated_tags: Vec<String>,
    folders: Vec<String>,
    kinds: Vec<String>,
    props: Vec<(String, Option<String>)>,
    before: Option<String>,
    after: Option<String>,
    phrases: Vec<String>,
    regexes: Vec<regex::Regex>,
    fuzzy_raw: String,
}

fn tokenize_search_query(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch.is_whitespace() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            continue;
        }
        if ch == '"' && current.is_empty() {
            let mut quoted = String::from("\"");
            for next in chars.by_ref() {
                quoted.push(next);
                if next == '"' {
                    break;
                }
            }
            tokens.push(quoted);
            continue;
        }
        if ch == '/' && current.is_empty() {
            let mut re = String::from("/");
            let mut escaped = false;
            for next in chars.by_ref() {
                re.push(next);
                if !escaped && next == '/' {
                    break;
                }
                escaped = !escaped && next == '\\';
            }
            tokens.push(re);
            continue;
        }
        current.push(ch);
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn parse_structured_query(query: &str) -> Result<ParsedSearch, Error> {
    let mut out = ParsedSearch::default();
    let mut fuzzy_tokens = Vec::new();
    for token in tokenize_search_query(query) {
        if token.len() >= 2 && token.starts_with('"') && token.ends_with('"') {
            let inner = token[1..token.len() - 1].trim();
            if !inner.is_empty() {
                out.phrases.push(inner.to_owned());
            }
        } else if token.len() >= 3 && token.starts_with('/') && token.ends_with('/') {
            let pattern = &token[1..token.len() - 1];
            match regex::RegexBuilder::new(pattern)
                .case_insensitive(true)
                .size_limit(1 << 20)
                .build()
            {
                Ok(re) => out.regexes.push(re),
                Err(_) => {
                    // Invalid regex yields empty results instead of silently dropping the filter.
                    out.positive_tags.push("\0".to_owned());
                }
            }
        } else if let Some(raw_tag) = token.strip_prefix('#') {
            if let Some(normalized) = crate::transfer::markdown::normalize_tag(raw_tag) {
                out.positive_tags.push(normalized);
            } else {
                // Invalid tag syntax yields empty results by pushing an impossible filter.
                out.positive_tags.push("\0".to_owned());
            }
        } else if let Some(raw_tag) = token.strip_prefix("!#") {
            if let Some(normalized) = crate::transfer::markdown::normalize_tag(raw_tag) {
                out.negated_tags.push(normalized);
            }
        } else if let Some(folder) = token
            .strip_prefix("folder:")
            .or_else(|| token.strip_prefix("in:"))
        {
            let trimmed = folder.trim().trim_matches('"').to_lowercase();
            if !trimmed.is_empty() {
                out.folders.push(trimmed);
            }
        } else if let Some(kind) = token.strip_prefix("type:") {
            let trimmed = kind.trim().to_ascii_lowercase();
            if !trimmed.is_empty() {
                out.kinds.push(trimmed);
            }
        } else if let Some(spec) = token.strip_prefix("prop:") {
            let spec = spec.trim();
            if let Some((k, v)) = spec.split_once(':').or_else(|| spec.split_once('=')) {
                let k = k.trim().to_ascii_lowercase();
                let v = v.trim().trim_matches('"').to_lowercase();
                if !k.is_empty() {
                    out.props.push((k, (!v.is_empty()).then_some(v)));
                }
            } else if !spec.is_empty() {
                out.props.push((spec.to_ascii_lowercase(), None));
            }
        } else if let Some(date) = token.strip_prefix("before:") {
            match iso_date_prefix(date) {
                Some(d) => out.before = Some(d),
                None => out.positive_tags.push("\0".to_owned()),
            }
        } else if let Some(date) = token.strip_prefix("after:") {
            match iso_date_prefix(date) {
                Some(d) => out.after = Some(d),
                None => out.positive_tags.push("\0".to_owned()),
            }
        } else {
            fuzzy_tokens.push(token);
        }
    }
    out.fuzzy_raw = fuzzy_tokens.join(" ");
    Ok(out)
}

fn first_short_positive_pattern(
    fzf_query: &refmd_model::fuzzy::Query,
    phrases: &[String],
) -> Option<String> {
    if let Some(p) = phrases.iter().find(|p| !p.is_empty()) {
        return Some(p.clone());
    }
    for clause in &fzf_query.clauses {
        if let Some(term) = clause
            .alternatives
            .iter()
            .find(|t| !t.negated && !t.pattern.is_empty())
        {
            return Some(term.pattern.clone());
        }
    }
    None
}

fn matches_structured_body(title: &str, body: &str, parsed: &ParsedSearch) -> bool {
    if !parsed.phrases.is_empty() {
        let lower_title = title.to_lowercase();
        let lower_body = body.to_lowercase();
        for phrase in &parsed.phrases {
            let needle = phrase.to_lowercase();
            if !lower_title.contains(&needle) && !lower_body.contains(&needle) {
                return false;
            }
        }
    }
    for re in &parsed.regexes {
        if !re.is_match(title) && !re.is_match(body) {
            return false;
        }
    }
    if !parsed.props.is_empty() || parsed.before.is_some() || parsed.after.is_some() {
        let (front, _) = refmd_markdown::front_matter::split(body);
        let props = front
            .map(refmd_markdown::front_matter::parse)
            .unwrap_or_default();
        for (wanted_key, wanted_val) in &parsed.props {
            let matched = props.iter().any(|prop| {
                if !prop.key.eq_ignore_ascii_case(wanted_key) {
                    return false;
                }
                match wanted_val {
                    None => true,
                    Some(expected) => match &prop.value {
                        refmd_markdown::front_matter::Value::Text(s) => {
                            s.to_lowercase().contains(expected)
                        }
                        refmd_markdown::front_matter::Value::Flag(b) => {
                            b.to_string().eq_ignore_ascii_case(expected)
                        }
                        refmd_markdown::front_matter::Value::List(items) => items
                            .iter()
                            .any(|item| item.to_lowercase().contains(expected)),
                        refmd_markdown::front_matter::Value::Empty => false,
                    },
                }
            });
            if !matched {
                return false;
            }
        }
        if parsed.before.is_some() || parsed.after.is_some() {
            let doc_date = extract_doc_iso_date(title, &props);
            let Some(doc_date) = doc_date else {
                return false;
            };
            if let Some(before) = &parsed.before
                && doc_date.as_str() > before.as_str()
            {
                return false;
            }
            if let Some(after) = &parsed.after
                && doc_date.as_str() < after.as_str()
            {
                return false;
            }
        }
    }
    true
}

fn extract_doc_iso_date(
    title: &str,
    props: &[refmd_markdown::front_matter::Property],
) -> Option<String> {
    for key in ["date", "updated", "created"] {
        if let Some(prop) = props.iter().find(|p| p.key.eq_ignore_ascii_case(key))
            && let refmd_markdown::front_matter::Value::Text(s) = &prop.value
            && let Some(d) = iso_date_prefix(s)
        {
            return Some(d);
        }
    }
    iso_date_prefix(title)
}

fn iso_date_prefix(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.len() < 10 {
        return None;
    }
    let b = s.as_bytes();
    if b[4] == b'-'
        && b[7] == b'-'
        && [0, 1, 2, 3, 5, 6, 8, 9]
            .iter()
            .all(|&i| b[i].is_ascii_digit())
    {
        Some(s[..10].to_owned())
    } else {
        None
    }
}

fn extract_match_snippet(
    body: &str,
    parsed: &ParsedSearch,
    fzf_query: &refmd_model::fuzzy::Query,
) -> (Option<usize>, Option<String>) {
    if body.is_empty() {
        return (None, None);
    }
    let needles: Vec<String> = parsed
        .phrases
        .iter()
        .map(|p| p.to_lowercase())
        .chain(
            fzf_query
                .clauses
                .iter()
                .flat_map(|c| c.alternatives.iter())
                .filter(|t| !t.negated && !t.pattern.is_empty())
                .map(|t| t.pattern.to_lowercase()),
        )
        .collect();
    if needles.is_empty() && parsed.regexes.is_empty() {
        return (None, None);
    }
    for (idx, line) in body.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_lowercase();
        let hit = needles.iter().any(|n| lower.contains(n))
            || parsed.regexes.iter().any(|re| re.is_match(trimmed));
        if hit {
            let excerpt: String = trimmed.chars().take(120).collect();
            return (Some(idx + 1), Some(excerpt));
        }
    }
    (None, None)
}

fn folder_path(
    mut parent: Option<Id>,
    parents: &std::collections::HashMap<Id, (String, Option<Id>)>,
) -> String {
    let mut parts = Vec::new();
    while let Some((title, next)) = parent.and_then(|id| parents.get(&id)) {
        if !title.is_empty() {
            parts.push(title.as_str());
        }
        parent = *next;
        if parts.len() > 32 {
            break;
        }
    }
    parts.reverse();
    parts.join(" / ")
}

/// Builds a SQLite FTS5 trigram `MATCH` expression from positive clauses whose
/// alternatives all have at least 3 characters.
fn build_fts_match_expr(query: &refmd_model::fuzzy::Query, join_and: bool) -> Option<String> {
    let mut clause_exprs = Vec::new();
    for clause in &query.clauses {
        if clause.alternatives.iter().any(|t| t.negated) {
            // Negation is evaluated accurately by `fzf::Query` in Rust.
            continue;
        }
        let mut alt_exprs = Vec::new();
        let mut all_trigram = true;
        for term in &clause.alternatives {
            if term.pattern.chars().count() < 3 {
                all_trigram = false;
                break;
            }
            let escaped = term.pattern.replace('"', "\"\"");
            alt_exprs.push(format!("\"{escaped}\""));
        }
        if all_trigram && !alt_exprs.is_empty() {
            if alt_exprs.len() == 1 {
                clause_exprs.push(alt_exprs.pop().unwrap());
            } else {
                clause_exprs.push(format!("({})", alt_exprs.join(" OR ")));
            }
        }
    }
    if clause_exprs.is_empty() {
        None
    } else if join_and {
        Some(clause_exprs.join(" AND "))
    } else {
        Some(clause_exprs.join(" OR "))
    }
}

fn query_fts_candidates(
    connection: &rusqlite::Connection,
    fts_expr: &str,
) -> Result<Vec<(Id, Id, String, String)>, Error> {
    let mut statement = connection.prepare(
        "SELECT workspace, resource, tags, body FROM search WHERE search MATCH ?1 LIMIT ?2",
    )?;
    let rows = statement.query_map(params![fts_expr, FTS_CANDIDATE_LIMIT as i64], |row| {
        Ok((
            row.get::<_, Vec<u8>>(0)?,
            row.get::<_, Vec<u8>>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (workspace, resource, tags, body) = row?;
        if let (Ok(workspace), Ok(resource)) = (workspace.try_into(), resource.try_into()) {
            out.push((Id(workspace), Id(resource), tags, body));
        }
    }
    Ok(out)
}

fn query_like_candidates(
    connection: &rusqlite::Connection,
    needle: &str,
    workspaces: &[Id],
) -> Result<Vec<(Id, Id, String, String)>, Error> {
    if workspaces.is_empty() {
        return Ok(Vec::new());
    }
    let escaped = needle
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    let pattern = format!("%{escaped}%");
    let placeholders = (0..workspaces.len())
        .map(|i| format!("?{}", i + 3))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT workspace, resource, tags, body FROM search
         WHERE workspace IN ({placeholders})
           AND (body LIKE ?1 ESCAPE '\\' OR tags LIKE ?1 ESCAPE '\\')
         LIMIT ?2"
    );
    let mut statement = connection.prepare(&sql)?;
    let mut bind_vals: Vec<rusqlite::types::Value> = Vec::with_capacity(workspaces.len() + 2);
    bind_vals.push(rusqlite::types::Value::Text(pattern));
    bind_vals.push(rusqlite::types::Value::Integer(FTS_CANDIDATE_LIMIT as i64));
    for ws in workspaces {
        bind_vals.push(rusqlite::types::Value::Blob(ws.0.to_vec()));
    }
    let rows = statement.query_map(rusqlite::params_from_iter(bind_vals), |row| {
        Ok((
            row.get::<_, Vec<u8>>(0)?,
            row.get::<_, Vec<u8>>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (workspace, resource, tags, body) = row?;
        if let (Ok(workspace), Ok(resource)) = (workspace.try_into(), resource.try_into()) {
            out.push((Id(workspace), Id(resource), tags, body));
        }
    }
    Ok(out)
}

fn scan_indexed_search(
    connection: &rusqlite::Connection,
    limit: i64,
    workspaces: &[Id],
) -> Result<Vec<(Id, Id, String, String)>, Error> {
    if workspaces.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = (0..workspaces.len())
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT workspace, resource, tags, body FROM search
         WHERE workspace IN ({placeholders})
         LIMIT ?1"
    );
    let mut statement = connection.prepare(&sql)?;
    let mut bind_vals: Vec<rusqlite::types::Value> = Vec::with_capacity(workspaces.len() + 1);
    bind_vals.push(rusqlite::types::Value::Integer(limit));
    for ws in workspaces {
        bind_vals.push(rusqlite::types::Value::Blob(ws.0.to_vec()));
    }
    let rows = statement.query_map(rusqlite::params_from_iter(bind_vals), |row| {
        Ok((
            row.get::<_, Vec<u8>>(0)?,
            row.get::<_, Vec<u8>>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (workspace, resource, tags, body) = row?;
        if let (Ok(workspace), Ok(resource)) = (workspace.try_into(), resource.try_into()) {
            out.push((Id(workspace), Id(resource), tags, body));
        }
    }
    Ok(out)
}

fn load_indexed_text(
    connection: &rusqlite::Connection,
    workspace: Id,
    resource: Id,
) -> Result<(String, String), Error> {
    use rusqlite::OptionalExtension as _;
    let rowid: Option<i64> = connection
        .query_row(
            "SELECT search_rowid FROM documents WHERE workspace = ?1 AND resource = ?2",
            params![workspace.0.to_vec(), resource.0.to_vec()],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    let Some(rowid) = rowid else {
        return Ok((String::new(), String::new()));
    };
    let text = connection
        .query_row(
            "SELECT tags, body FROM search WHERE rowid = ?1",
            params![rowid],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?
        .unwrap_or_default();
    Ok(text)
}

/// Extracts account identifiers referenced by authorization entries whose logs
/// are not yet held locally. Shared by [`Engine`] and [`crate::guest::GuestEngine`].
pub(crate) fn missing_accounts_from(
    objects: impl IntoIterator<Item = Object>,
    has_account: impl Fn(&Id) -> bool,
) -> Vec<Id> {
    let mut missing = BTreeSet::new();
    for object in objects {
        match object.parse() {
            Ok(AnyObject::AuthorizationEntry(entry)) => {
                let mut accounts = vec![entry.tbs.author_account];
                match &entry.tbs.operation {
                    Operation::AddMember(operation) => accounts.push(operation.account),
                    Operation::ChangeMemberRole(operation) => accounts.push(operation.account),
                    Operation::RemoveMember(operation) => accounts.push(operation.account),
                    _ => {}
                }
                missing.extend(accounts.into_iter().filter(|account| !has_account(account)));
            }
            Ok(AnyObject::AuthorizationEntryV2(entry)) => {
                let mut accounts = vec![entry.tbs.author_account];
                match &entry.tbs.operation {
                    refmd_protocol::federation::OperationV2::AddMember(op) => {
                        accounts.push(op.account)
                    }
                    refmd_protocol::federation::OperationV2::AcceptInvite(op) => {
                        accounts.push(op.invite.tbs.inviter_account);
                        accounts.push(op.acceptance.tbs.invitee_account);
                    }
                    refmd_protocol::federation::OperationV2::ChangeMemberRole(op) => {
                        accounts.push(op.account)
                    }
                    refmd_protocol::federation::OperationV2::RemoveMember(op) => {
                        accounts.push(op.account)
                    }
                    _ => {}
                }
                missing.extend(accounts.into_iter().filter(|account| !has_account(account)));
            }
            _ => {}
        }
    }
    missing.into_iter().collect()
}

pub(crate) fn all_documents_in(
    connection: &rusqlite::Connection,
    workspace: Id,
) -> Result<Vec<DocumentSummary>, Error> {
    let mut statement = connection.prepare(
        "SELECT resource, title, kind, parent, trashed_at FROM documents
         WHERE workspace = ?1 AND kind != 'plugin-data'
         ORDER BY title COLLATE NOCASE, resource",
    )?;
    let rows = statement.query_map(params![workspace.0.to_vec()], |row| {
        Ok((
            row.get::<_, Vec<u8>>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<Vec<u8>>>(3)?,
            row.get::<_, Option<i64>>(4)?,
        ))
    })?;
    let mut documents = Vec::new();
    for row in rows {
        let (resource, title, kind, parent, trashed) = row?;
        let Ok(resource) = resource.try_into() else {
            continue;
        };
        documents.push(DocumentSummary {
            resource: Id(resource),
            title,
            kind,
            parent: parent.and_then(|parent| parent.try_into().ok()).map(Id),
            trashed: trashed.map(|time| time as u64),
        });
    }
    Ok(documents)
}

pub(crate) fn visible_documents_in(
    connection: &rusqlite::Connection,
    workspace: Id,
) -> Result<Vec<DocumentSummary>, Error> {
    // Resources beneath a folder in the trash are in the trash with it.
    let all = all_documents_in(connection, workspace)?;
    let trashed: BTreeSet<Id> = all
        .iter()
        .filter(|document| document.trashed.is_some())
        .map(|document| document.resource)
        .collect();
    let parents: std::collections::BTreeMap<Id, Option<Id>> = all
        .iter()
        .map(|document| (document.resource, document.parent))
        .collect();
    let in_trash = |document: &DocumentSummary| {
        let mut current = Some(document.resource);
        let mut steps = 0;
        while let Some(id) = current {
            if trashed.contains(&id) {
                return true;
            }
            steps += 1;
            if steps > 1024 {
                return false;
            }
            current = parents.get(&id).copied().flatten();
        }
        false
    };
    Ok(all
        .iter()
        .filter(|document| !in_trash(document))
        .cloned()
        .collect())
}
