//! A server held in memory, for tests of applications built on the engine:
//! it evaluates submissions like the real server and numbers the stored
//! objects of each scope.

use std::collections::BTreeMap;

use refmd_protocol::federation::FederatedWorkspaceView;
use refmd_protocol::sync::{AccountView, AnyObject, ObjectBatch, StoredObject, Submission};
use refmd_protocol::wire::Id;

use crate::{Changes, Engine, Error, Scope};

/// Opens an [`Engine`] backed by a fresh in-memory [`crate::store::Store`] with
/// a freshly generated database key.
pub fn engine() -> Engine {
    let key = crate::store::DatabaseKey::generate().unwrap();
    Engine::open(crate::store::Store::open_in_memory(&key).unwrap()).unwrap()
}

/// Opens a fresh in-memory [`Engine`], creates an account on it at timestamp 1,
/// and syncs it with `server`, returning `(engine, account_id)`.
pub fn person(server: &mut LocalServer) -> (Engine, Id) {
    let mut eng = engine();
    let created = eng.create_account(1).unwrap();
    server.sync(&mut eng).unwrap();
    (eng, created.account)
}

/// Teaches `target` every account record from `source`'s account log.
pub fn learn(target: &mut Engine, source: &Engine) {
    let account = source.account().unwrap().unwrap();
    for record in source.account_records(account).unwrap() {
        target.add_account_record(account, &record).unwrap();
    }
}

/// Returns the role ID matching `name` in `workspace`.
pub fn role(engine: &Engine, workspace: Id, name: &str) -> Id {
    engine
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, role_name, _)| role_name == name)
        .unwrap()
        .0
}

/// Runs the full device enrollment ceremony for `new_device` into `owner`'s
/// account with the requested [`crate::enrollment::DeviceAccess`].
pub fn enroll_device(
    server: &mut LocalServer,
    owner: &mut Engine,
    new_device: &mut Engine,
    name: &str,
    access: crate::enrollment::DeviceAccess,
    now: u64,
) -> Result<(), Error> {
    let account = owner.account()?.ok_or(Error::NoAccount)?;
    new_device.prepare_device(account)?;
    server.sync(new_device)?;
    new_device.request_enrollment(name, now)?;
    server.sync(new_device)?;
    server.sync(owner)?;
    owner.answer_enrollment_requests(now)?;
    server.sync(owner)?;
    server.sync(new_device)?;
    let crate::enrollment::Enrolling::Compare { emoji } = new_device.enrollment_progress(now)?
    else {
        return Err(Error::Internal("missing enrollment answer"));
    };
    server.sync(new_device)?;
    server.sync(owner)?;
    let prompt = owner
        .enrollment_prompts(now)?
        .into_iter()
        .find(|p| p.description == name)
        .ok_or(Error::Internal("missing enrollment prompt"))?;
    owner.approve_enrollment(prompt.request, &emoji, access, now + 1)?;
    server.sync(owner)?;
    server.sync(new_device)?;
    if new_device.enrollment_progress(now + 2)? != crate::enrollment::Enrolling::Enrolled {
        return Err(Error::Internal("device did not finish enrollment"));
    }
    server.sync(new_device)?;
    Ok(())
}

/// Applies a deterministic byte-level mutation (bit flip, truncation, append,
/// slice deletion, or overwrite) to `seed` for structure-aware fuzzing.
pub fn mutate_blob(seed: &[u8], op: u8, pos: usize, extra: &[u8]) -> Vec<u8> {
    let mut out = seed.to_vec();
    if out.is_empty() {
        out.extend_from_slice(extra);
        return out;
    }
    let idx = pos % out.len();
    match op % 5 {
        0 => {
            out[idx] ^= 1u8 << ((op >> 3) & 7);
        }
        1 => {
            out.truncate(idx);
        }
        2 => {
            if extra.is_empty() {
                out.push(0xa5);
            } else {
                out.extend_from_slice(extra);
            }
        }
        3 => {
            let end = (idx + 1 + (extra.len() % 16)).min(out.len());
            out.drain(idx..end);
        }
        _ => {
            for (offset, &b) in extra.iter().enumerate() {
                if idx + offset < out.len() {
                    out[idx + offset] = b;
                }
            }
        }
    }
    out
}

