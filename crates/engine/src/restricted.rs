//! Restricted devices (key hierarchy, section 2.4; requirement F-EXT-5):
//! automation clients certified by a full device for some workspaces or
//! resources and permissions. They hold no account secrets; a full device
//! of the account delivers them only the keys within their scope, sealed to
//! their device encryption key, and delivers again after keys are replaced.

use std::collections::BTreeSet;

use refmd_protocol::acceptance::accept_scoped_keys_delivery;
use refmd_protocol::account::{AccountRecordBody, DeviceCertificate, DeviceKind, ScopeEntry};
use refmd_protocol::federation::{
    KeyItemV2, ResourceKeyIdContext, ScopedKeysContextV2, ScopedKeysV2, WorkspaceKeyIdContext,
    deliver_scoped_keys_v2, open_scoped_keys_v2, resource_key_id, workspace_key_id,
};
use refmd_protocol::keys::{
    KeyItem, KeyItemType, ResourceVersion, ScopedKeys, ScopedKeysContext, WorkspaceEpoch,
    deliver_scoped_keys, open_scoped_keys, resource_key_check, workspace_key_check,
};
use refmd_protocol::policy::{
    RestrictedEnrollmentDecision, can_change_restricted_scope, can_deliver_scoped_workspace,
    can_use_workspace_key_v2, device_works_in_workspace, evaluate_restricted_enrollment,
};
use refmd_protocol::sync::{AnyObject, Submission};
use refmd_protocol::wire::label::signature as label;
use refmd_protocol::wire::ops::signed;
use refmd_protocol::wire::{Hash, Id, Timestamp};
use rusqlite::params;
use zeroize::Zeroizing;

use crate::enrollment::secret;
use crate::secrets::{self, name};
use crate::{Changes, Engine, Error, Scope, outbox};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// What this device delivered to a restricted device's certificate.
/// Deliveries must name the recipient's valid certificate, so a device
/// certified again, with another scope or by a full device's revocation,
/// is delivered everything again under its new certificate.
fn delivered_setting(device: Id, certificate: Hash) -> String {
    format!("scoped-keys.{}.{}", hex(&device.0), hex(&certificate.0))
}

/// The prefix of the records of deliveries to a device, for any of its
/// certificates.
fn delivered_prefix(device: Id) -> String {
    format!("scoped-keys.{}.", hex(&device.0))
}

fn delivered_setting_v2(device: Id, certificate: Hash) -> String {
    format!("scoped-keys-v2.{}.{}", hex(&device.0), hex(&certificate.0))
}

fn delivered_prefix_v2(device: Id) -> String {
    format!("scoped-keys-v2.{}.", hex(&device.0))
}

/// A key item's identity, without the key.
type ItemName = (u8, Id, u64);

type ItemNameV2 = (u8, Id, Option<Id>, Hash);

fn item_name(item: &KeyItem) -> ItemName {
    let kind = match item.kind {
        KeyItemType::WorkspaceKey => 1,
        KeyItemType::ResourceKey => 2,
    };
    (kind, item.id, item.version)
}

fn item_name_v2(item: &KeyItemV2) -> ItemNameV2 {
    let kind = match item.kind {
        KeyItemType::WorkspaceKey => 1,
        KeyItemType::ResourceKey => 2,
    };
    (kind, item.workspace, item.resource, item.key_id)
}

impl Engine {
    /// The scope of this device, if it is a restricted device.
    pub fn device_scope(&self) -> Option<Vec<ScopeEntry>> {
        let account = self.account().ok()??;
        let device = self.device_keys_only().ok()?.device;
        match &self
            .account_log(&account)?
            .device(&device)?
            .certificate
            .kind
        {
            DeviceKind::Restricted(scope) => Some(scope.clone()),
            DeviceKind::Full => None,
        }
    }

    /// Whether this device is a certified restricted device.
    pub fn is_restricted_device(&self) -> Result<bool, Error> {
        Ok(self.device_scope().is_some()
            && secrets::get(self.store().connection(), name::DEVICE_CERTIFICATE)?.is_some())
    }

    /// The workspaces a restricted device works in.
    pub fn scope_workspaces(&self) -> Option<Vec<Id>> {
        let scope = self.device_scope()?;
        let workspaces: BTreeSet<Id> = scope.iter().map(|entry| entry.workspace).collect();
        Some(workspaces.into_iter().collect())
    }

