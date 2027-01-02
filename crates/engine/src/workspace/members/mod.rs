//! Changes to a workspace's members, roles, settings, links, and keys via
//! native v2 authorization DAG entries.

mod changes;
mod intent;
mod key_recovery;
mod roles;

pub use intent::{Intent, MemberSummary, Rebuilt};

use refmd_protocol::authorization::KeyReplacementReason;
use refmd_protocol::authorization::Permissions;
use refmd_protocol::sync::AnyObject;
use refmd_protocol::wire::{Id, Timestamp};
use rusqlite::params;

use crate::{Engine, Error, Scope, outbox};

fn member_email_setting(account: Id) -> String {
    let hex: String = account.0.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("member-email.{hex}")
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
                    home_server: member.home_server.clone(),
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
    pub(crate) fn owner_count(&self, workspace: Id) -> usize {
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
    /// Works on both current and frozen legacy workspaces without requiring a
    /// workspace key.
    pub fn delete_workspace(&mut self, workspace: Id, created: Timestamp) -> Result<(), Error> {
        use refmd_protocol::federation::{
            AuthorizationEntryContentV2, AuthorizationEntryV2, OperationV2,
        };
        use refmd_protocol::sync::Submission;
        use refmd_protocol::wire::label::signature as sig_label;
        use refmd_protocol::wire::ops::signed;

        let (device, certificate, account, log) = self.identity()?;
        let account_sequence = log.sequence();
        let view = self
            .workspace(&workspace)
            .ok_or(Error::NoWorkspace)?
            .clone();
        let parents = view.dag().current_heads().heads;
        let entry: AuthorizationEntryV2 = signed(
            &device.signing,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace,
                parents: parents.clone(),
                auth_parents: parents,
                created,
                author_account: account,
                author_certificate: certificate,
                author_account_sequence: account_sequence,
                operation: OperationV2::DeleteWorkspace,
            },
        )?;
        let submission = Submission {
            objects: vec![AnyObject::AuthorizationEntryV2(entry).to_object()],
        };
        if let Err((_, rejection)) = view.clone().apply(&submission) {
            return Err(Error::Refused(rejection.reason()));
        }
        let encoded_intent = Intent::DeleteWorkspace.to_bytes();
        outbox::queue_with_intent(
            self.store().connection(),
            Scope::Workspace(workspace),
            &submission,
            Some(&encoded_intent),
            created,
        )?;
        Ok(())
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
    pub(crate) fn replace_pending_keys(
        &mut self,
        workspace: Id,
        created: Timestamp,
    ) -> Result<bool, Error> {
        let reason = match self.workspace(&workspace) {
            Some(view) if view.is_v2() && view.current_state().needs_key_replacement => {
                match self.pending_key_replacement_reason(view) {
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
    pub(crate) fn remembered_email(&self, account: Id) -> Option<String> {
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
        member_log: &refmd_protocol::account::AccountLog,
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

    /// Drops queued authorization entries that the server already stored (lost
    /// reply) or that another member's concurrent entry made redundant. In v2
    /// DAG mode, distinct concurrent entries merge via state resolution without
    /// linear sequence conflicts.
    pub(crate) fn rebuild_stale(
        &mut self,
        workspace: Id,
        _created: Timestamp,
    ) -> Result<Vec<Rebuilt>, Error> {
        use refmd_protocol::federation::{
            KeyReplacementReasonV2, OperationV2, authorization_entry_hash_v2,
        };

        let Some(view) = self.workspace(&workspace) else {
            return Ok(Vec::new());
        };
        if !view.is_v2() {
            return Ok(Vec::new());
        }
        let state = view.current_state();
        let mut results = Vec::new();
        let mut dropped_auth_hashes = std::collections::BTreeSet::new();
        let pending_items =
            outbox::pending(self.store().connection(), Scope::Workspace(workspace))?;
        for item in &pending_items {
            let Some(Ok(AnyObject::AuthorizationEntryV2(entry))) =
                item.submission.objects.first().map(|object| object.parse())
            else {
                continue;
            };
            let hash = authorization_entry_hash_v2(&entry);
            if view.dag().node(&hash).is_some() {
                outbox::remove(self.store().connection(), item.id)?;
                results.push(Rebuilt::AlreadyStored);
                continue;
            }
            let is_protocol_upgrade = item.intent.is_none()
                && matches!(
                    entry.tbs.operation,
                    OperationV2::ReplaceWorkspaceKey(ref replace)
                        if replace.reason == KeyReplacementReasonV2::ProtocolUpgrade
                );
            if is_protocol_upgrade {
                outbox::remove(self.store().connection(), item.id)?;
                results.push(Rebuilt::AlreadyStored);
                continue;
            }
            let redundant = match &entry.tbs.operation {
                OperationV2::AddMember(add) => state.members.contains_key(&add.account),
                OperationV2::SetAuditKey(set) => {
                    !state.audit_pending
                        && !state.active_audit_keys.is_empty()
                        && !state
                            .active_audit_keys
                            .iter()
                            .all(|k| set.key_parents.contains(k))
                }
                OperationV2::ReplaceWorkspaceKey(replace) => {
                    !state.needs_key_replacement
                        && matches!(
                            replace.reason,
                            KeyReplacementReasonV2::MemberRemoved
                                | KeyReplacementReasonV2::DeviceRevoked
                        )
                }
                _ => false,
            };
            if redundant {
                outbox::remove(self.store().connection(), item.id)?;
                dropped_auth_hashes.insert(hash);
                results.push(Rebuilt::NoLongerNeeded);
            }
        }
        if !dropped_auth_hashes.is_empty() {
            for item in &pending_items {
                let refs_dropped =
                    match item.submission.objects.first().map(|object| object.parse()) {
                        Some(Ok(AnyObject::ResourceKeysV2(batch))) => batch
                            .batch
                            .tbs
                            .signer
                            .authorization
                            .heads
                            .iter()
                            .any(|h| dropped_auth_hashes.contains(h)),
                        Some(Ok(AnyObject::LinkKeysV2(link_keys))) => link_keys
                            .tbs
                            .signer
                            .authorization
                            .heads
                            .iter()
                            .any(|h| dropped_auth_hashes.contains(h)),
                        _ => false,
                    };
                if refs_dropped {
                    outbox::remove(self.store().connection(), item.id)?;
                }
            }
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests;