/// A server held in memory.
#[derive(Default)]
pub struct LocalServer {
    accounts: BTreeMap<Id, (AccountView, Vec<StoredObject>)>,
    workspaces: BTreeMap<Id, (FederatedWorkspaceView, Vec<StoredObject>)>,
    /// The time stored objects are stamped with; zero unless a test sets it.
    clock: u64,
}

impl LocalServer {
    /// Stamps the objects stored from now on with `now`.
    pub fn set_clock(&mut self, now: u64) {
        self.clock = now;
    }

    /// Evaluates and stores a submission; returns whether it was admitted.
    pub fn submit(&mut self, scope: Scope, submission: &Submission) -> bool {
        match scope {
            Scope::Account(account) => {
                let (view, stored) = self
                    .accounts
                    .entry(account)
                    .or_insert_with(|| (AccountView::new(account), Vec::new()));
                if view.apply(submission).is_err() {
                    return false;
                }
                append(stored, submission, self.clock);
                true
            }
            Scope::Workspace(workspace) => {
                let logs: BTreeMap<_, _> = self
                    .accounts
                    .iter()
                    .filter_map(|(id, (view, _))| Some((*id, view.log()?.clone())))
                    .collect();
                let std::collections::btree_map::Entry::Occupied(mut existing) =
                    self.workspaces.entry(workspace)
                else {
                    let mut view = match submission.objects.first().map(|object| object.parse()) {
                        Some(Ok(AnyObject::AuthorizationEntry(entry))) => {
                            let Ok(v) = FederatedWorkspaceView::create_legacy_v1(&entry, logs)
                            else {
                                return false;
                            };
                            v
                        }
                        Some(Ok(AnyObject::AuthorizationEntryV2(entry))) => {
                            let Ok(v) = FederatedWorkspaceView::create_v2(&entry, logs) else {
                                return false;
                            };
                            v
                        }
                        _ => return false,
                    };
                    let rest = Submission {
                        objects: submission.objects[1..].to_vec(),
                    };
                    if !rest.objects.is_empty() && view.apply(&rest).is_err() {
                        return false;
                    }
                    let mut stored = Vec::new();
                    append(&mut stored, submission, self.clock);
                    self.workspaces.insert(workspace, (view, stored));
                    return true;
                };
                let (view, stored) = existing.get_mut();
                for log in logs.into_values() {
                    view.update_account(log);
                }
                if view.apply(submission).is_err() {
                    return false;
                }
                append(stored, submission, self.clock);
                true
            }
        }
    }

    /// Sends an engine's outbox for a scope, as its client would, removing
    /// what was admitted.
    pub fn flush(&mut self, engine: &mut Engine, scope: Scope) -> Result<(), Error> {
        for item in engine.sendable(scope)? {
            if !self.submit(scope, &item.submission) {
                break;
            }
            let positions = self.last_positions(scope, item.submission.objects.len());
            engine.acknowledge(&item, &positions)?;
        }
        Ok(())
    }

    /// The positions of the last `count` objects stored in a scope.
    fn last_positions(&self, scope: Scope, count: usize) -> Vec<u64> {
        let stored = match scope {
            Scope::Account(account) => self.accounts.get(&account).map(|(_, stored)| stored),
            Scope::Workspace(workspace) => {
                self.workspaces.get(&workspace).map(|(_, stored)| stored)
            }
        };
        let stored = stored.map(Vec::as_slice).unwrap_or_default();
        stored[stored.len().saturating_sub(count)..]
            .iter()
            .map(|object| object.position)
            .collect()
    }