    /// Whether this device works in `workspace`: a full device in any of the
    /// account's workspaces, a restricted device only in those of its scope.
    /// Sessions join no other workspace, whatever the server lists.
    pub fn works_in(&self, workspace: Id) -> bool {
        match self.scope_workspaces() {
            None => device_works_in_workspace(false, &[], &workspace),
            Some(scope) => device_works_in_workspace(true, &scope, &workspace),
        }
    }

    /// On a new device: becomes a restricted device once a full device has
    /// certified it as one. Returns whether it is one.
    pub(crate) fn complete_restricted_enrollment(&mut self) -> Result<bool, Error> {
        let Some(account) = self.account()? else {
            return Ok(false);
        };
        let Ok(keys) = self.device_keys_only() else {
            return Ok(false);
        };
        let Some(entry) = self
            .account_log(&account)
            .and_then(|log| log.device(&keys.device))
            .filter(|entry| entry.revoked_at.is_none())
            .cloned()
        else {
            return Ok(false);
        };
        let is_active_restricted = matches!(entry.certificate.kind, DeviceKind::Restricted(_));
        let certificate = entry.certificate_hash;
        let stored = secrets::get_fixed::<48>(self.store().connection(), name::DEVICE_CERTIFICATE)?;
        let matches_stored = stored
            .as_ref()
            .is_some_and(|stored| **stored == certificate.0);
        // Certified again, with another scope or by a new certification key
        // (key hierarchy, section 2.6): the device adopts its latest
        // certificate if it carries its own keys. It compared codes when it
        // was first certified.
        let enrolled = stored.is_some_and(|stored| {
            self.account_log(&account)
                .is_some_and(|log| log.contains_certificate(&Hash(*stored)))
        });
        let revealed_nonce = self.revealed_nonce()?.is_some();
        match evaluate_restricted_enrollment(
            is_active_restricted,
            matches_stored,
            enrolled,
            revealed_nonce,
        ) {
            RestrictedEnrollmentDecision::NotApplicable => Ok(false),
            RestrictedEnrollmentDecision::AlreadyCurrent => Ok(true),
            RestrictedEnrollmentDecision::AdoptReissued => {
                self.check_own_certificate(&entry.certificate, DeviceKind::Restricted(Vec::new()))?;
                secrets::put(
                    self.store().connection(),
                    name::DEVICE_CERTIFICATE,
                    &certificate.0,
                )?;
                Ok(true)
            }
            RestrictedEnrollmentDecision::RefuseMissingComparison => {
                self.check_own_certificate(&entry.certificate, DeviceKind::Restricted(Vec::new()))?;
                Err(Error::Refused("certified without a comparison"))
            }
            RestrictedEnrollmentDecision::CompleteFirstEnrollment => {
                self.check_own_certificate(&entry.certificate, DeviceKind::Restricted(Vec::new()))?;
                self.store_mut()
                    .transaction(|transaction| -> Result<(), Error> {
                        secrets::put(transaction, name::DEVICE_CERTIFICATE, &certificate.0)?;
                        transaction.execute(
                            "DELETE FROM secrets WHERE name IN (?1, ?2)",
                            [secret::REQUEST, secret::REVEAL],
                        )?;
                        Ok(())
                    })?;
                Ok(true)
            }
        }
    }

