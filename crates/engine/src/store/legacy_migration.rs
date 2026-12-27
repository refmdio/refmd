//! Idempotent two-phase pure-v2 workspace rebuild migration.
//!
//! Legacy workspaces that still contain any v1 authorization entry (either pure
//! v1 or previously upgraded in place via `ProtocolUpgrade`) are rebuilt into a
//! brand-new native v2 workspace (`CreateWorkspaceV2` root, zero v1 objects):
//!
//! 1. **Prefetch**: The sync driver ensures every non-purged document and
//!    attachment chunk of the old workspace is stored locally.
//! 2. **Phase 1 (`start_legacy_migration`)**: Creates a new pure-v2 workspace
//!    preserving workspace settings, roles, members, all documents/folders/
//!    plugin-data with identical `resource: Id`s, trashed states, attachments
//!    with identical `attachment: Id`s, comments, Git Sync config/credentials,
//!    and restricted-device scopes. Records `migration.pure_v2.<old_hex> =
//!    new_ws` in device settings without deleting the old workspace yet.
//! 3. **Phase 2 (`finish_legacy_migration_if_synced`)**: Only after the new
//!    workspace's outbox is completely empty, all attachment chunks are
//!    uploaded and their manifests accepted, and the server has echoed back a
//!    verified pure-v2 view, deletes the old workspace via
//!    `AuthorizationEntryV2(DeleteWorkspace)` and removes the migration marker.

use std::collections::{BTreeMap, BTreeSet};

use refmd_protocol::account::{DeviceKind, ScopeEntry};
use refmd_protocol::authorization::Permissions;
use refmd_protocol::content::{CommentBody, CommentEventType};
use refmd_protocol::federation::{
    AddMemberV2, AuthorizationEntryContentV2, AuthorizationEntryV2, AuthorizationRefV2,
    ContentHeaderV2, OperationV2, ResourceKeysV2, SignerV2, TrashAction, WorkspaceKeyContextV2,
    authorization_entry_hash_v2, build_resource_key_item_v2, deliver_workspace_key_v2,
    seal_member_metadata_v2, seal_update_batch_v2,
};
use refmd_protocol::keys::crdt_peer;
use refmd_protocol::sync::{AnyObject, Object, ObjectType, Submission};
use refmd_protocol::wire::label::{aead, signature as sig_label};
use refmd_protocol::wire::ops::signed;
use refmd_protocol::wire::{Hash, Id, Timestamp, decode};
use rusqlite::params;
use zeroize::Zeroizing;

use crate::federation::{metadata_base, random_key, resource_wrap_base};
use crate::{
    Engine, Error, Scope, attachments, comments, counters, document, encode_id, outbox, secrets,
};

const MIGRATION_SETTING_PREFIX: &str = "migration.pure_v2.";

