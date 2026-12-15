//! Changes to a workspace's members and keys, which are authorization log
//! entries (key hierarchy, sections 4 and 5.4), and their reconstruction when
//! another entry takes their place in the log.
//!
//! The server accepts an entry only if it follows the current last entry
//! (sync, section 6). Each change is queued with its *intent*, the operation
//! the user asked for, so that after a `conflict` the engine catches up and
//! builds the change again on the new last entry, checking again that it is
//! still permitted, instead of dropping it.

mod intent;
mod key_rotation;
mod roles;

pub use intent::{Intent, MemberSummary, Rebuilt};

use std::collections::BTreeSet;

use refmd_protocol::account::AccountLog;
use refmd_protocol::authorization::{
    AddMember, AuthorizationEntry, AuthorizationEntryContent, ChangeMemberRole, DeleteRole,
    KeyReplacementReason, Operation, Permissions, RemoveMember, ReplaceWorkspaceKey,
    authorization_entry_hash,
};
use refmd_protocol::keys::{
    WorkspaceEpoch, WorkspaceKeyContext, chain_workspace_key, deliver_workspace_key, random_key,
    workspace_key_check,
};
use refmd_protocol::sync::{AnyObject, Submission};
use refmd_protocol::wire::label::signature as label;
use refmd_protocol::wire::ops::signed;
use refmd_protocol::wire::{AuthorizationRef, Id, Signer, Timestamp};
use rusqlite::params;
use zeroize::Zeroizing;

use crate::{Engine, Error, Scope, document, outbox};

fn member_email_setting(account: Id) -> String {
    let hex: String = account.0.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("member-email.{hex}")
}

/// A resource key version held on this device: resource, version, key.
pub(crate) type KeyedVersion = (Id, u64, Zeroizing<[u8; 32]>);

/// A built change: the submission and the resource keys it creates.
struct Built {
    submission: Submission,
    keys: Vec<KeyedVersion>,
}

impl Engine {
    /// The members of a workspace, owners first, then by role name.
    pub fn members(&self, workspace: Id) -> Result<Vec<MemberSummary>, Error> {
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let own = self.account()?;
        let names: std::collections::BTreeMap<Id, String> = self
            .roles(workspace)?
            .into_iter()
            .map(|(id, name, _)| (id, name))
            .collect();
        let mut members: Vec<MemberSummary> = view
            .current_state()
            .members
            .iter()
            .map(|(account, member)| {
                let owner = member.role == Id::OWNER_ROLE;
                MemberSummary {
                    account: *account,
                    role: member.role,
                    role_name: if owner {
                        "Owner".to_owned()
                    } else {
                        names.get(&member.role).cloned().unwrap_or_default()
                    },
                    owner,
                    you: Some(*account) == own,
                }
            })
            .collect();
        members.sort_by(|a, b| {
            b.owner
                .cmp(&a.owner)
                .then(a.role_name.cmp(&b.role_name))
                .then(a.account.cmp(&b.account))
        });
        Ok(members)
    }

    /// Whether this device's account holds the Owner role in `workspace`.
    pub fn is_owner(&self, workspace: Id) -> bool {
        let Ok(Some(account)) = self.account() else {
            return false;
        };
        self.workspace(&workspace).is_some_and(|view| {
            view.current_state()
                .members
                .get(&account)
                .is_some_and(|member| member.role == Id::OWNER_ROLE)
        })
    }

    /// Whether this device may permanently delete `workspace` or assign/transfer
    /// the Owner role: its account is an owner and this device is a full device.
    pub fn can_delete_workspace(&self, workspace: Id) -> bool {
        self.is_owner(workspace) && self.is_full_device().unwrap_or(false)
    }

    /// How many accounts currently hold the Owner role in `workspace`.
    pub fn owner_count(&self, workspace: Id) -> usize {
        self.workspace(&workspace).map_or(0, |view| {
            view.current_state()
                .members
                .values()
                .filter(|member| member.role == Id::OWNER_ROLE)
                .count()
        })
    }