    /// The stored objects of `scope` strictly after `after`, packaged as an
    /// [`ObjectBatch`] with the requested `caught_up` flag.
    pub fn scope_batch(&self, scope: Scope, after: u64, caught_up: bool) -> ObjectBatch {
        let stored = match scope {
            Scope::Account(account) => self.accounts.get(&account).map(|(_, stored)| stored),
            Scope::Workspace(workspace) => {
                self.workspaces.get(&workspace).map(|(_, stored)| stored)
            }
        };
        let objects: Vec<StoredObject> = stored
            .into_iter()
            .flatten()
            .filter(|object| object.position > after)
            .cloned()
            .collect();
        ObjectBatch { objects, caught_up }
    }

    /// Delivers the objects of a scope after the engine's cursor.
    pub fn catch_up(&self, engine: &mut Engine, scope: Scope) -> Result<Changes, Error> {
        let cursor = engine.cursor(scope)?;
        let batch = self.scope_batch(scope, cursor, true);
        engine.ingest(scope, &batch)
    }

    /// Sends every outbox of an engine, then delivers every scope it knows,
    /// with the account logs of the workspaces' principals.
    pub fn sync(&mut self, engine: &mut Engine) -> Result<Changes, Error> {
        for scope in engine.scopes_with_outbox()? {
            self.flush(engine, scope)?;
        }
        let mut changes = Changes::default();
        if let Some(account) = engine.account()? {
            changes.extend(self.catch_up(engine, Scope::Account(account))?);
        }
        let member: Vec<Id> = self.workspaces.keys().copied().collect();
        for workspace in member {
            let known = engine.known_workspaces()?.contains(&workspace)
                || engine.account()?.is_some_and(|account| {
                    self.workspaces[&workspace]
                        .0
                        .current_state()
                        .members
                        .contains_key(&account)
                });
            // Sessions of a restricted device join only the workspaces of
            // its scope, whatever the server lists.
            if !known || !engine.works_in(workspace) {
                continue;
            }
            // A former member's device is refused the channel and told of
            // its removal (sync, section 4.1).
            let account = engine.account()?;
            let member = account.is_some_and(|account| {
                self.workspaces[&workspace]
                    .0
                    .current_state()
                    .members
                    .contains_key(&account)
            });
            if !member {
                let cursor = engine.cursor(Scope::Workspace(workspace))?;
                if let Some(account) = account
                    && let Some((entries, accounts)) = self.removal(workspace, account, cursor)
                {
                    changes.extend(engine.take_in_removal(workspace, &entries, &accounts, 0)?);
                }
                continue;
            }
            let principals: Vec<Id> = self.workspaces[&workspace]
                .0
                .directory()
                .accounts
                .keys()
                .copied()
                .collect();
            for account in principals {
                let have = engine.account_log(&account).map(|log| log.sequence());
                let records = self
                    .accounts
                    .get(&account)
                    .map(|(_, stored)| log_records(stored))
                    .unwrap_or_default();
                for record in records {
                    if have.is_none_or(|have| record.tbs.sequence > have) {
                        engine.add_account_record(account, &record)?;
                        changes.accounts.insert(account);
                    }
                }
            }
            changes.extend(self.catch_up(engine, Scope::Workspace(workspace))?);
            changes.extend(engine.retry_pending(workspace)?);
        }
        Ok(changes)
    }
}

