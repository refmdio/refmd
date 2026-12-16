//! Reading, decrypting, and formatting workspace audit logs (v1 and v2).

use super::*;

impl Engine {
    /// The audit log of a workspace, newest first, for a device that can
    /// view it.
    pub fn audit_log(&self, workspace: Id) -> Result<AuditLog, Error> {
        if !self.can_view_audit(workspace) {
            return Err(Error::Refused("permission"));
        }
        self.remember_titles(workspace)?;
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let connection = self.store().connection();
        let mut log = AuditLog::default();

        // Changes the server verified, from the authorization log.
        for object in workspace_objects(connection, workspace, AUTHORIZATION_ENTRY)? {
            let Ok(AnyObject::AuthorizationEntry(entry)) = object.parse() else {
                continue;
            };
            let content = &entry.tbs;
            let (action, resource) = match &content.operation {
                Operation::CreateWorkspace(_) => (AuditAction::CreatedWorkspace, None),
                Operation::AddMember(add) => (
                    AuditAction::AddedMember {
                        account: add.account,
                        role: add.role,
                    },
                    None,
                ),
                Operation::ChangeMemberRole(change) => (
                    AuditAction::ChangedMemberRole {
                        account: change.account,
                        role: change.role,
                    },
                    None,
                ),
                Operation::RemoveMember(remove) => (
                    AuditAction::RemovedMember {
                        account: remove.account,
                    },
                    None,
                ),
                Operation::DefineRole(role) => (AuditAction::DefinedRole { role: role.role }, None),
                Operation::ChangeRole(role) => (AuditAction::ChangedRole { role: role.role }, None),
                Operation::DeleteRole(role) => (AuditAction::DeletedRole { role: role.role }, None),
                Operation::CreateShareLink(link) => (
                    AuditAction::CreatedShareLink { link: link.link },
                    Some(link.resource),
                ),
                Operation::ChangeShareLink(link) => {
                    (AuditAction::ChangedShareLink { link: link.link }, None)
                }
                Operation::RevokeShareLink(link) => {
                    (AuditAction::RevokedShareLink { link: link.link }, None)
                }
                Operation::ReplaceWorkspaceKey(replace) => (
                    AuditAction::ReplacedKeys {
                        reason: replace.reason,
                    },
                    None,
                ),
                Operation::SetAuditKey(set) => (
                    AuditAction::RecordedAuditKey {
                        generation: set.generation,
                    },
                    None,
                ),
                Operation::ChangeSettings(_) => (AuditAction::ChangedSettings, None),
                Operation::DeleteWorkspace => (AuditAction::DeletedWorkspace, None),
            };
            log.items.push(AuditItem {
                at: content.created,
                actor: AuditActor::Account(content.author_account),
                action,
                resource,
                title: None,
                verified: true,
                permitted: true,
            });
        }
        let mut v2_audit_gen: u32 = 0;
        for object in workspace_objects(connection, workspace, AUTHORIZATION_ENTRY_V2)? {
            let Ok(AnyObject::AuthorizationEntryV2(entry)) = object.parse() else {
                continue;
            };
            let content = &entry.tbs;
            let (action, resource) = match &content.operation {
                OperationV2::CreateWorkspace(_) => (AuditAction::CreatedWorkspace, None),
                OperationV2::AddMember(add) => (
                    AuditAction::AddedMember {
                        account: add.account,
                        role: add.role,
                    },
                    None,
                ),
                OperationV2::AcceptInvite(accept) => (
                    AuditAction::AddedMember {
                        account: accept.acceptance.tbs.invitee_account,
                        role: accept.invite.tbs.role,
                    },
                    None,
                ),
                OperationV2::ChangeMemberRole(change) => (
                    AuditAction::ChangedMemberRole {
                        account: change.account,
                        role: change.role,
                    },
                    None,
                ),
                OperationV2::RemoveMember(remove) => (
                    AuditAction::RemovedMember {
                        account: remove.account,
                    },
                    None,
                ),
                OperationV2::DefineRole(role) => {
                    (AuditAction::DefinedRole { role: role.role }, None)
                }
                OperationV2::ChangeRole(role) => {
                    (AuditAction::ChangedRole { role: role.role }, None)
                }
                OperationV2::DeleteRole(role) => {
                    (AuditAction::DeletedRole { role: role.role }, None)
                }
                OperationV2::CreateShareLink(link) => (
                    AuditAction::CreatedShareLink { link: link.link },
                    Some(link.resource),
                ),
                OperationV2::ChangeShareLink(link) => {
                    (AuditAction::ChangedShareLink { link: link.link }, None)
                }
                OperationV2::RevokeShareLink(link) => {
                    (AuditAction::RevokedShareLink { link: link.link }, None)
                }
                OperationV2::ReplaceWorkspaceKey(replace) => {
                    let reason = match replace.reason {
                        KeyReplacementReasonV2::MemberRemoved => {
                            KeyReplacementReason::MemberRemoved
                        }
                        KeyReplacementReasonV2::DeviceRevoked => {
                            KeyReplacementReason::DeviceRevoked
                        }
                        KeyReplacementReasonV2::Manual => KeyReplacementReason::Manual,
                        KeyReplacementReasonV2::ProtocolUpgrade => KeyReplacementReason::Manual,
                    };
                    (AuditAction::ReplacedKeys { reason }, None)
                }
                OperationV2::SetAuditKey(_) => {
                    let generation = v2_audit_gen;
                    v2_audit_gen = v2_audit_gen.saturating_add(1);
                    (AuditAction::RecordedAuditKey { generation }, None)
                }
                OperationV2::ChangeSettings(_) => (AuditAction::ChangedSettings, None),
                OperationV2::DeleteWorkspace => (AuditAction::DeletedWorkspace, None),
            };
            log.items.push(AuditItem {
                at: content.created,
                actor: AuditActor::Account(content.author_account),
                action,
                resource,
                title: None,
                verified: true,
                permitted: true,
            });
        }

        // Devices and identity keys of the members, from their account logs.
        let members: BTreeSet<Id> = view.current_state().members.keys().copied().collect();
        for account in members {
            let mut statement = connection.prepare(
                "SELECT record FROM account_records WHERE account = ?1 ORDER BY sequence",
            )?;
            let records = statement
                .query_map([account.0.to_vec()], |row| row.get::<_, Vec<u8>>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            let mut first_device = true;
            let mut first_authority = true;
            for bytes in records {
                let Ok(record) = decode::<AccountRecord>(&bytes) else {
                    continue;
                };
                let action = match &record.tbs.body {
                    // The records that create the account are not changes.
                    AccountRecordBody::DeviceCertificate(_) if first_device => {
                        first_device = false;
                        continue;
                    }
                    AccountRecordBody::Authority(_) if first_authority => {
                        first_authority = false;
                        continue;
                    }
                    AccountRecordBody::DeviceCertificate(_) => AuditAction::AddedDevice,
                    AccountRecordBody::DeviceRevocation(_) => AuditAction::RemovedDevice,
                    AccountRecordBody::Authority(_) => AuditAction::ReplacedIdentityKey,
                    _ => continue,
                };
                log.items.push(AuditItem {
                    at: record.tbs.created,
                    actor: AuditActor::Account(account),
                    action,
                    resource: None,
                    title: None,
                    verified: true,
                    permitted: true,
                });
            }
        }

        // Operations on resources, reported by clients.
        if let Some(legacy) = view.frozen_legacy_v1() {
            let context = Context::new(legacy.log(), legacy.directory());
            let mut pairs: BTreeMap<u32, Option<kem::DecapsulationKey>> = BTreeMap::new();
            for object in workspace_objects(connection, workspace, AUDIT_ENTRY)? {
                let Ok(AnyObject::AuditEntry(entry)) = object.parse() else {
                    continue;
                };
                let generation = entry.tbs.context.audit_generation;
                let pair = pairs.entry(generation).or_insert_with(|| {
                    self.legacy_audit_key_pair(workspace, generation)
                        .ok()
                        .flatten()
                });
                let Some(pair) = pair else {
                    log.unreadable += 1;
                    continue;
                };
                let Some(item) = open_legacy_entry(&context, &entry, pair) else {
                    log.unreadable += 1;
                    continue;
                };
                log.items.push(item);
            }
        }
        {
            let mut pairs_v2: BTreeMap<Hash, Option<kem::DecapsulationKey>> = BTreeMap::new();
            for object in workspace_objects(connection, workspace, AUDIT_ENTRY_V2)? {
                let Ok(AnyObject::AuditEntryV2(entry)) = object.parse() else {
                    continue;
                };
                let key_id = entry.tbs.context.audit_key_id;
                let pair = pairs_v2
                    .entry(key_id)
                    .or_insert_with(|| self.audit_key_pair(workspace, key_id).ok().flatten());
                let Some(pair) = pair else {
                    log.unreadable += 1;
                    continue;
                };
                let Some(item) = open_entry(view, &entry, pair) else {
                    log.unreadable += 1;
                    continue;
                };
                log.items.push(item);
            }
        }

        let titles = self.known_titles(workspace)?;
        for item in &mut log.items {
            item.title = item
                .resource
                .and_then(|resource| titles.get(&resource).cloned());
        }
        log.items.sort_by_key(|item| std::cmp::Reverse(item.at));
        Ok(log)
    }
}

impl Engine {
    /// The audit log of a workspace as the clients show it, with the names
    /// this device knows for accounts and roles.
    pub fn audit_rows(&self, workspace: Id) -> Result<refmd_model::AuditLog, Error> {
        use refmd_model::{AuditKind, AuditRow, encode_id};
        if !self.can_view_audit(workspace) {
            return Ok(refmd_model::AuditLog::default());
        }
        let log = self.audit_log(workspace)?;
        let roles: BTreeMap<Id, String> = self
            .roles(workspace)?
            .into_iter()
            .map(|(role, name, _)| (role, name))
            .chain([(Id::OWNER_ROLE, "Owner".to_owned())])
            .collect();
        let name = |account: Id| self.person_name(account);
        let rows = log
            .items
            .into_iter()
            .map(|item| {
                let (action, subject, role) = match item.action {
                    AuditAction::Resource(operation) => (
                        match operation {
                            AuditOperation::Create => AuditKind::Created,
                            AuditOperation::Move => AuditKind::Moved,
                            AuditOperation::Rename => AuditKind::Renamed,
                            AuditOperation::Trash => AuditKind::Trashed,
                            AuditOperation::Restore => AuditKind::Restored,
                            AuditOperation::Purge => AuditKind::Purged,
                            AuditOperation::Publish => AuditKind::Published,
                            AuditOperation::Withdraw => AuditKind::Withdrew,
                            AuditOperation::RestoreVersion => AuditKind::RestoredVersion,
                        },
                        None,
                        None,
                    ),
                    AuditAction::CreatedWorkspace => (AuditKind::CreatedWorkspace, None, None),
                    AuditAction::AddedMember { account, role } => {
                        (AuditKind::AddedMember, Some(account), Some(role))
                    }
                    AuditAction::ChangedMemberRole { account, role } => {
                        (AuditKind::ChangedMemberRole, Some(account), Some(role))
                    }
                    AuditAction::RemovedMember { account } => {
                        (AuditKind::RemovedMember, Some(account), None)
                    }
                    AuditAction::DefinedRole { role } => (AuditKind::DefinedRole, None, Some(role)),
                    AuditAction::ChangedRole { role } => (AuditKind::ChangedRole, None, Some(role)),
                    AuditAction::DeletedRole { role } => (AuditKind::DeletedRole, None, Some(role)),
                    AuditAction::CreatedShareLink { .. } => {
                        (AuditKind::CreatedShareLink, None, None)
                    }
                    AuditAction::ChangedShareLink { .. } => {
                        (AuditKind::ChangedShareLink, None, None)
                    }
                    AuditAction::RevokedShareLink { .. } => {
                        (AuditKind::RevokedShareLink, None, None)
                    }
                    AuditAction::ReplacedKeys { .. } => (AuditKind::ReplacedKeys, None, None),
                    AuditAction::RecordedAuditKey { .. } => {
                        (AuditKind::RecordedAuditKey, None, None)
                    }
                    AuditAction::ChangedSettings => (AuditKind::ChangedSettings, None, None),
                    AuditAction::DeletedWorkspace => (AuditKind::DeletedWorkspace, None, None),
                    AuditAction::AddedDevice => (AuditKind::AddedDevice, None, None),
                    AuditAction::RemovedDevice => (AuditKind::RemovedDevice, None, None),
                    AuditAction::ReplacedIdentityKey => {
                        (AuditKind::ReplacedIdentityKey, None, None)
                    }
                };
                let actor = match item.actor {
                    AuditActor::Account(account) => Some(account),
                    AuditActor::Guest { .. } => None,
                };
                AuditRow {
                    at: item.at,
                    action,
                    actor: actor.map(|account| encode_id(&account.0)),
                    actor_name: actor.and_then(name),
                    subject: subject.map(|account| encode_id(&account.0)),
                    subject_name: subject.and_then(name),
                    role_name: role.and_then(|role| roles.get(&role).cloned()),
                    resource: item.resource.map(|resource| encode_id(&resource.0)),
                    title: item.title,
                    verified: item.verified,
                    permitted: item.permitted,
                }
            })
            .collect();
        Ok(refmd_model::AuditLog {
            permitted: true,
            rows,
            unreadable: log.unreadable as u32,
        })
    }
}

/// Opens an audit entry and checks its operation against the signer's
/// permissions in the state it refers to.
fn open_legacy_entry(
    context: &Context<'_, refmd_protocol::acceptance::Verified>,
    entry: &AuditEntry,
    pair: &kem::DecapsulationKey,
) -> Option<AuditItem> {
    let signer = context.accept_audit_entry(entry).ok()?;
    let record = open_audit_entry(entry, signer.signing_key, pair).ok()?;
    let permitted = signer
        .permissions(signer.state, Some(record.resource))
        .contains(record.operation.permission());
    let actor = match signer.principal {
        Principal::Account(account) => AuditActor::Account(account),
        Principal::Guest { link, .. } => AuditActor::Guest { link },
    };
    Some(AuditItem {
        at: record.time,
        actor,
        action: AuditAction::Resource(record.operation),
        resource: Some(record.resource),
        title: None,
        verified: false,
        permitted,
    })
}

fn open_entry(
    view: &FederatedWorkspaceView,
    entry: &AuditEntryV2,
    pair: &kem::DecapsulationKey,
) -> Option<AuditItem> {
    let signer = &entry.tbs.context.signer;
    let (signing_key, account) = view.signer_principal_v2(signer)?;
    let record = open_audit_entry_v2(entry, &signing_key, pair).ok()?;
    let (actor, permitted) = match account {
        Some(acct) => {
            let kind = view
                .directory()
                .accounts
                .get(&acct)?
                .certificate_at(&signer.certificate, signer.account_sequence)?
                .kind
                .clone();
            let historical = view
                .dag()
                .clone()
                .resolve(&signer.authorization, &view.directory().accounts)
                .ok()?;
            let perms = historical.effective_permissions_for(&acct, &kind, Some(record.resource));
            (
                AuditActor::Account(acct),
                perms.is_some_and(|p| p.contains(record.operation.permission())),
            )
        }
        None => {
            let guest = view.directory().guests.get(&signer.certificate)?;
            (
                AuditActor::Guest {
                    link: guest.tbs.link,
                },
                false,
            )
        }
    };
    Some(AuditItem {
        at: record.time,
        actor,
        action: AuditAction::Resource(record.operation),
        resource: Some(record.resource),
        title: None,
        verified: false,
        permitted,
    })
}