    /// Whether this device's account is the sole owner of `workspace`.
    pub fn is_last_owner(&self, workspace: Id) -> bool {
        self.is_owner(workspace) && self.owner_count(workspace) == 1
    }

    /// Queues permanent deletion of `workspace` (owner on a full device only).
    pub fn delete_workspace(&mut self, workspace: Id, created: Timestamp) -> Result<(), Error> {
        self.change_members(workspace, Intent::DeleteWorkspace, created)
    }

    /// Promotes another member to the Owner role (making them a co-owner).
    pub fn promote_to_owner(
        &mut self,
        workspace: Id,
        account: Id,
        created: Timestamp,
    ) -> Result<(), Error> {
        self.change_members(
            workspace,
            Intent::ChangeMemberRole {
                account,
                role: Id::OWNER_ROLE,
            },
            created,
        )
    }

    /// Atomically promotes `account` to Owner and demotes this account to
    /// `demote_to`.
    pub fn transfer_ownership(
        &mut self,
        workspace: Id,
        account: Id,
        demote_to: Id,
        created: Timestamp,
    ) -> Result<(), Error> {
        self.change_members(
            workspace,
            Intent::TransferOwnership { account, demote_to },
            created,
        )
    }

    /// The permissions of this device's account in a workspace.
    pub fn permissions(&self, workspace: Id) -> Option<Permissions> {
        let account = self.account().ok()??;
        let permissions = self
            .workspace(&workspace)?
            .current_state()
            .effective_permissions(&account, &refmd_protocol::account::DeviceKind::Full)?;
        // A restricted device holds only what its certificate grants in the
        // whole workspace.
        match self.device_scope() {
            Some(scope) => scope
                .iter()
                .find(|entry| entry.workspace == workspace && entry.resource.is_none())
                .and_then(|entry| {
                    Permissions::from_bits(permissions.bits() & entry.permissions.bits()).ok()
                }),
            None => Some(permissions),
        }
    }

    /// Queues the key replacement that a member's departure left pending, if
    /// this device is a full device of a remaining member and has not queued
    /// one already. Returns whether it queued one.
    pub fn replace_pending_keys(
        &mut self,
        workspace: Id,
        created: Timestamp,
    ) -> Result<bool, Error> {
        let reason = match self.workspace(&workspace) {
            Some(view) if view.current_state().needs_key_replacement => {
                if view.is_v2() {
                    match self.pending_key_replacement_reason_v2(view) {
                        refmd_protocol::federation::KeyReplacementReasonV2::MemberRemoved => {
                            KeyReplacementReason::MemberRemoved
                        }
                        refmd_protocol::federation::KeyReplacementReasonV2::DeviceRevoked => {
                            KeyReplacementReason::DeviceRevoked
                        }
                        _ => {
                            if !self.permissions(workspace).is_some_and(|p| {
                                p.contains(refmd_protocol::authorization::Permission::ManageMembers)
                            }) {
                                return Ok(false);
                            }
                            KeyReplacementReason::Manual
                        }
                    }
                } else {
                    KeyReplacementReason::MemberRemoved
                }
            }
            _ => return Ok(false),
        };
        if !self.is_full_device()? || self.permissions(workspace).is_none() {
            return Ok(false);
        }
        let queued = outbox::pending(self.store().connection(), Scope::Workspace(workspace))?
            .iter()
            .any(|item| {
                item.intent.is_some()
                    || item.submission.objects.iter().any(|o| {
                        matches!(
                            o.parse(),
                            Ok(AnyObject::AuthorizationEntryV2(e))
                                if matches!(
                                    e.tbs.operation,
                                    refmd_protocol::federation::OperationV2::ReplaceWorkspaceKey(_)
                                )
                        )
                    })
            });
        if queued {
            return Ok(false);
        }
        self.change_members(workspace, Intent::ReplaceKeys { reason }, created)?;
        Ok(true)
    }