impl LocalServer {
    /// The stored objects of one resource of a workspace after `after`, as
    /// the server answers a resource request (sync, section 4.3).
    pub fn resource_objects(&self, workspace: Id, resource: Id, after: u64) -> ObjectBatch {
        let objects = self
            .workspaces
            .get(&workspace)
            .map(|(_, stored)| stored.as_slice())
            .unwrap_or_default()
            .iter()
            .filter(|stored| stored.position > after)
            .filter(|stored| match stored.object.parse() {
                Ok(AnyObject::ResourceKeys(keys)) => {
                    keys.items.iter().any(|item| item.resource == resource)
                }
                Ok(AnyObject::ResourceKeysV2(keys)) => {
                    keys.items.iter().any(|item| item.resource == resource)
                }
                Ok(AnyObject::UpdateBatch(batch)) => batch.tbs.header.resource == resource,
                Ok(AnyObject::UpdateBatchV2(batch)) => batch.tbs.header.resource == resource,
                Ok(AnyObject::Snapshot(snapshot)) => snapshot.tbs.header.resource == resource,
                Ok(AnyObject::SnapshotV2(snapshot)) => snapshot.tbs.header.resource == resource,
                Ok(AnyObject::CommentEvent(event)) => event.tbs.header.resource == resource,
                Ok(AnyObject::CommentEventV2(event)) => event.tbs.header.resource == resource,
                Ok(AnyObject::AttachmentManifest(manifest)) => {
                    manifest.tbs.header.resource == resource
                }
                Ok(AnyObject::AttachmentManifestV2(manifest)) => {
                    manifest.tbs.header.resource == resource
                }
                _ => false,
            })
            .cloned()
            .collect();
        ObjectBatch {
            objects,
            caught_up: true,
        }
    }

    /// The objects stored in an account's scope, in order.
    pub fn account_objects(&self, account: Id) -> Vec<refmd_protocol::sync::Object> {
        self.accounts
            .get(&account)
            .map(|(_, stored)| stored.iter().map(|object| object.object.clone()).collect())
            .unwrap_or_default()
    }

    /// The records of an account's log, for a guest that verifies the
    /// workspace's principals.
    pub fn account_records(&self, account: Id) -> Vec<refmd_protocol::account::AccountRecord> {
        self.accounts
            .get(&account)
            .map(|(_, stored)| log_records(stored))
            .unwrap_or_default()
    }