    /// Certifies a restricted device of the account again with another
    /// scope (authorization, section 6), and delivers it the keys within the
    /// new scope, to its new certificate. Narrowing the scope replaces no keys: the device
    /// deletes what it no longer works in, and a device that must lose what
    /// it holds is removed instead.
    pub fn change_restricted_scope(
        &mut self,
        device: Id,
        scope: Vec<ScopeEntry>,
        created: Timestamp,
    ) -> Result<(), Error> {
        let is_full = self.is_full_device()?;
        if scope.is_empty() {
            return Err(Error::Refused("empty scope"));
        }
        if !is_full {
            return Err(Error::Refused("only a full device certifies devices"));
        }
        let account = self.account()?.ok_or(Error::NoAccount)?;
        let log = self.account_log(&account).ok_or(Error::NoAccount)?.clone();
        let current = log
            .device(&device)
            .filter(|entry| entry.revoked_at.is_none())
            .ok_or(Error::Refused("no such device"))?
            .certificate
            .clone();
        if !can_change_restricted_scope(
            is_full,
            scope.len(),
            matches!(current.kind, DeviceKind::Restricted(_)),
        ) {
            return Err(Error::Refused("not a restricted device"));
        }
        let certification = self.account_secrets()?.certification_key()?;
        let record = signed(
            &certification,
            label::DEVICE_CERTIFICATE,
            log.next_content(
                created,
                AccountRecordBody::DeviceCertificate(DeviceCertificate {
                    kind: DeviceKind::Restricted(scope),
                    ..current
                }),
            ),
        )?;
        self.add_account_record(account, &record)?;
        outbox::queue(
            self.store().connection(),
            Scope::Account(account),
            &Submission {
                objects: vec![AnyObject::AccountRecord(record).to_object()],
            },
            created,
        )?;
        // Deliveries name the device's valid certificate, which is now the
        // new one: every key within the new scope is delivered again.
        self.deliver_scoped_keys(created)?;
        Ok(())
    }

