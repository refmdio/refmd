//! Reads that the user interface needs, and the re-evaluation of objects that
//! waited for other logs.

use std::collections::BTreeSet;

use refmd_protocol::authorization::{Operation, PrivateSettings};
use refmd_protocol::sync::{AnyObject, Object};
use refmd_protocol::wire::{Id, decode};
use rusqlite::{OptionalExtension, params};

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
}

/// How many changed documents a search indexes before it answers, at most.
const SEARCH_INDEX_STEP: usize = 32;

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
                        Ok(AnyObject::AuthorizationEntryV2(entry)) => {
                            if let refmd_protocol::federation::OperationV2::CreateWorkspace(
                                creation,
                            ) = &entry.tbs.operation
                            {
                                let name = self
                                    .decrypt_workspace_metadata_v2(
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

    fn private_settings(&self, workspace: Id) -> Option<PrivateSettings> {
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
    /// idle: 16 at a time, or 64 while more than 256 wait, as after an
    /// import or a first catch-up. Clients call it again at once while it
    /// returns true, yielding in between, so that the engine is never held
    /// long.
    pub fn index_in_background(&self) -> Result<bool, Error> {
        let pending = self.index_pending_count()?;
        if pending == 0 {
            return Ok(false);
        }
        let step = if pending > 256 { 64 } else { 16 };
        let indexed = self.index_some_documents(step)?;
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
        self.in_batch(|engine| {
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
        })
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
        let mut statement = self.store().connection().prepare(
            "SELECT position, object, status FROM objects
             WHERE scope_kind = 1 AND scope_id = ?1 AND (?2 IS NULL OR object_type = ?2)
             ORDER BY position",
        )?;
        let rows = statement.query_map(
            params![workspace.0.to_vec(), object_type.map(i64::from)],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )?;
        let mut objects = Vec::new();
        for row in rows {
            let (position, bytes, status) = row?;
            if let Ok(object) = decode(&bytes) {
                objects.push((position as u64, object, status));
            }
        }
        Ok(objects)
    }

    /// The highest key version of a resource held on this device.
    pub(crate) fn latest_local_key_version(
        &self,
        workspace: Id,
        resource: Id,
    ) -> Result<Option<u64>, Error> {
        Ok(self
            .store()
            .connection()
            .query_row(
                "SELECT max(version) FROM resource_keys WHERE workspace = ?1 AND resource = ?2",
                params![workspace.0.to_vec(), resource.0.to_vec()],
                |row| row.get::<_, Option<i64>>(0),
            )
            .optional()?
            .flatten()
            .map(|version| version as u64))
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

/// Searches documents in `connection` using FTS5 trigram, `#tag`, or short
/// title lookup, restricted to visible (non-trashed) documents inside
/// `allowed_workspaces`. Shared by [`Engine`] and [`crate::guest::GuestEngine`].
pub(crate) fn search_in(
    connection: &rusqlite::Connection,
    query: &str,
    allowed_workspaces: &BTreeSet<Id>,
) -> Result<Vec<SearchHit>, Error> {
    crate::document::index_pending(connection, Some(SEARCH_INDEX_STEP))?;
    let hits = if let Some(hits) = crate::references::search_tags_in(connection, query)? {
        hits
    } else if query.chars().count() < 3 {
        search_titles_in(connection, query)?
    } else {
        crate::document::search(connection, query)?
            .into_iter()
            .map(|(workspace, resource, title)| SearchHit {
                workspace,
                resource,
                title,
            })
            .collect()
    };
    let mut visible = std::collections::BTreeMap::new();
    Ok(hits
        .into_iter()
        .filter(|hit| allowed_workspaces.contains(&hit.workspace))
        .filter(|hit| {
            visible
                .entry(hit.workspace)
                .or_insert_with(|| {
                    visible_documents_in(connection, hit.workspace)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|document| document.resource)
                        .collect::<BTreeSet<Id>>()
                })
                .contains(&hit.resource)
        })
        .collect())
}

fn search_titles_in(
    connection: &rusqlite::Connection,
    query: &str,
) -> Result<Vec<SearchHit>, Error> {
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let mut statement = connection.prepare(
        "SELECT workspace, resource, title FROM documents
         WHERE trashed_at IS NULL AND kind != 'plugin-data'
         AND instr(lower(title), lower(?1)) > 0
         ORDER BY title COLLATE NOCASE LIMIT 50",
    )?;
    let rows = statement.query_map([query], |row| {
        Ok((
            row.get::<_, Vec<u8>>(0)?,
            row.get::<_, Vec<u8>>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let mut hits = Vec::new();
    for row in rows {
        let (workspace, resource, title) = row?;
        if let (Ok(workspace), Ok(resource)) = (workspace.try_into(), resource.try_into()) {
            hits.push(SearchHit {
                workspace: Id(workspace),
                resource: Id(resource),
                title,
            });
        }
    }
    Ok(hits)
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