    /// What the link channel of `link` delivers to the guest with
    /// `certificate` after `after` (sync, section 9.3): the authorization
    /// log, excerpts of the key batches that name the resources the link's
    /// link keys cover, the content changes of those resources, the link
    /// keys, guest certificates, and profiles of the links that cover them,
    /// and the key deliveries addressed to the guest.
    pub fn guest_batch(
        &self,
        workspace: Id,
        link: Id,
        certificate: refmd_protocol::wire::Hash,
        after: u64,
    ) -> ObjectBatch {
        let stored = self
            .workspaces
            .get(&workspace)
            .map(|(_, stored)| stored.as_slice())
            .unwrap_or_default();
        let link_items = |object: &StoredObject| -> Option<(Id, Vec<Id>)> {
            match object.object.parse() {
                Ok(AnyObject::LinkKeys(record)) => Some((
                    record.tbs.link,
                    record.tbs.items.into_iter().map(|i| i.resource).collect(),
                )),
                Ok(AnyObject::LinkKeysV2(record)) => Some((
                    record.tbs.link,
                    record.tbs.items.into_iter().map(|i| i.resource).collect(),
                )),
                _ => None,
            }
        };
        let covered: std::collections::BTreeSet<Id> = stored
            .iter()
            .filter_map(link_items)
            .filter(|(l, _)| *l == link)
            .flat_map(|(_, resources)| resources)
            .collect();
        let links: std::collections::BTreeSet<Id> = stored
            .iter()
            .filter_map(link_items)
            .filter(|(_, resources)| resources.iter().any(|r| covered.contains(r)))
            .map(|(l, _)| l)
            .collect();
        let mut guest_links: std::collections::BTreeMap<refmd_protocol::wire::Hash, Id> =
            std::collections::BTreeMap::new();
        for object in stored {
            if let Ok(AnyObject::GuestCertificate(guest)) = object.object.parse() {
                guest_links.insert(
                    refmd_protocol::keys::guest_certificate_hash(&guest),
                    guest.tbs.link,
                );
            }
        }
        let mut objects = Vec::new();
        for object in stored.iter().filter(|object| object.position > after) {
            let deliver = match object.object.parse() {
                Ok(AnyObject::AuthorizationEntry(_) | AnyObject::AuthorizationEntryV2(_)) => true,
                Ok(AnyObject::LinkKeys(record)) => links.contains(&record.tbs.link),
                Ok(AnyObject::LinkKeysV2(record)) => links.contains(&record.tbs.link),
                Ok(AnyObject::ResourceKeys(keys)) => {
                    let indices = keys
                        .items
                        .iter()
                        .enumerate()
                        .filter(|(_, item)| covered.contains(&item.resource))
                        .map(|(index, _)| index);
                    for excerpt in keys.excerpts(indices) {
                        objects.push(StoredObject {
                            position: object.position,
                            stored: object.stored,
                            object: AnyObject::ResourceKeyExcerpt(excerpt).to_object(),
                        });
                    }
                    false
                }
                Ok(AnyObject::ResourceKeysV2(keys)) => {
                    let indices: Vec<usize> = keys
                        .items
                        .iter()
                        .enumerate()
                        .filter(|(_, item)| covered.contains(&item.resource))
                        .map(|(index, _)| index)
                        .collect();
                    if let Ok(excerpts) = keys.excerpts(indices) {
                        for excerpt in excerpts {
                            objects.push(StoredObject {
                                position: object.position,
                                stored: object.stored,
                                object: AnyObject::ResourceKeyExcerptV2(excerpt).to_object(),
                            });
                        }
                    }
                    false
                }
                Ok(AnyObject::GuestCertificate(guest)) => links.contains(&guest.tbs.link),
                Ok(AnyObject::GuestProfile(profile)) => links.contains(&profile.tbs.link),
                Ok(AnyObject::GuestProfileV2(profile)) => guest_links
                    .get(&profile.tbs.signer.certificate)
                    .is_some_and(|l| links.contains(l)),
                Ok(AnyObject::GuestKeyDelivery(delivery)) => {
                    delivery.tbs.context.guest_certificate == certificate
                }
                Ok(AnyObject::GuestKeyDeliveryV2(delivery)) => {
                    delivery.tbs.context.guest_certificate == certificate
                }
                Ok(AnyObject::UpdateBatch(batch)) => covered.contains(&batch.tbs.header.resource),
                Ok(AnyObject::UpdateBatchV2(batch)) => covered.contains(&batch.tbs.header.resource),
                Ok(AnyObject::Snapshot(snapshot)) => {
                    covered.contains(&snapshot.tbs.header.resource)
                }
                Ok(AnyObject::SnapshotV2(snapshot)) => {
                    covered.contains(&snapshot.tbs.header.resource)
                }
                Ok(AnyObject::AttachmentManifest(manifest)) => {
                    covered.contains(&manifest.tbs.header.resource)
                }
                Ok(AnyObject::AttachmentManifestV2(manifest)) => {
                    covered.contains(&manifest.tbs.header.resource)
                }
                Ok(AnyObject::CommentEvent(event)) => covered.contains(&event.tbs.header.resource),
                Ok(AnyObject::CommentEventV2(event)) => {
                    covered.contains(&event.tbs.header.resource)
                }
                _ => false,
            };
            if deliver {
                objects.push(object.clone());
            }
        }
        ObjectBatch {
            objects,
            caught_up: true,
        }
    }
}

use crate::account::forget::Removal;