    /// The keys within a restricted device's scope that this device holds.
    fn keys_in_scope(&self, scope: &[ScopeEntry]) -> Result<Vec<KeyItem>, Error> {
        let connection = self.store().connection();
        let mut items = Vec::new();
        for entry in scope {
            match entry.resource {
                None => {
                    let mut statement = connection
                        .prepare("SELECT epoch, key FROM workspace_keys WHERE workspace = ?1")?;
                    let rows = statement.query_map(params![entry.workspace.0.to_vec()], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
                    })?;
                    for row in rows {
                        let (epoch, key) = row?;
                        if let Ok(key) = <[u8; 32]>::try_from(key.as_slice()) {
                            items.push(KeyItem {
                                kind: KeyItemType::WorkspaceKey,
                                id: entry.workspace,
                                version: epoch as u64,
                                key: Zeroizing::new(key),
                            });
                        }
                    }
                }
                Some(resource) => {
                    // The resource and what this device knows beneath it.
                    let documents = self.all_documents(entry.workspace)?;
                    let mut covered = vec![resource];
                    let mut index = 0;
                    while index < covered.len() {
                        let parent = covered[index];
                        for document in &documents {
                            if document.parent == Some(parent)
                                && !covered.contains(&document.resource)
                            {
                                covered.push(document.resource);
                            }
                        }
                        index += 1;
                    }
                    let mut statement = connection.prepare(
                        "SELECT version, key FROM resource_keys WHERE workspace = ?1 AND resource = ?2",
                    )?;
                    for resource in covered {
                        let rows = statement.query_map(
                            params![entry.workspace.0.to_vec(), resource.0.to_vec()],
                            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
                        )?;
                        for row in rows {
                            let (version, key) = row?;
                            if let Ok(key) = <[u8; 32]>::try_from(key.as_slice()) {
                                items.push(KeyItem {
                                    kind: KeyItemType::ResourceKey,
                                    id: resource,
                                    version: version as u64,
                                    key: Zeroizing::new(key),
                                });
                            }
                        }
                    }
                }
            }
        }
        Ok(items)
    }

    /// The v2 keys within a restricted device's scope that this device holds.
    fn keys_in_scope_v2(&self, scope: &[ScopeEntry]) -> Result<Vec<KeyItemV2>, Error> {
        let connection = self.store().connection();
        let mut items = Vec::new();
        for entry in scope {
            match entry.resource {
                None => {
                    let mut statement = connection.prepare(
                        "SELECT key_id, key FROM workspace_keys_v2
                         WHERE workspace = ?1 AND poisoned = 0",
                    )?;
                    let rows = statement
                        .query_map(params![entry.workspace.0.as_slice()], |row| {
                            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
                        })?;
                    for row in rows {
                        let (key_id, key) = row?;
                        if let (Ok(key_id), Ok(key)) = (
                            <[u8; 48]>::try_from(key_id.as_slice()),
                            <[u8; 32]>::try_from(key.as_slice()),
                        ) {
                            items.push(KeyItemV2 {
                                kind: KeyItemType::WorkspaceKey,
                                workspace: entry.workspace,
                                resource: None,
                                key_id: Hash(key_id),
                                key: Zeroizing::new(key),
                            });
                        }
                    }
                }
                Some(resource) => {
                    let covered = self.subtree(entry.workspace, resource)?;
                    let mut statement = connection.prepare(
                        "SELECT key_id, key FROM resource_keys_v2
                         WHERE workspace = ?1 AND resource = ?2 AND poisoned = 0",
                    )?;
                    for res in covered {
                        let rows = statement.query_map(
                            params![entry.workspace.0.as_slice(), res.0.as_slice()],
                            |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?)),
                        )?;
                        for row in rows {
                            let (key_id, key) = row?;
                            if let (Ok(key_id), Ok(key)) = (
                                <[u8; 48]>::try_from(key_id.as_slice()),
                                <[u8; 32]>::try_from(key.as_slice()),
                            ) {
                                items.push(KeyItemV2 {
                                    kind: KeyItemType::ResourceKey,
                                    workspace: entry.workspace,
                                    resource: Some(res),
                                    key_id: Hash(key_id),
                                    key: Zeroizing::new(key),
                                });
                            }
                        }
                    }
                }
            }
        }
        Ok(items)
    }

    /// On a full device: delivers to each restricted device of the account
    /// the keys within its scope that it has not been sent yet, such as the
    /// keys of a new epoch after a replacement. Returns whether it queued a
    /// delivery.
    pub fn deliver_scoped_keys(&mut self, created: Timestamp) -> Result<bool, Error> {
        if !self.is_full_device()? || self.refuse_if_forked(None, None).is_err() {
            return Ok(false);
        }
        let (keys, certificate, account, log) = self.identity()?;
        let log = log.clone();
        let mut queued = false;
        let restricted: Vec<(DeviceCertificate, Hash)> = log
            .devices()
            .filter(|entry| entry.revoked_at.is_none())
            .filter(|entry| matches!(entry.certificate.kind, DeviceKind::Restricted(_)))
            .map(|entry| (entry.certificate.clone(), entry.certificate_hash))
            .collect();
        for (recipient, recipient_certificate) in restricted {
            let DeviceKind::Restricted(scope) = &recipient.kind else {
                continue;
            };
            let setting = delivered_setting(recipient.device, recipient_certificate);
            let mut delivered: BTreeSet<ItemName> = self
                .device_setting(&setting)?
                .map(|bytes| {
                    let (chunks, _) = bytes.as_chunks::<25>();
                    chunks
                        .iter()
                        .map(|chunk| {
                            let mut id = [0; 16];
                            id.copy_from_slice(&chunk[1..17]);
                            let mut version = [0; 8];
                            version.copy_from_slice(&chunk[17..25]);
                            (chunk[0], Id(id), u64::from_be_bytes(version))
                        })
                        .collect()
                })
                .unwrap_or_default();
            // Nothing of a forked workspace is delivered (forks.rs), nor of a
            // workspace where this account's role does not permit automation.
            let scope: Vec<ScopeEntry> = scope
                .iter()
                .filter(|entry| {
                    let workspace_forked = self
                        .is_forked(Scope::Workspace(entry.workspace))
                        .unwrap_or(true);
                    let has_automation = self.permissions(entry.workspace).is_some_and(|perms| {
                        perms.contains(refmd_protocol::authorization::Permission::Automation)
                    });
                    can_deliver_scoped_workspace(true, false, workspace_forked, has_automation)
                })
                .cloned()
                .collect();
            let items: Vec<KeyItem> = self
                .keys_in_scope(&scope)?
                .into_iter()
                .filter(|item| !delivered.contains(&item_name(item)))
                .collect();
            if !items.is_empty() {
                let context = ScopedKeysContext {
                    account,
                    device: recipient.device,
                    device_certificate: recipient_certificate,
                };
                for item in &items {
                    delivered.insert(item_name(item));
                }
                let delivery = deliver_scoped_keys(
                    context,
                    &ScopedKeys { items },
                    &recipient.encryption_key,
                    certificate,
                    log.sequence(),
                    &keys.signing,
                )?;
                let mut bytes = Vec::with_capacity(delivered.len() * 25);
                for (kind, id, version) in &delivered {
                    bytes.push(*kind);
                    bytes.extend_from_slice(&id.0);
                    bytes.extend_from_slice(&version.to_be_bytes());
                }
                self.store_mut()
                    .transaction(|transaction| -> Result<(), Error> {
                        outbox::queue(
                            transaction,
                            Scope::Account(account),
                            &Submission {
                                objects: vec![AnyObject::ScopedKeysDelivery(delivery).to_object()],
                            },
                            created,
                        )?;
                        Ok(())
                    })?;
                self.set_device_setting(&setting, Some(&bytes))?;
                // Records of the device's earlier certificates are no longer
                // used.
                self.store().connection().execute(
                    "DELETE FROM settings WHERE name LIKE ?1 || '%' AND name != ?2",
                    [delivered_prefix(recipient.device), setting.clone()],
                )?;
                queued = true;
            }

            // Also deliver v2 workspace/resource keys within scope.
            let setting_v2 = delivered_setting_v2(recipient.device, recipient_certificate);
            let mut delivered_v2: BTreeSet<ItemNameV2> = self
                .device_setting(&setting_v2)?
                .map(|bytes| {
                    let (chunks, _) = bytes.as_chunks::<82>();
                    chunks
                        .iter()
                        .map(|chunk| {
                            let mut ws = [0; 16];
                            ws.copy_from_slice(&chunk[1..17]);
                            let res = if chunk[17] == 1 {
                                let mut r = [0; 16];
                                r.copy_from_slice(&chunk[18..34]);
                                Some(Id(r))
                            } else {
                                None
                            };
                            let mut kid = [0; 48];
                            kid.copy_from_slice(&chunk[34..82]);
                            (chunk[0], Id(ws), res, Hash(kid))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let items_v2: Vec<KeyItemV2> = self
                .keys_in_scope_v2(&scope)?
                .into_iter()
                .filter(|item| !delivered_v2.contains(&item_name_v2(item)))
                .collect();
            if !items_v2.is_empty() {
                let context_v2 = ScopedKeysContextV2 {
                    account,
                    device: recipient.device,
                    device_certificate: recipient_certificate,
                };
                for item in &items_v2 {
                    delivered_v2.insert(item_name_v2(item));
                }
                let delivery_v2 = deliver_scoped_keys_v2(
                    context_v2,
                    &ScopedKeysV2 { items: items_v2 },
                    &recipient.encryption_key,
                    certificate,
                    log.sequence(),
                    &keys.signing,
                )?;
                let mut bytes = Vec::with_capacity(delivered_v2.len() * 82);
                for (kind, ws, res, kid) in &delivered_v2 {
                    bytes.push(*kind);
                    bytes.extend_from_slice(&ws.0);
                    match res {
                        Some(r) => {
                            bytes.push(1);
                            bytes.extend_from_slice(&r.0);
                        }
                        None => {
                            bytes.push(0);
                            bytes.extend_from_slice(&[0u8; 16]);
                        }
                    }
                    bytes.extend_from_slice(&kid.0);
                }
                self.store_mut()
                    .transaction(|transaction| -> Result<(), Error> {
                        outbox::queue(
                            transaction,
                            Scope::Account(account),
                            &Submission {
                                objects: vec![
                                    AnyObject::ScopedKeysDeliveryV2(delivery_v2).to_object(),
                                ],
                            },
                            created,
                        )?;
                        Ok(())
                    })?;
                self.set_device_setting(&setting_v2, Some(&bytes))?;
                self.store().connection().execute(
                    "DELETE FROM settings WHERE name LIKE ?1 || '%' AND name != ?2",
                    [delivered_prefix_v2(recipient.device), setting_v2.clone()],
                )?;
                queued = true;
            }
        }
        Ok(queued)
    }

    /// On a restricted device: takes the keys delivered to it that check
    /// against the workspaces' records, and reads what they open. Keys of
    /// workspaces this device has not loaded yet are taken later.
    pub fn receive_scoped_keys(&mut self, changes: &mut Changes) -> Result<bool, Error> {
        if !self.is_restricted_device()? {
            return Ok(false);
        }
        let account = self.account()?.ok_or(Error::NoAccount)?;
        let keys = self.device_keys_only()?;
        let certificate = Hash(
            *secrets::get_fixed::<48>(self.store().connection(), name::DEVICE_CERTIFICATE)?
                .ok_or(Error::NoAccount)?,
        );
        let expected = ScopedKeysContext {
            account,
            device: keys.device,
            device_certificate: certificate,
        };
        let expected_v2 = ScopedKeysContextV2 {
            account,
            device: keys.device,
            device_certificate: certificate,
        };
        let mut received_in: BTreeSet<Id> = BTreeSet::new();
        for stored in self.account_objects(account)? {
            match &stored.object {
                AnyObject::ScopedKeysDelivery(delivery) => {
                    if delivery.tbs.context != expected
                        || accept_scoped_keys_delivery(self.accounts_view(), delivery).is_err()
                    {
                        continue;
                    }
                    let Some(sender) = self.account_log(&account).and_then(|log| {
                        log.certificate_at(
                            &delivery.tbs.sender_certificate,
                            delivery.tbs.sender_account_sequence,
                        )
                        .cloned()
                    }) else {
                        continue;
                    };
                    let Ok(scoped) = open_scoped_keys(
                        delivery,
                        &expected,
                        &sender.signing_key,
                        &keys.encryption,
                    ) else {
                        continue;
                    };
                    for item in scoped.items {
                        if let Some(workspace) = self.store_scoped_key(&item)? {
                            received_in.insert(workspace);
                        }
                    }
                }
                AnyObject::ScopedKeysDeliveryV2(delivery) => {
                    if delivery.tbs.context != expected_v2 {
                        continue;
                    }
                    let Some(log) = self.account_log(&account) else {
                        continue;
                    };
                    if delivery.tbs.account_sequence > log.sequence() {
                        continue;
                    }
                    let Some(sender) = log
                        .certificate_at(
                            &delivery.tbs.sender_certificate,
                            delivery.tbs.account_sequence,
                        )
                        .filter(|cert| matches!(cert.kind, DeviceKind::Full))
                        .cloned()
                    else {
                        continue;
                    };
                    let Ok(scoped) = open_scoped_keys_v2(
                        delivery,
                        &expected_v2,
                        &sender.signing_key,
                        &keys.encryption,
                    ) else {
                        continue;
                    };
                    for item in scoped.items {
                        if let Some(workspace) = self.store_scoped_key_v2(&item)? {
                            received_in.insert(workspace);
                        }
                    }
                }
                _ => continue,
            }
        }
        for workspace in &received_in {
            changes.workspaces.insert(*workspace);
            self.recover_earlier_resource_keys(*workspace)?;
            self.reread_with_new_key(*workspace, changes)?;
        }
        Ok(!received_in.is_empty())
    }

    /// Stores a delivered key if it checks against its record and is new.
    /// Returns the workspace it belongs to.
    /// Recovers the earlier versions of the resource keys this device was
    /// given, from the chain in the accepted key batches of the workspace.
    fn recover_earlier_resource_keys(&self, workspace: Id) -> Result<(), Error> {
        let Some(view) = self.workspace(&workspace) else {
            return Ok(());
        };
        let mut batches = Vec::new();
        {
            let mut statement = self.store().connection().prepare(
                "SELECT object FROM objects WHERE scope_kind = 1 AND scope_id = ?1
                 AND object_type = ?2 AND status = 1 ORDER BY position",
            )?;
            let rows = statement.query_map(
                params![
                    workspace.0.to_vec(),
                    refmd_protocol::sync::ObjectType::ResourceKeys.value() as i64,
                ],
                |row| row.get::<_, Vec<u8>>(0),
            )?;
            for row in rows {
                if let Ok(object) =
                    refmd_protocol::wire::decode::<refmd_protocol::sync::Object>(&row?)
                    && let Ok(AnyObject::ResourceKeys(keys)) = object.parse()
                {
                    batches.push(keys);
                }
            }
        }
        crate::document::recover_earlier_versions(
            self.store().connection(),
            workspace,
            batches.iter().flat_map(|keys| keys.items.iter()),
            |resource, version| {
                view.frozen_legacy_v1()?
                    .resource_keys(&resource)?
                    .version(version)
                    .map(|version| version.key_check)
            },
        )?;
        Ok(())
    }

    fn store_scoped_key(&self, item: &KeyItem) -> Result<Option<Id>, Error> {
        let connection = self.store().connection();
        match item.kind {
            KeyItemType::WorkspaceKey => {
                let workspace = item.id;
                let Some(view) = self.workspace(&workspace) else {
                    return Ok(None);
                };
                let epoch = WorkspaceEpoch {
                    workspace,
                    epoch: item.version,
                };
                let Some(legacy) = view.frozen_legacy_v1() else {
                    return Ok(None);
                };
                if legacy.log().current().epoch_key_check(item.version)
                    != Some(&workspace_key_check(&epoch, &item.key))
                {
                    return Ok(None);
                }
                let inserted = connection.execute(
                    "INSERT OR IGNORE INTO workspace_keys (workspace, epoch, key) VALUES (?1, ?2, ?3)",
                    params![workspace.0.to_vec(), item.version as i64, item.key.to_vec()],
                )?;
                Ok((inserted > 0).then_some(workspace))
            }
            KeyItemType::ResourceKey => {
                let resource = item.id;
                for workspace in self.workspace_ids() {
                    let Some(check) = self
                        .workspace(&workspace)
                        .and_then(|view| view.frozen_legacy_v1())
                        .and_then(|legacy| legacy.resource_keys(&resource))
                        .and_then(|versions| versions.version(item.version))
                        .map(|version| version.key_check)
                    else {
                        continue;
                    };
                    let version = ResourceVersion {
                        workspace,
                        resource,
                        version: item.version,
                    };
                    if check != resource_key_check(&version, &item.key) {
                        return Ok(None);
                    }
                    if crate::document::resource_key(connection, workspace, resource, item.version)?
                        .as_ref()
                        == Some(&*item.key)
                    {
                        return Ok(None);
                    }
                    crate::document::store_resource_key(
                        connection,
                        workspace,
                        resource,
                        item.version,
                        &item.key,
                    )?;
                    return Ok(Some(workspace));
                }
                Ok(None)
            }
        }
    }

    fn store_scoped_key_v2(&self, item: &KeyItemV2) -> Result<Option<Id>, Error> {
        let workspace = item.workspace;
        let Some(view) = self.workspace(&workspace) else {
            return Ok(None);
        };
        if !view.is_v2() {
            return Ok(None);
        }
        let connection = self.store().connection();
        match item.kind {
            KeyItemType::WorkspaceKey => {
                if item.resource.is_some() {
                    return Ok(None);
                }
                let Some(wk) = view.current_state().workspace_keys.get(&item.key_id) else {
                    return Ok(None);
                };
                if !can_use_workspace_key_v2(false, wk.is_legacy_v1) {
                    return Ok(None);
                }
                let Some(node) = view.dag().node(&wk.entry_hash) else {
                    return Ok(None);
                };
                let id_ctx = WorkspaceKeyIdContext {
                    workspace,
                    auth_parents: node.auth_parents.clone(),
                    key_parents: wk.key_parents.clone(),
                    author_certificate: node.author_certificate,
                };
                if workspace_key_id(&id_ctx, &item.key) != item.key_id {
                    return Ok(None);
                }
                let inserted = connection.execute(
                    "INSERT OR IGNORE INTO workspace_keys_v2 (workspace, key_id, key, poisoned)
                     VALUES (?1, ?2, ?3, 0)",
                    params![
                        workspace.0.as_slice(),
                        item.key_id.0.as_slice(),
                        item.key.as_slice()
                    ],
                )?;
                Ok((inserted > 0).then_some(workspace))
            }
            KeyItemType::ResourceKey => {
                let Some(resource) = item.resource else {
                    return Ok(None);
                };
                let Some(node) = view
                    .resource_keys_v2(&resource)
                    .and_then(|dag| dag.node(&item.key_id))
                else {
                    return Ok(None);
                };
                if node.is_legacy_v1 {
                    return Ok(None);
                }
                let id_ctx = ResourceKeyIdContext {
                    workspace,
                    resource,
                    workspace_key_id: node.workspace_key_id,
                    key_parents: node.key_parents.clone(),
                    author_certificate: node.author_certificate,
                };
                if resource_key_id(&id_ctx, &item.key) != item.key_id {
                    return Ok(None);
                }
                if crate::federation::load_resource_key_v2_in(
                    connection,
                    workspace,
                    resource,
                    item.key_id,
                )?
                .is_some()
                {
                    return Ok(None);
                }
                crate::federation::store_resource_key_v2_in(
                    connection,
                    workspace,
                    resource,
                    item.key_id,
                    &item.key,
                )?;
                Ok(Some(workspace))
            }
        }
    }
}

#[cfg(test)]
#[path = "restricted_tests.rs"]
mod tests;