    /// Remembers the email address of an account, as this device invites or
    /// adds it: the entry that adds the account attests it, and a later
    /// account of the same address is recognized (threat model, C3).
    pub fn remember_member_email(&self, account: Id, email: &str) -> Result<(), Error> {
        self.store().connection().execute(
            "INSERT INTO settings (name, value) VALUES (?1, ?2)
             ON CONFLICT (name) DO UPDATE SET value = excluded.value",
            params![member_email_setting(account), email.trim().as_bytes()],
        )?;
        Ok(())
    }

    /// Adds an account to a workspace by the address it was found or
    /// invited with, which the entry attests (key hierarchy, section 6.9).
    pub fn add_member_by_address(
        &mut self,
        workspace: Id,
        account: Id,
        address: &str,
        role: Id,
        created: Timestamp,
    ) -> Result<(), Error> {
        self.remember_member_email(account, address)?;
        self.change_members(workspace, Intent::AddMember { account, role }, created)
    }

    /// The address of a member, as the entry that added it to a workspace
    /// attests it.
    pub fn member_email(&self, account: Id) -> Option<String> {
        self.attested_address(account)
            .map(|attested| attested.address)
    }

    /// The address this device added or invited an account with.
    pub fn remembered_email(&self, account: Id) -> Option<String> {
        self.store()
            .connection()
            .query_row(
                "SELECT value FROM settings WHERE name = ?1",
                [member_email_setting(account)],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .ok()
            .and_then(|value| String::from_utf8(value).ok())
    }

    /// The account this device remembers for an email address, other than
    /// `except`: after an account reset, the address's previous account
    /// (threat model, C3).
    pub fn other_account_for_email(&self, email: &str, except: Id) -> Option<Id> {
        let email = email.trim().to_lowercase();
        let mut statement = self
            .store()
            .connection()
            .prepare("SELECT name, value FROM settings WHERE name LIKE 'member-email.%'")
            .ok()?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
            })
            .ok()?;
        rows.flatten()
            .filter(|(_, value)| String::from_utf8_lossy(value).trim().to_lowercase() == email)
            .filter_map(|(name, _)| {
                let hex = name.strip_prefix("member-email.")?;
                let bytes: Vec<u8> = (0..hex.len())
                    .step_by(2)
                    .map(|index| u8::from_str_radix(hex.get(index..index + 2)?, 16).ok())
                    .collect::<Option<_>>()?;
                Some(Id(bytes.try_into().ok()?))
            })
            .find(|account| *account != except)
    }

    /// Adds the account of `member_log`, a verified account log, to a
    /// workspace with `role`, and delivers the current workspace key to it,
    /// in one submission.
    #[cfg(any(test, feature = "test-support"))]
    pub fn add_member(
        &mut self,
        workspace: Id,
        member_log: &AccountLog,
        role: Id,
        created: Timestamp,
    ) -> Result<(), Error> {
        if self.account_log(&member_log.account()).is_none() {
            return Err(Error::NoAccount);
        }
        self.change_members(
            workspace,
            Intent::AddMember {
                account: member_log.account(),
                role,
            },
            created,
        )
    }

    /// Queues a change of the authorization log, after checking that the
    /// latest verified state permits it.
    pub fn change_members(
        &mut self,
        workspace: Id,
        intent: Intent,
        created: Timestamp,
    ) -> Result<(), Error> {
        if self.workspace(&workspace).is_some_and(|v| v.is_v2()) {
            return self.change_members_v2(workspace, intent, created);
        }
        let built = self.build_intent(workspace, intent, created)?;
        let encoded = intent.to_bytes();
        // The added member is told once the addition is stored, since a
        // notification goes only to members.
        if let Intent::AddMember { account, .. } = intent {
            self.remember_share(workspace, account)?;
        }
        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
                outbox::queue_with_intent(
                    transaction,
                    Scope::Workspace(workspace),
                    &built.submission,
                    Some(&encoded),
                    created,
                )?;
                for (resource, version, key) in &built.keys {
                    document::store_resource_key(transaction, workspace, *resource, *version, key)?;
                }
                Ok(())
            })
    }

    /// Builds the queued changes of a workspace again whose place in the log
    /// another entry has taken, now that the engine has caught up with it.
    pub fn rebuild_stale(
        &mut self,
        workspace: Id,
        created: Timestamp,
    ) -> Result<Vec<Rebuilt>, Error> {
        let Some(view) = self.workspace(&workspace) else {
            return Ok(Vec::new());
        };
        if view.is_v2() {
            // In v2 DAG mode, concurrent entries merge via state resolution
            // without linear sequence conflicts. Drop any superseded
            // ProtocolUpgrade queued before another device upgraded first.
            let mut results = Vec::new();
            for item in outbox::pending(self.store().connection(), Scope::Workspace(workspace))? {
                let is_protocol_upgrade = item.intent.is_none()
                    && item.submission.objects.first().is_some_and(|object| {
                        matches!(
                            object.parse(),
                            Ok(AnyObject::AuthorizationEntryV2(entry))
                                if matches!(
                                    entry.tbs.operation,
                                    refmd_protocol::federation::OperationV2::ReplaceWorkspaceKey(
                                        ref replace
                                    ) if replace.reason
                                        == refmd_protocol::federation::KeyReplacementReasonV2::ProtocolUpgrade
                                )
                        )
                    });
                if is_protocol_upgrade {
                    outbox::remove(self.store().connection(), item.id)?;
                    results.push(Rebuilt::AlreadyStored);
                }
            }
            return Ok(results);
        }
        let Some(legacy) = view.frozen_legacy_v1() else {
            return Ok(Vec::new());
        };
        let head = legacy.log().current().sequence();
        let queued = outbox::pending(self.store().connection(), Scope::Workspace(workspace))?;
        let mut results = Vec::new();
        for item in queued {
            let Some(intent) = item.intent.as_deref().and_then(Intent::from_bytes) else {
                continue;
            };
            let Some(Ok(AnyObject::AuthorizationEntry(entry))) =
                item.submission.objects.first().map(|object| object.parse())
            else {
                continue;
            };
            if entry.tbs.sequence > head {
                continue;
            }
            let reference = AuthorizationRef {
                sequence: entry.tbs.sequence,
                entry: authorization_entry_hash(&entry),
            };
            let stored = self
                .workspace(&workspace)
                .and_then(|view| view.frozen_legacy_v1())
                .is_some_and(|legacy| legacy.log().state(&reference).is_ok());
            if stored {
                outbox::remove(self.store().connection(), item.id)?;
                results.push(Rebuilt::AlreadyStored);
                continue;
            }
            let replaced = matches!(
                intent,
                Intent::ReplaceKeys {
                    reason: KeyReplacementReason::MemberRemoved
                }
            ) && self
                .workspace(&workspace)
                .is_some_and(|view| !view.current_state().needs_key_replacement);
            if replaced {
                outbox::remove(self.store().connection(), item.id)?;
                results.push(Rebuilt::NoLongerNeeded);
                continue;
            }
            match self.build_intent(workspace, intent, created) {
                Ok(built) => {
                    self.store_mut()
                        .transaction(|transaction| -> Result<(), Error> {
                            outbox::replace(transaction, item.id, &built.submission)?;
                            for (resource, version, key) in &built.keys {
                                document::store_resource_key(
                                    transaction,
                                    workspace,
                                    *resource,
                                    *version,
                                    key,
                                )?;
                            }
                            Ok(())
                        })?;
                    results.push(Rebuilt::Rebuilt);
                }
                Err(error) => {
                    outbox::remove(self.store().connection(), item.id)?;
                    results.push(Rebuilt::Dropped(error.to_string()));
                }
            }
            // Later changes follow this one; they are built again after it
            // is stored.
            break;
        }
        Ok(results)
    }

    /// Builds the entries of an intent on the latest verified state, with the
    /// key deliveries and resource keys they need, and checks the result
    /// against that state.
    fn build_intent(
        &self,
        workspace: Id,
        intent: Intent,
        created: Timestamp,
    ) -> Result<Built, Error> {
        // While the server may be showing this device a history others do
        // not see, it delivers no keys and adds no members (forks.rs).
        let added = match intent {
            Intent::AddMember { account, .. } => Some(account),
            _ => None,
        };
        self.refuse_if_forked(Some(workspace), added)?;
        let (device, certificate, account, log) = self.identity()?;
        let account_sequence = log.sequence();
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let legacy = view
            .legacy_v1_active()
            .ok_or(Error::Refused("legacy v1 only"))?;
        let state = legacy.log().current();
        let member_log = |member: &Id| -> Result<AccountLog, Error> {
            view.directory()
                .accounts
                .get(member)
                .or_else(|| self.account_log(member))
                .cloned()
                .ok_or(Error::NoAccount)
        };

        let mut members: BTreeSet<Id> = state.members().keys().copied().collect();
        // Nor to members whose account log may be forked.
        for member in &members {
            self.refuse_if_forked(None, Some(*member))?;
        }
        let mut operations = Vec::new();
        let mut replace = state
            .needs_key_replacement()
            .then_some(KeyReplacementReason::MemberRemoved);
        let mut added = None;
        match intent {
            Intent::AddMember { account, role } => {
                let log = member_log(&account)?;
                // The entry attests the address this device added the
                // member with (key hierarchy, section 6.9).
                let address = self
                    .remembered_email(account)
                    .map(|email| {
                        self.seal_member_metadata(
                            workspace,
                            account,
                            refmd_protocol::wire::label::aead::MEMBER_ADDRESS,
                            &email,
                        )
                    })
                    .transpose()?;
                operations.push(Operation::AddMember(AddMember {
                    account,
                    identity_fingerprint: log.fingerprint(),
                    role,
                    address,
                }));
                members.insert(account);
                added = Some(account);
            }
            Intent::ChangeMemberRole { account, role } => {
                operations.push(Operation::ChangeMemberRole(ChangeMemberRole {
                    account,
                    role,
                }));
            }
            Intent::RemoveMember { account: removed } => {
                operations.push(Operation::RemoveMember(RemoveMember { account: removed }));
                members.remove(&removed);
                // A member who leaves must not know the new key; a remaining
                // member replaces it (authorization, section 4, rule 7).
                replace = (removed != account).then_some(KeyReplacementReason::MemberRemoved);
            }
            Intent::ReplaceKeys { reason } => replace = Some(reason),
            Intent::CreateShareLink { link } => {
                operations.push(Operation::CreateShareLink(
                    self.link_operation(workspace, link)?,
                ));
            }
            Intent::ChangeSettings => {
                operations.push(Operation::ChangeSettings(
                    self.settings_operation(workspace)?,
                ));
            }
            Intent::RevokeShareLink { link } => {
                operations.push(Operation::RevokeShareLink(
                    refmd_protocol::authorization::RevokeShareLink { link },
                ));
            }
            Intent::ChangeShareLink {
                link,
                expires,
                guest_limit,
            } => {
                operations.push(Operation::ChangeShareLink(
                    refmd_protocol::authorization::ChangeShareLink {
                        link,
                        expires,
                        guest_limit,
                    },
                ));
            }
            Intent::DefineRole { role } => {
                operations.push(Operation::DefineRole(
                    self.role_definition_operation(workspace, role)?,
                ));
            }
            Intent::ChangeRole { role } => {
                operations.push(Operation::ChangeRole(
                    self.role_definition_operation(workspace, role)?,
                ));
            }
            Intent::DeleteRole { role } => {
                operations.push(Operation::DeleteRole(DeleteRole { role }));
            }
            Intent::DeleteWorkspace => {
                operations.push(Operation::DeleteWorkspace);
                replace = None;
            }
            Intent::TransferOwnership {
                account: target,
                demote_to,
            } => {
                if target == account {
                    return Err(Error::Refused("cannot transfer ownership to yourself"));
                }
                operations.push(Operation::ChangeMemberRole(ChangeMemberRole {
                    account: target,
                    role: Id::OWNER_ROLE,
                }));
                operations.push(Operation::ChangeMemberRole(ChangeMemberRole {
                    account,
                    role: demote_to,
                }));
            }
        }

        let old_epoch = state.epoch();
        let mut new_key = None;
        if let Some(reason) = replace {
            let key = random_key()?;
            let epoch = WorkspaceEpoch {
                workspace,
                epoch: old_epoch + 1,
            };
            let old_key = self
                .workspace_key(workspace, old_epoch)?
                .ok_or(Error::NoWorkspace)?;
            operations.push(Operation::ReplaceWorkspaceKey(ReplaceWorkspaceKey {
                epoch: epoch.epoch,
                reason,
                key_check: workspace_key_check(&epoch, &key),
                previous_key: chain_workspace_key(&key, &epoch, &old_key, &certificate, 0)?,
            }));
            new_key = Some(key);
        }

        let mut objects = Vec::new();
        let mut sequence = state.sequence();
        let mut previous = state.last_hash();
        for operation in operations {
            sequence += 1;
            let content = AuthorizationEntryContent {
                workspace,
                sequence,
                previous,
                created,
                author_account: account,
                author_certificate: certificate,
                author_account_sequence: account_sequence,
                operation,
            };
            let entry: AuthorizationEntry =
                signed(&device.signing, label::AUTHORIZATION_ENTRY, content)?;
            previous = authorization_entry_hash(&entry);
            objects.push(AnyObject::AuthorizationEntry(entry).to_object());
        }
        let signer = Signer {
            certificate,
            account_sequence,
            authorization: AuthorizationRef {
                sequence,
                entry: previous,
            },
        };

        // The new key goes to every remaining member; otherwise an added
        // member receives the current key.
        let (epoch, key, recipients): (u64, [u8; 32], Vec<Id>) = match &new_key {
            Some(key) => (old_epoch + 1, **key, members.iter().copied().collect()),
            None => {
                let key = self
                    .workspace_key(workspace, old_epoch)?
                    .ok_or(Error::NoWorkspace)?;
                (old_epoch, key, added.into_iter().collect())
            }
        };
        for recipient in recipients {
            let log = member_log(&recipient)?;
            let encryption = log.usable_encryption_key().ok_or(Error::NoAccount)?.clone();
            let context = WorkspaceKeyContext {
                workspace,
                epoch,
                recipient_account: recipient,
                encryption_generation: encryption.generation,
            };
            let delivery =
                deliver_workspace_key(context, &key, &encryption.key, signer, &device.signing)?;
            objects.push(AnyObject::WorkspaceKeyDelivery(delivery).to_object());
        }

        // A new version of every resource key, wrapped under the new epoch;
        // or after a link's revocation, of the keys the link covered.
        let mut keys = Vec::new();
        let rotation = match (&new_key, intent) {
            (Some(workspace_key), _) => Some((
                self.resource_key_heads(workspace)?,
                old_epoch + 1,
                Zeroizing::new(**workspace_key),
            )),
            (None, Intent::RevokeShareLink { link }) => {
                let covered: Vec<KeyedVersion> = self
                    .resource_key_heads(workspace)?
                    .into_iter()
                    .filter(|(resource, _, _)| {
                        legacy
                            .resource_keys(resource)
                            .is_some_and(|versions| versions.links.contains_key(&link))
                    })
                    .collect();
                let key = self
                    .workspace_key(workspace, old_epoch)?
                    .ok_or(Error::NoWorkspace)?;
                Some((covered, old_epoch, Zeroizing::new(key)))
            }
            _ => None,
        };
        if let Some((current, epoch, workspace_key)) = rotation
            && let Some((batch, fresh)) =
                self.new_key_versions(workspace, &current, epoch, &workspace_key, signer, &device)?
        {
            objects.push(batch);
            keys = fresh;
        }
        if let Intent::CreateShareLink { link } = intent {
            objects.push(self.link_keys(workspace, link, signer, &device)?);
        }

        let submission = Submission { objects };
        // Every client evaluates the entries against the same rules; a change
        // the state does not permit is refused here rather than by them.
        if let Err((_, rejection)) = view.clone().apply(&submission) {
            return Err(Error::Refused(rejection.reason()));
        }
        Ok(Built { submission, keys })
    }
}

#[cfg(test)]
#[path = "../members_tests.rs"]
mod scenario_tests;