impl LocalServer {
    /// What the server tells a device of `account`, at `cursor`, that joins
    /// `workspace` after the account was removed: the entries after the
    /// cursor up to the one that removed it, if it was a member at the
    /// cursor, and the records of the accounts they name.
    pub fn removal(&self, workspace: Id, account: Id, cursor: u64) -> Option<Removal> {
        if cursor == 0 {
            return None;
        }
        let logs: BTreeMap<Id, refmd_protocol::account::AccountLog> = self
            .accounts
            .iter()
            .filter_map(|(id, (view, _))| Some((*id, view.log()?.clone())))
            .collect();
        let (_, stored) = self.workspaces.get(&workspace)?;
        let mut view: Option<FederatedWorkspaceView> = None;
        let mut member_at_cursor = false;
        let mut tail = Vec::new();
        for object in stored {
            let is_auth = matches!(
                object.object.parse(),
                Ok(AnyObject::AuthorizationEntry(_) | AnyObject::AuthorizationEntryV2(_))
            );
            match (&mut view, object.object.parse()) {
                (None, Ok(AnyObject::AuthorizationEntry(entry))) => {
                    view =
                        Some(FederatedWorkspaceView::create_legacy_v1(&entry, logs.clone()).ok()?)
                }
                (None, Ok(AnyObject::AuthorizationEntryV2(entry))) => {
                    view = Some(FederatedWorkspaceView::create_v2(&entry, logs.clone()).ok()?)
                }
                (None, _) => return None,
                (Some(view), _) => {
                    view.apply(&Submission {
                        objects: vec![object.object.clone()],
                    })
                    .ok()?;
                }
            }
            if !is_auth {
                continue;
            }
            let member = view
                .as_ref()?
                .current_state()
                .members
                .contains_key(&account);
            if object.position <= cursor {
                member_at_cursor = member;
                continue;
            }
            if !member_at_cursor {
                return None;
            }
            tail.push(object.clone());
            if !member {
                let mut named: Vec<Id> = Vec::new();
                for stored in &tail {
                    match stored.object.parse() {
                        Ok(AnyObject::AuthorizationEntry(entry)) => {
                            named.push(entry.tbs.author_account);
                            named.extend(entry_accounts(&entry));
                        }
                        Ok(AnyObject::AuthorizationEntryV2(entry)) => {
                            named.push(entry.tbs.author_account);
                            match &entry.tbs.operation {
                                refmd_protocol::federation::OperationV2::AddMember(a) => {
                                    named.push(a.account);
                                }
                                refmd_protocol::federation::OperationV2::ChangeMemberRole(c) => {
                                    named.push(c.account);
                                }
                                refmd_protocol::federation::OperationV2::RemoveMember(r) => {
                                    named.push(r.account);
                                }
                                _ => {}
                            }
                        }
                        _ => {}
                    }
                }
                named.sort();
                named.dedup();
                let accounts = named
                    .into_iter()
                    .filter_map(|id| Some((id, log_records(&self.accounts.get(&id)?.1))))
                    .collect();
                return Some((
                    ObjectBatch {
                        objects: tail,
                        caught_up: true,
                    },
                    accounts,
                ));
            }
        }
        None
    }
}

/// The accounts an authorization entry adds, changes, or removes.
fn entry_accounts(entry: &refmd_protocol::authorization::AuthorizationEntry) -> Vec<Id> {
    use refmd_protocol::authorization::Operation;
    match &entry.tbs.operation {
        Operation::AddMember(operation) => vec![operation.account],
        Operation::ChangeMemberRole(operation) => vec![operation.account],
        Operation::RemoveMember(operation) => vec![operation.account],
        _ => Vec::new(),
    }
}

fn append(stored: &mut Vec<StoredObject>, submission: &Submission, clock: u64) {
    for object in &submission.objects {
        stored.push(StoredObject {
            position: stored.len() as u64 + 1,
            stored: clock,
            object: object.clone(),
        });
    }
}

fn log_records(stored: &[StoredObject]) -> Vec<refmd_protocol::account::AccountRecord> {
    stored
        .iter()
        .filter_map(|object| match object.object.parse() {
            Ok(AnyObject::AccountRecord(record)) => Some(record),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synchronizes_engines_through_the_local_server() {
        let mut server = LocalServer::default();
        let mut alice = engine();
        alice.create_account(1).unwrap();
        server.sync(&mut alice).unwrap();
        let workspace = alice.create_workspace("Notes", 2).unwrap();
        let changes = server.sync(&mut alice).unwrap();
        assert!(changes.workspaces.contains(&workspace));
        let document = alice
            .create_document(workspace, "Plan", crate::document::KIND_MARKDOWN, None, 3)
            .unwrap();
        alice
            .set_document_text(workspace, document, "Hello", 4)
            .unwrap();
        server.sync(&mut alice).unwrap();
        assert!(alice.scopes_with_outbox().unwrap().is_empty());
        assert_eq!(alice.documents(workspace).unwrap()[0].title, "Plan");
    }
}