fn hex_id(id: Id) -> String {
    id.0.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn parse_hex_id(hex: &str) -> Option<Id> {
    if hex.len() != 32 {
        return None;
    }
    let mut bytes = [0u8; 16];
    for (i, slot) in bytes.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(Id(bytes))
}

fn migration_setting(old_workspace: Id) -> String {
    format!("{MIGRATION_SETTING_PREFIX}{}", hex_id(old_workspace))
}

struct MigratedDocument {
    resource: Id,
    title: String,
    kind: String,
    parent: Option<Id>,
    trashed: Option<u64>,
    body: String,
    tags: Vec<String>,
    attachments_map: BTreeMap<String, Id>,
    plugins: BTreeMap<String, String>,
    attachment_payloads: Vec<(Id, Zeroizing<Vec<u8>>)>,
    comment_threads: Vec<MigratedThread>,
}

struct MigratedThread {
    range: Option<std::ops::Range<usize>>,
    resolved: bool,
    comments: Vec<(String, Timestamp)>,
}

struct MigratedMember {
    account: Id,
    old_role: Id,
    home_server: Option<String>,
    fingerprint: Hash,
    encryption_generation: u32,
    encryption_key: refmd_protocol::wire::KemPublicKey,
    email: Option<String>,
}

struct MigrationSnapshot {
    private_settings: refmd_protocol::authorization::PrivateSettings,
    trash_days: u32,
    history_days: u32,
    role_defs: Vec<(Id, String, Permissions)>,
    members: Vec<MigratedMember>,
    docs: Vec<MigratedDocument>,
}

impl Engine {
    /// Returns all in-progress `(old_workspace, new_workspace)` pure-v2
    /// rebuild migrations persisted on this device.
    pub(crate) fn pending_legacy_migrations(&self) -> Result<Vec<(Id, Id)>, Error> {
        let mut statement = self
            .store()
            .connection()
            .prepare("SELECT name, value FROM settings WHERE name LIKE ?1")?;
        let pattern = format!("{MIGRATION_SETTING_PREFIX}%");
        let rows = statement.query_map([pattern], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        let mut pairs = Vec::new();
        for row in rows {
            let (name, value) = row?;
            let Some(hex) = name.strip_prefix(MIGRATION_SETTING_PREFIX) else {
                continue;
            };
            let (Some(old_ws), Ok(new_bytes)) =
                (parse_hex_id(hex), <[u8; 16]>::try_from(value.as_slice()))
            else {
                continue;
            };
            pairs.push((old_ws, Id(new_bytes)));
        }
        Ok(pairs)
    }

    /// Returns whether `workspace` still contains legacy v1 entries and this
    /// device is eligible (full-device owner, no local outbox, unforked) to
    /// rebuild it into a pure v2 workspace.
    pub(crate) fn needs_legacy_migration(&self, workspace: Id) -> Result<bool, Error> {
        let Some(view) = self.workspace(&workspace) else {
            return Ok(false);
        };
        if !view.has_legacy_v1_entries() || view.current_state().deleted {
            return Ok(false);
        }
        if !self.is_full_device()? || !self.is_owner(workspace) {
            return Ok(false);
        }
        if self.has_outbox(Scope::Workspace(workspace))?
            || self.refuse_if_forked(Some(workspace), None).is_err()
        {
            return Ok(false);
        }
        Ok(true)
    }

    /// Returns non-purged resource IDs declared in `workspace` whose document
    /// state is not yet held locally, so the sync driver can fetch them before
    /// starting a pure-v2 rebuild.
    pub(crate) fn missing_migration_documents(&self, workspace: Id) -> Result<Vec<Id>, Error> {
        let Some(view) = self.workspace(&workspace) else {
            return Ok(Vec::new());
        };
        let connection = self.store().connection();
        let mut declared = BTreeSet::new();
        {
            let mut stmt = connection.prepare(
                "SELECT DISTINCT resource FROM objects
                 WHERE scope_kind = 1 AND scope_id = ?1 AND status = 1 AND resource IS NOT NULL",
            )?;
            let rows = stmt.query_map(params![workspace.0.as_slice()], |row| {
                row.get::<_, Vec<u8>>(0)
            })?;
            for row in rows {
                let bytes = row?;
                if let Ok(raw) = <[u8; 16]>::try_from(bytes.as_slice()) {
                    declared.insert(Id(raw));
                }
            }
        }
        {
            let mut stmt = connection.prepare(
                "SELECT object FROM objects
                 WHERE scope_kind = 1 AND scope_id = ?1 AND status = 1
                   AND object_type IN (?2, ?3)",
            )?;
            let rows = stmt.query_map(
                params![
                    workspace.0.as_slice(),
                    ObjectType::ResourceKeys.value() as i64,
                    ObjectType::ResourceKeysV2.value() as i64,
                ],
                |row| row.get::<_, Vec<u8>>(0),
            )?;
            for row in rows {
                let raw = row?;
                match decode::<Object>(&raw).and_then(|o| o.parse()) {
                    Ok(AnyObject::ResourceKeys(batch)) => {
                        for item in batch.items {
                            declared.insert(item.resource);
                        }
                    }
                    Ok(AnyObject::ResourceKeysV2(batch)) => {
                        for item in batch.items {
                            declared.insert(item.resource);
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut missing = Vec::new();
        for resource in declared {
            if view.is_resource_purged(&resource) {
                continue;
            }
            if !self.holds_document(workspace, resource)? {
                missing.push(resource);
            }
        }
        Ok(missing)
    }

    /// Returns `(attachment, chunk_index)` pairs that must be downloaded from
    /// the server before `workspace` can be rebuilt without losing attachments.
    pub(crate) fn missing_migration_attachments(
        &self,
        workspace: Id,
    ) -> Result<Vec<(Id, u32)>, Error> {
        let Some(view) = self.workspace(&workspace) else {
            return Ok(Vec::new());
        };
        let (_, own_cert, _, _) = self.identity()?;
        let held_resources = self.all_stored_resource_ids(workspace)?;
        let mut attachment_ids = BTreeSet::new();
        for &resource in &held_resources {
            if view.is_resource_purged(&resource) {
                continue;
            }
            if let Ok(doc) =
                document::load(self.store().connection(), workspace, resource, &own_cert)
            {
                for &att in doc.attachments().values() {
                    attachment_ids.insert(att);
                }
            }
        }
        for (res, att) in self.accepted_manifest_attachments(workspace)? {
            if !view.is_resource_purged(&res) && held_resources.contains(&res) {
                attachment_ids.insert(att);
            }
        }
        let mut missing = Vec::new();
        for att in attachment_ids {
            if self.manifest(workspace, att)?.is_some() {
                for index in self.missing_chunks(workspace, att)? {
                    missing.push((att, index));
                }
            }
        }
        Ok(missing)
    }

    /// Phase 1 of pure-v2 rebuild migration: builds a brand-new native v2
    /// workspace copying all data from `old_ws` while preserving resource and
    /// attachment IDs, Git Sync config/credentials, and restricted device
    /// scopes. Idempotent: if already started, returns the existing `new_ws`.
    ///
    /// Does NOT delete `old_ws`; call [`Self::finish_legacy_migration_if_synced`]
    /// once `new_ws` has flushed all outbox items and attachment chunks.
    pub(crate) fn start_legacy_migration(
        &mut self,
        old_ws: Id,
        created: Timestamp,
    ) -> Result<Option<Id>, Error> {
        let marker = migration_setting(old_ws);
        if let Some(existing) = self.device_setting(&marker)?
            && let Ok(bytes) = <[u8; 16]>::try_from(existing.as_slice())
        {
            return Ok(Some(Id(bytes)));
        }
        if !self.needs_legacy_migration(old_ws)? {
            return Ok(None);
        }
        if !self.missing_migration_attachments(old_ws)?.is_empty() {
            return Ok(None);
        }

        let (_, certificate, own_account, own_log) = self.identity()?;
        let account_sequence = own_log.sequence();
        let own_log_clone = own_log.clone();

        let Some(snapshot) = self.collect_migration_snapshot(old_ws, own_account, certificate)?
        else {
            return Ok(None);
        };

        // Allocate the new pure-v2 workspace ID and compute base64url strings
        // for Git Sync / plugin-data rewriting.
        let new_ws = Id::random()?;
        let old_ws_b64 = encode_id(&old_ws);
        let new_ws_b64 = encode_id(&new_ws);

        // 1. Create the pure-v2 workspace root.
        let (mut latest_auth_head, wk_id, wk, role_map) = self.create_workspace_with_details(
            new_ws,
            &snapshot.private_settings,
            snapshot.trash_days,
            snapshot.history_days,
            &snapshot.role_defs,
            created,
        )?;

        // 2. Add non-owner members and deliver the new workspace key to them.
        if !snapshot.members.is_empty() {
            latest_auth_head = self.migrate_members(
                new_ws,
                latest_auth_head,
                wk_id,
                &wk,
                &snapshot.members,
                &role_map,
                created,
            )?;
        }

        let content_signer = SignerV2 {
            authorization: AuthorizationRefV2 {
                heads: vec![latest_auth_head],
            },
            account_sequence,
            certificate,
        };

        // 3. Recreate all documents, preserving exact `resource: Id`s, content,
        //    metadata, trashed state, plugin data (with workspace ID rewritten),
        //    attachments (preserving `attachment: Id`s), and comments.
        for migrated in snapshot.docs {
            self.migrate_document(
                new_ws,
                wk_id,
                &wk,
                latest_auth_head,
                &content_signer,
                migrated,
                &old_ws_b64,
                &new_ws_b64,
                created,
            )?;
        }

        // 4. Copy any workspace-scoped plugin secrets (including Git Sync PAT /
        //    SSH private & public keys) to the new workspace ID.
        self.copy_plugin_secrets_for_workspace(old_ws, new_ws)?;

        // 5. Update active restricted devices whose scope references `old_ws`
        //    so they seamlessly switch to `new_ws` (resource IDs are identical!).
        self.migrate_restricted_device_scopes(old_ws, new_ws, &own_log_clone, created)?;

        // 6. Record the idempotent migration marker so Phase 2 deletes `old_ws`
        //    only once `new_ws` has completely synced.
        self.set_device_setting(&marker, Some(&new_ws.0))?;
        Ok(Some(new_ws))
    }

    fn collect_migration_snapshot(
        &self,
        old_ws: Id,
        own_account: Id,
        certificate: Hash,
    ) -> Result<Option<MigrationSnapshot>, Error> {
        let view = self.workspace(&old_ws).ok_or(Error::NoWorkspace)?.clone();
        let state = view.current_state();

        let Some(private_settings) = self.private_settings(old_ws) else {
            // Workspace key not held locally; wait until synced.
            return Ok(None);
        };
        let role_defs = self.collect_migration_roles(old_ws, state)?;
        let Some(members) = self.collect_migration_members(&view, state, own_account) else {
            return Ok(None);
        };
        let Some(docs) = self.collect_migration_documents(old_ws, &view, certificate)? else {
            return Ok(None);
        };

        Ok(Some(MigrationSnapshot {
            private_settings,
            trash_days: state.trash_retention_days,
            history_days: state.history_retention_days,
            role_defs,
            members,
            docs,
        }))
    }

    fn collect_migration_roles(
        &self,
        old_ws: Id,
        state: &refmd_protocol::federation::ResolvedWorkspaceState,
    ) -> Result<Vec<(Id, String, Permissions)>, Error> {
        let mut role_defs = Vec::new();
        for (&role_id, &permissions) in &state.roles {
            if role_id == Id::OWNER_ROLE {
                continue;
            }
            let name = match state.role_names.get(&role_id) {
                Some(meta) => {
                    let bytes = self.decrypt_resolved_metadata(old_ws, meta)?;
                    String::from_utf8(bytes).unwrap_or_default()
                }
                None => String::new(),
            };
            role_defs.push((role_id, name, permissions));
        }
        Ok(role_defs)
    }

    fn collect_migration_members(
        &self,
        view: &refmd_protocol::federation::FederatedWorkspaceView,
        state: &refmd_protocol::federation::ResolvedWorkspaceState,
        own_account: Id,
    ) -> Option<Vec<MigratedMember>> {
        let mut members = Vec::new();
        for (&member_id, member) in &state.members {
            if member_id == own_account {
                continue;
            }
            let member_log = view
                .directory()
                .accounts
                .get(&member_id)
                .or_else(|| self.account_log(&member_id))?;
            let enc = member_log.usable_encryption_key()?;
            members.push(MigratedMember {
                account: member_id,
                old_role: member.role,
                home_server: member.home_server.clone(),
                fingerprint: member_log.fingerprint(),
                encryption_generation: enc.generation,
                encryption_key: enc.key.clone(),
                email: self
                    .remembered_email(member_id)
                    .or_else(|| self.member_email(member_id)),
            });
        }
        Some(members)
    }

    fn collect_migration_documents(
        &self,
        old_ws: Id,
        view: &refmd_protocol::federation::FederatedWorkspaceView,
        certificate: Hash,
    ) -> Result<Option<Vec<MigratedDocument>>, Error> {
        let held_resources = self.all_stored_resource_ids(old_ws)?;
        let manifest_map = self.accepted_manifest_attachments_by_resource(old_ws)?;
        let mut docs = Vec::new();
        for resource in held_resources {
            if view.is_resource_purged(&resource) {
                continue;
            }
            let doc = document::load(self.store().connection(), old_ws, resource, &certificate)?;
            let attachments_map = doc.attachments();
            let mut att_ids: BTreeSet<Id> = attachments_map.values().copied().collect();
            if let Some(manifest_atts) = manifest_map.get(&resource) {
                att_ids.extend(manifest_atts.iter().copied());
            }
            let mut attachment_payloads = Vec::new();
            for att_id in att_ids {
                if self.manifest(old_ws, att_id)?.is_some() {
                    let Some(bytes) = self.attachment_data(old_ws, att_id)? else {
                        return Ok(None);
                    };
                    attachment_payloads.push((att_id, bytes));
                }
            }
            let comment_threads = self
                .comments(old_ws, resource)?
                .into_iter()
                .filter_map(|thread| {
                    let live_comments: Vec<(String, Timestamp)> = thread
                        .comments
                        .into_iter()
                        .filter(|c| !c.deleted)
                        .map(|c| (c.text, c.created))
                        .collect();
                    if live_comments.is_empty() {
                        return None;
                    }
                    Some(MigratedThread {
                        range: thread.range,
                        resolved: thread.resolved,
                        comments: live_comments,
                    })
                })
                .collect();

            docs.push(MigratedDocument {
                resource,
                title: doc.title(),
                kind: doc.kind(),
                parent: doc.parent(),
                trashed: doc.trashed(),
                body: doc.body().to_string(),
                tags: doc.tags(),
                attachments_map,
                plugins: doc.all_plugin_data(),
                attachment_payloads,
                comment_threads,
            });
        }
        Ok(Some(topo_sort_documents(docs)))
    }

    #[allow(clippy::too_many_arguments)]
    fn migrate_members(
        &mut self,
        new_ws: Id,
        latest_auth_head: Hash,
        wk_id: Hash,
        wk: &[u8; 32],
        members: &[MigratedMember],
        role_map: &BTreeMap<Id, Id>,
        created: Timestamp,
    ) -> Result<Hash, Error> {
        let (device, certificate, own_account, own_log) = self.identity()?;
        let account_sequence = own_log.sequence();
        self.store_mut()
            .transaction(|transaction| -> Result<Hash, Error> {
                let mut parents = vec![latest_auth_head];
                let mut objects = Vec::with_capacity(members.len() * 2);
                for member in members {
                    let mapped_role = if member.old_role == Id::OWNER_ROLE {
                        Id::OWNER_ROLE
                    } else {
                        *role_map
                            .get(&member.old_role)
                            .ok_or(Error::Refused("missing mapped role"))?
                    };
                    let address = member
                        .email
                        .as_ref()
                        .map(|addr| {
                            let generation = counters::reserve(
                                transaction,
                                &metadata_base(new_ws, wk_id),
                                aead::MEMBER_ADDRESS_V2.as_str(),
                                1,
                            )?;
                            Ok::<_, Error>(seal_member_metadata_v2(
                                new_ws,
                                wk_id,
                                member.account,
                                aead::MEMBER_ADDRESS_V2,
                                addr.as_bytes(),
                                wk,
                                &certificate,
                                generation,
                            )?)
                        })
                        .transpose()?;
                    let entry: AuthorizationEntryV2 = signed(
                        &device.signing,
                        sig_label::AUTHORIZATION_ENTRY_V2,
                        AuthorizationEntryContentV2 {
                            workspace: new_ws,
                            parents: parents.clone(),
                            auth_parents: parents,
                            created,
                            author_account: own_account,
                            author_certificate: certificate,
                            author_account_sequence: account_sequence,
                            operation: OperationV2::AddMember(AddMemberV2 {
                                account: member.account,
                                identity_fingerprint: member.fingerprint,
                                role: mapped_role,
                                home_server: member
                                    .home_server
                                    .as_ref()
                                    .map(|s| s.as_bytes().to_vec()),
                                address,
                            }),
                        },
                    )?;
                    let h = authorization_entry_hash_v2(&entry);
                    parents = vec![h];
                    objects.push(AnyObject::AuthorizationEntryV2(entry).to_object());
                }
                let final_head = parents[0];
                let signer = SignerV2 {
                    certificate,
                    account_sequence,
                    authorization: AuthorizationRefV2 {
                        heads: vec![final_head],
                    },
                };
                for member in members {
                    let delivery = deliver_workspace_key_v2(
                        WorkspaceKeyContextV2 {
                            workspace: new_ws,
                            workspace_key_id: wk_id,
                            recipient_account: member.account,
                            encryption_generation: member.encryption_generation,
                        },
                        wk,
                        &member.encryption_key,
                        signer.clone(),
                        &device.signing,
                    )?;
                    objects.push(AnyObject::WorkspaceKeyDeliveryV2(delivery).to_object());
                }
                outbox::queue(
                    transaction,
                    Scope::Workspace(new_ws),
                    &Submission { objects },
                    created,
                )?;
                Ok(final_head)
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn migrate_document(
        &mut self,
        new_ws: Id,
        wk_id: Hash,
        wk: &[u8; 32],
        latest_auth_head: Hash,
        content_signer: &SignerV2,
        migrated: MigratedDocument,
        old_ws_b64: &str,
        new_ws_b64: &str,
        created: Timestamp,
    ) -> Result<(), Error> {
        let (device, certificate, _, _) = self.identity()?;
        let resource = migrated.resource;
        let new_rk = random_key()?;
        let mut new_doc = document::Document::new(crdt_peer(resource, &certificate))?;
        new_doc.set_title(&migrated.title)?;
        new_doc.set_meta("type", migrated.kind.as_str())?;
        if let Some(parent) = migrated.parent {
            new_doc.set_meta("parent", parent.0.to_vec())?;
        }
        if let Some(trashed_at) = migrated.trashed {
            new_doc.set_trashed(Some(trashed_at))?;
        }
        if !migrated.body.is_empty() {
            new_doc.replace_body(&migrated.body)?;
        }
        if !migrated.tags.is_empty() {
            new_doc.set_tags(&migrated.tags)?;
        }
        for (path_key, att_id) in &migrated.attachments_map {
            new_doc.set_attachment_entry(path_key, *att_id)?;
        }
        for (plugin_id, raw_value) in &migrated.plugins {
            let rewritten = raw_value.replace(old_ws_b64, new_ws_b64);
            new_doc.set_plugin_data(plugin_id, Some(&rewritten))?;
        }
        let updates = new_doc.take_update()?.expect("initial migrated document");

        let rk_id = self
            .store_mut()
            .transaction(|transaction| -> Result<Hash, Error> {
                let wrap_gen = counters::reserve(
                    transaction,
                    &resource_wrap_base(new_ws, wk_id),
                    aead::RESOURCE_KEY_V2.as_str(),
                    1,
                )?;
                let item = build_resource_key_item_v2(
                    new_ws,
                    resource,
                    wk_id,
                    wk,
                    &new_rk,
                    &[],
                    &certificate,
                    wrap_gen,
                    0,
                )?;
                let rk_id = item.key_id;
                let keys_batch = ResourceKeysV2::sign(
                    new_ws,
                    wk_id,
                    content_signer.clone(),
                    vec![item],
                    &device.signing,
                )?;
                let sequence = counters::next_header_sequence(transaction, &new_ws.0, &resource.0)?;
                let mut base = b"update-v2:".to_vec();
                base.extend_from_slice(&new_ws.0);
                base.extend_from_slice(&resource.0);
                base.extend_from_slice(&rk_id.0);
                let generation =
                    counters::reserve(transaction, &base, aead::UPDATE_BATCH_V2.as_str(), 1)?;
                let header = ContentHeaderV2 {
                    workspace: new_ws,
                    resource,
                    resource_key_id: rk_id,
                    signer: content_signer.clone(),
                    sequence,
                };
                let batch =
                    seal_update_batch_v2(header, &updates, &new_rk, &device.signing, generation)?;
                transaction.execute(
                "INSERT OR IGNORE INTO resource_keys_v2 (workspace, resource, key_id, key, poisoned)
                 VALUES (?1, ?2, ?3, ?4, 0)",
                params![
                    new_ws.0.as_slice(),
                    resource.0.as_slice(),
                    rk_id.0.as_slice(),
                    new_rk.as_slice()
                ],
            )?;
                document::save(transaction, new_ws, resource, &mut new_doc)?;
                outbox::queue(
                    transaction,
                    Scope::Workspace(new_ws),
                    &Submission {
                        objects: vec![
                            AnyObject::ResourceKeysV2(keys_batch).to_object(),
                            AnyObject::UpdateBatchV2(batch).to_object(),
                        ],
                    },
                    created,
                )?;
                Ok(rk_id)
            })?;

        if migrated.trashed.is_some() {
            let trash_event = self.create_trash_event(
                new_ws,
                resource,
                TrashAction::Trash,
                Vec::new(),
                AuthorizationRefV2 {
                    heads: vec![latest_auth_head],
                },
                created,
            )?;
            outbox::queue(
                self.store().connection(),
                Scope::Workspace(new_ws),
                &Submission {
                    objects: vec![AnyObject::ResourceTrashEvent(trash_event).to_object()],
                },
                created,
            )?;
        }

        // Re-encrypt attachments preserving exact `attachment: Id`.
        for (att_id, plaintext) in &migrated.attachment_payloads {
            attachments::seal_and_store_attachment_with_id(
                self.store_mut(),
                new_ws,
                resource,
                *att_id,
                rk_id,
                &new_rk,
                content_signer.clone(),
                &device.signing,
                plaintext,
                created,
            )?;
        }

        // Recreate comments and thread resolved states.
        self.migrate_document_comments(
            new_ws,
            resource,
            rk_id,
            &new_rk,
            content_signer,
            &new_doc,
            &migrated.comment_threads,
            created,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn migrate_document_comments(
        &mut self,
        new_ws: Id,
        resource: Id,
        rk_id: Hash,
        new_rk: &[u8; 32],
        content_signer: &SignerV2,
        new_doc: &document::Document,
        comment_threads: &[MigratedThread],
        created: Timestamp,
    ) -> Result<(), Error> {
        let (device, _, _, _) = self.identity()?;
        for thread in comment_threads {
            let (start, end) = match &thread.range {
                Some(range) if !range.is_empty() => {
                    new_doc.range_cursors(range.clone()).unwrap_or_default()
                }
                _ => (Vec::new(), Vec::new()),
            };
            let mut thread_id = None;
            for (index, (text, comment_created)) in thread.comments.iter().enumerate() {
                let comment_id = Id::random()?;
                let tid = *thread_id.get_or_insert(comment_id);
                let body = CommentBody {
                    thread: tid,
                    start: if index == 0 {
                        start.clone()
                    } else {
                        Vec::new()
                    },
                    end: if index == 0 { end.clone() } else { Vec::new() },
                    created: *comment_created,
                    text: text.as_bytes().to_vec(),
                };
                comments::queue_comment_event(
                    self.store_mut(),
                    None,
                    new_ws,
                    resource,
                    rk_id,
                    new_rk,
                    content_signer.clone(),
                    &device.signing,
                    CommentEventType::Post,
                    comment_id,
                    Some(&body),
                    created,
                )?;
            }
            if thread.resolved
                && let Some(tid) = thread_id
            {
                comments::queue_comment_event(
                    self.store_mut(),
                    None,
                    new_ws,
                    resource,
                    rk_id,
                    new_rk,
                    content_signer.clone(),
                    &device.signing,
                    CommentEventType::Resolve,
                    tid,
                    None,
                    created,
                )?;
            }
        }
        Ok(())
    }

    fn migrate_restricted_device_scopes(
        &mut self,
        old_ws: Id,
        new_ws: Id,
        own_log: &refmd_protocol::account::AccountLog,
        created: Timestamp,
    ) -> Result<(), Error> {
        let restricted_to_update: Vec<(Id, Vec<ScopeEntry>)> = own_log
            .devices()
            .filter(|entry| entry.revoked_at.is_none())
            .filter_map(|entry| {
                let DeviceKind::Restricted(scope) = &entry.certificate.kind else {
                    return None;
                };
                if !scope.iter().any(|s| s.workspace == old_ws) {
                    return None;
                }
                let mut updated = Vec::with_capacity(scope.len());
                for item in scope {
                    let replaced = if item.workspace == old_ws {
                        ScopeEntry {
                            workspace: new_ws,
                            resource: item.resource,
                            permissions: item.permissions,
                        }
                    } else {
                        item.clone()
                    };
                    if !updated.contains(&replaced) {
                        updated.push(replaced);
                    }
                }
                Some((entry.certificate.device, updated))
            })
            .collect();
        for (restricted_device, new_scope) in restricted_to_update {
            self.change_restricted_scope(restricted_device, new_scope, created)?;
        }
        Ok(())
    }

    /// Phase 2 of pure-v2 rebuild migration: deletes `old_ws` once `new_ws` has
    /// zero pending outbox items, zero pending attachment chunks, and a
    /// verified pure-v2 view echoed back from the server.
    pub(crate) fn finish_legacy_migration_if_synced(
        &mut self,
        old_ws: Id,
        created: Timestamp,
    ) -> Result<bool, Error> {
        let marker = migration_setting(old_ws);
        let Some(raw) = self.device_setting(&marker)? else {
            return Ok(false);
        };
        let Ok(bytes) = <[u8; 16]>::try_from(raw.as_slice()) else {
            self.set_device_setting(&marker, None)?;
            return Ok(false);
        };
        let new_ws = Id(bytes);

        let Some(old_view) = self.workspace(&old_ws) else {
            self.set_device_setting(&marker, None)?;
            return Ok(false);
        };
        if old_view.current_state().deleted {
            self.set_device_setting(&marker, None)?;
            return Ok(false);
        }

        if self.has_outbox(Scope::Workspace(new_ws))? {
            return Ok(false);
        }
        if self.has_pending_chunks_for_workspace(new_ws)? {
            return Ok(false);
        }
        let Some(new_view) = self.workspace(&new_ws) else {
            return Ok(false);
        };
        if !new_view.is_v2() || new_view.has_legacy_v1_entries() || new_view.current_state().deleted
        {
            return Ok(false);
        }

        self.delete_workspace(old_ws, created)?;
        self.set_device_setting(&marker, None)?;
        Ok(true)
    }

    fn all_stored_resource_ids(&self, workspace: Id) -> Result<BTreeSet<Id>, Error> {
        let mut stmt = self
            .store()
            .connection()
            .prepare("SELECT resource FROM documents WHERE workspace = ?1")?;
        let rows = stmt.query_map(params![workspace.0.as_slice()], |row| {
            row.get::<_, Vec<u8>>(0)
        })?;
        let mut out = BTreeSet::new();
        for row in rows {
            let bytes = row?;
            if let Ok(raw) = <[u8; 16]>::try_from(bytes.as_slice()) {
                out.insert(Id(raw));
            }
        }
        Ok(out)
    }

    fn accepted_manifest_attachments(&self, workspace: Id) -> Result<Vec<(Id, Id)>, Error> {
        let mut stmt = self.store().connection().prepare(
            "SELECT object FROM objects
             WHERE scope_kind = 1 AND scope_id = ?1 AND status = 1
               AND object_type IN (?2, ?3)",
        )?;
        let rows = stmt.query_map(
            params![
                workspace.0.as_slice(),
                ObjectType::AttachmentManifest.value() as i64,
                ObjectType::AttachmentManifestV2.value() as i64,
            ],
            |row| row.get::<_, Vec<u8>>(0),
        )?;
        let mut out = Vec::new();
        for row in rows {
            let raw = row?;
            match decode::<Object>(&raw).and_then(|o| o.parse()) {
                Ok(AnyObject::AttachmentManifest(m)) => {
                    out.push((m.tbs.header.resource, m.tbs.attachment));
                }
                Ok(AnyObject::AttachmentManifestV2(m)) => {
                    out.push((m.tbs.header.resource, m.tbs.attachment));
                }
                _ => {}
            }
        }
        Ok(out)
    }

    fn accepted_manifest_attachments_by_resource(
        &self,
        workspace: Id,
    ) -> Result<BTreeMap<Id, BTreeSet<Id>>, Error> {
        let mut by_res: BTreeMap<Id, BTreeSet<Id>> = BTreeMap::new();
        for (res, att) in self.accepted_manifest_attachments(workspace)? {
            by_res.entry(res).or_default().insert(att);
        }
        Ok(by_res)
    }

    fn copy_plugin_secrets_for_workspace(&self, old_ws: Id, new_ws: Id) -> Result<(), Error> {
        let old_b64 = encode_id(&old_ws);
        let new_b64 = encode_id(&new_ws);
        let connection = self.store().connection();
        let rows: Vec<(String, Vec<u8>)> = {
            let mut stmt =
                connection.prepare("SELECT name, value FROM secrets WHERE name LIKE 'plugin.%'")?;
            let mapped = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
            })?;
            mapped.collect::<Result<Vec<_>, _>>()?
        };
        for (name, value) in rows {
            if !name.contains(&old_b64) {
                continue;
            }
            let new_name = name.replace(&old_b64, &new_b64);
            if secrets::get(connection, &new_name)?.is_none() {
                secrets::put(connection, &new_name, &value)?;
            }
        }
        Ok(())
    }
}

fn topo_sort_documents(docs: Vec<MigratedDocument>) -> Vec<MigratedDocument> {
    let mut by_id: BTreeMap<Id, MigratedDocument> =
        docs.into_iter().map(|d| (d.resource, d)).collect();
    let ids: Vec<Id> = by_id.keys().copied().collect();
    let mut visited = BTreeSet::new();
    let mut visiting = BTreeSet::new();
    let mut order = Vec::with_capacity(by_id.len());

    fn visit(
        id: Id,
        by_id: &BTreeMap<Id, MigratedDocument>,
        visited: &mut BTreeSet<Id>,
        visiting: &mut BTreeSet<Id>,
        order: &mut Vec<Id>,
    ) {
        if visited.contains(&id) || !visiting.insert(id) {
            return;
        }
        if let Some(parent) = by_id.get(&id).and_then(|d| d.parent)
            && by_id.contains_key(&parent)
        {
            visit(parent, by_id, visited, visiting, order);
        }
        visiting.remove(&id);
        if visited.insert(id) {
            order.push(id);
        }
    }

    for id in ids {
        visit(id, &by_id, &mut visited, &mut visiting, &mut order);
    }
    order
        .into_iter()
        .filter_map(|id| by_id.remove(&id))
        .collect()
}
