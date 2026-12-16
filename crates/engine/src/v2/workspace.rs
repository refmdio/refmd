//! Workspace v2 creation, automatic upgrade, and DAG state transitions.

use super::*;

impl Engine {
    /// Creates a native v2 workspace (`AuthorizationEntryV2::CreateWorkspace` +
    /// `WorkspaceKeyDeliveryV2`) and stores its key in `workspace_keys_v2`.
    pub(crate) fn create_workspace_v2(
        &mut self,
        workspace_name: &str,
        created: Timestamp,
    ) -> Result<Id, Error> {
        let retention = self.retention();
        let (device, certificate, account, log) = self.identity()?;
        let encryption = log.usable_encryption_key().ok_or(Error::NoAccount)?.clone();
        let fingerprint = log.fingerprint();
        let account_sequence = log.sequence();
        let workspace = Id::random()?;
        let wk = random_key()?;
        let key_ctx = WorkspaceKeyIdContext {
            workspace,
            auth_parents: Vec::new(),
            key_parents: Vec::new(),
            author_certificate: certificate,
        };
        let key_id = workspace_key_id(&key_ctx, &wk);

        let submission =
            self.store_mut()
                .transaction(|transaction| -> Result<Submission, Error> {
                    let role_defs = [
                        ("Admin", Permissions::ALL),
                        (
                            "Editor",
                            Permissions::of(&[
                                Permission::Edit,
                                Permission::Delete,
                                Permission::Comment,
                                Permission::Share,
                                Permission::Export,
                            ]),
                        ),
                        ("Viewer", Permissions::NONE),
                    ];
                    let mut roles = Vec::with_capacity(role_defs.len());
                    for (name, permissions) in role_defs {
                        let salt = random_salt()?;
                        let role = derive_role_id(workspace, account, certificate, salt);
                        let enc_name = Self::seal_workspace_metadata_v2(
                            transaction,
                            workspace,
                            key_id,
                            &wk,
                            &certificate,
                            name.as_bytes(),
                        )?;
                        roles.push(RoleDefinitionV2 {
                            role,
                            salt,
                            name: enc_name,
                            permissions,
                        });
                    }
                    let private_settings = Self::seal_workspace_metadata_v2(
                        transaction,
                        workspace,
                        key_id,
                        &wk,
                        &certificate,
                        &encode(&PrivateSettings {
                            name: workspace_name.as_bytes().to_vec(),
                            recommended_plugins: Vec::new(),
                        }),
                    )?;
                    let entry_content = AuthorizationEntryContentV2 {
                        workspace,
                        parents: Vec::new(),
                        auth_parents: Vec::new(),
                        author_account: account,
                        author_account_sequence: account_sequence,
                        author_certificate: certificate,
                        created,
                        operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                            owner_fingerprint: fingerprint,
                            roles,
                            settings: WorkspaceSettingsV2 {
                                trash_retention_days: retention.trash_days.default,
                                history_retention_days: retention.history_days.default,
                                private_settings,
                            },
                            key_id,
                        }),
                    };
                    let entry = signed(
                        &device.signing,
                        sig_label::AUTHORIZATION_ENTRY_V2,
                        entry_content,
                    )?;
                    let entry_hash = authorization_entry_hash_v2(&entry);
                    let delivery = deliver_workspace_key_v2(
                        WorkspaceKeyContextV2 {
                            workspace,
                            workspace_key_id: key_id,
                            recipient_account: account,
                            encryption_generation: encryption.generation,
                        },
                        &wk,
                        &encryption.key,
                        SignerV2 {
                            authorization: AuthorizationRefV2 {
                                heads: vec![entry_hash],
                            },
                            account_sequence,
                            certificate,
                        },
                        &device.signing,
                    )?;
                    let submission = Submission {
                        objects: vec![
                            AnyObject::AuthorizationEntryV2(entry).to_object(),
                            AnyObject::WorkspaceKeyDeliveryV2(delivery).to_object(),
                        ],
                    };
                    transaction.execute(
                        "INSERT OR IGNORE INTO workspace_keys_v2 (workspace, key_id, key, poisoned)
                     VALUES (?1, ?2, ?3, 0)",
                        params![workspace.0.as_slice(), key_id.0.as_slice(), wk.as_slice()],
                    )?;
                    outbox::queue(
                        transaction,
                        Scope::Workspace(workspace),
                        &submission,
                        created,
                    )?;
                    Ok(submission)
                })?;
        let _ = submission;
        Ok(workspace)
    }

    /// Automatically upgrades an eligible legacy v1 workspace to v2 once a
    /// full device has caught up with the server and refreshed member account
    /// logs, without waiting for a manual user edit.
    ///
    /// Returns `Ok(true)` if a `ProtocolUpgrade` submission was queued to the
    /// outbox, or `Ok(false)` if the workspace is already v2, not eligible, or
    /// waiting on pending local changes / missing account logs.
    pub fn upgrade_workspace_if_ready(
        &mut self,
        workspace: Id,
        created: Timestamp,
    ) -> Result<bool, Error> {
        let Some(view) = self.workspace(&workspace) else {
            return Ok(false);
        };
        let eligible = can_auto_upgrade_workspace(AutoUpgradeInput {
            server_dag_v2: self.server_dag_v2(),
            is_full_device: self.is_full_device()?,
            has_outbox: self.has_outbox(Scope::Workspace(workspace))?,
            is_forked: self.refuse_if_forked(Some(workspace), None).is_err(),
            is_v2: view.is_v2(),
            deleted: view.current_state().deleted,
            needs_key_replacement: view.current_state().needs_key_replacement,
        });
        if !eligible {
            return Ok(false);
        }
        let upgraded = self.ensure_workspace_v2(workspace, created)?.is_some();
        Ok(upgraded)
    }

    /// Ensures a workspace is in v2 DAG mode when the server advertises `"dag_v2"`.
    ///
    /// - If already v2 (or has a queued v2 create/upgrade), returns its active v2
    ///   workspace key, or `Err(Error::NoWorkspace)` if the workspace is v2 and
    ///   this device holds no usable v2 key (NEVER falling back to legacy v1 writes).
    /// - If legacy v1, server advertises `"dag_v2"`, this device is a full device
    ///   with edit/manage permissions, no v1 auth entries are pending in the outbox,
    ///   and it holds the latest v1 epoch key, performs the one-way
    ///   `ReplaceWorkspaceKeyV2(ProtocolUpgrade)` ratchet after dry-running
    ///   `view.clone().apply(&submission)`.
    /// - Returns `Ok(None)` ONLY when the workspace is still legacy v1 and should
    ///   stay on legacy v1 writes.
    pub(crate) fn ensure_workspace_v2(
        &mut self,
        workspace: Id,
        created: Timestamp,
    ) -> Result<Option<KeyPairV2>, Error> {
        let active = self.active_workspace_key_v2(workspace)?;
        let Some(view) = self.workspace(&workspace) else {
            return Ok(active);
        };
        let is_v2 = view.is_v2();
        let deleted = view.current_state().deleted;
        let server_dag_v2 = self.server_dag_v2();
        let is_full_device = self.is_full_device()?;
        let has_write_permission = self.permissions(workspace).is_some_and(|p| {
            p.contains(Permission::Edit) || p.contains(Permission::ManageWorkspace)
        });
        // Defer upgrade if there are pending legacy v1 auth entries in the
        // outbox so ProtocolUpgrade does not attach to a stale v1 tip.
        let has_pending_v1_auth = if active.is_none()
            && !is_v2
            && server_dag_v2
            && is_full_device
            && !deleted
            && has_write_permission
        {
            outbox::pending(self.store().connection(), Scope::Workspace(workspace))?
                .iter()
                .any(|queued| {
                    queued
                        .submission
                        .objects
                        .iter()
                        .any(|o| matches!(o.parse(), Ok(AnyObject::AuthorizationEntry(_))))
                })
        } else {
            false
        };
        match evaluate_v2_write_mode(V2WriteModeInput {
            has_active_v2_key: active.is_some(),
            is_v2,
            server_dag_v2,
            is_full_device,
            deleted,
            has_write_permission,
            has_pending_v1_auth,
        }) {
            V2WriteMode::UseActiveV2Key => return Ok(active),
            V2WriteMode::FailClosedNoV2Key => return Err(Error::NoWorkspace),
            V2WriteMode::RefuseDeleted => return Err(Error::Refused("workspace deleted")),
            V2WriteMode::StayLegacyV1 => return Ok(None),
            V2WriteMode::EligibleToUpgrade => {}
        }
        let Some(legacy) = view.legacy_v1_active() else {
            return Ok(None);
        };
        let v1_epoch = legacy.log().current().epoch();
        let Some(old_wk) = self.workspace_key(workspace, v1_epoch)? else {
            return Ok(None);
        };
        let Some(&old_key_check) = legacy.log().current().epoch_key_check(v1_epoch) else {
            return Ok(None);
        };
        let v1_tip = legacy.log().current().last_hash();
        let (device, certificate, account, log) = self.identity()?;
        let account_sequence = log.sequence();
        let view_snapshot = view.clone();

        // Collect all active members' current encryption keys. If any member's
        // account log is not yet available locally, defer the upgrade until sync.
        let mut recipients = Vec::new();
        for &member_id in view_snapshot.current_state().members.keys() {
            let Some(member_log) = view_snapshot
                .directory()
                .accounts
                .get(&member_id)
                .or_else(|| self.account_log(&member_id))
            else {
                return Ok(None);
            };
            let Some(enc) = member_log.usable_encryption_key() else {
                return Ok(None);
            };
            recipients.push((member_id, enc.clone()));
        }

        let new_wk = random_key()?;
        let auth_parents = vec![v1_tip];
        let key_parents = vec![old_key_check];
        let new_key_id = workspace_key_id(
            &WorkspaceKeyIdContext {
                workspace,
                auth_parents: auth_parents.clone(),
                key_parents: key_parents.clone(),
                author_certificate: certificate,
            },
            &new_wk,
        );

        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
                let chain_gen = counters::reserve(
                    transaction,
                    &key_chain_base_v2(workspace, new_key_id),
                    aead::KEY_CHAIN_V2.as_str(),
                    1,
                )?;
                let chained = chain_workspace_key_v2(
                    &new_wk,
                    &WorkspaceKeyChainContextV2 {
                        workspace,
                        new_key_id,
                        parent_key_id: old_key_check,
                    },
                    &old_wk,
                    &certificate,
                    chain_gen,
                )?;
                let entry_content = AuthorizationEntryContentV2 {
                    workspace,
                    parents: auth_parents.clone(),
                    auth_parents,
                    author_account: account,
                    author_account_sequence: account_sequence,
                    author_certificate: certificate,
                    created,
                    operation: OperationV2::ReplaceWorkspaceKey(ReplaceWorkspaceKeyV2 {
                        reason: KeyReplacementReasonV2::ProtocolUpgrade,
                        key_id: new_key_id,
                        key_parents,
                        previous_keys: vec![chained],
                        covered_accounts: Vec::new(),
                    }),
                };
                let entry = signed(
                    &device.signing,
                    sig_label::AUTHORIZATION_ENTRY_V2,
                    entry_content,
                )?;
                let entry_hash = authorization_entry_hash_v2(&entry);
                let mut objects = vec![AnyObject::AuthorizationEntryV2(entry).to_object()];
                let signer = SignerV2 {
                    authorization: AuthorizationRefV2 {
                        heads: vec![entry_hash],
                    },
                    account_sequence,
                    certificate,
                };
                for (member_id, enc) in &recipients {
                    let delivery = deliver_workspace_key_v2(
                        WorkspaceKeyContextV2 {
                            workspace,
                            workspace_key_id: new_key_id,
                            recipient_account: *member_id,
                            encryption_generation: enc.generation,
                        },
                        &new_wk,
                        &enc.key,
                        signer.clone(),
                        &device.signing,
                    )?;
                    objects.push(AnyObject::WorkspaceKeyDeliveryV2(delivery).to_object());
                }
                let submission = Submission { objects };
                if let Err((_, rejection)) = view_snapshot.clone().apply(&submission) {
                    return Err(Error::Refused(rejection.reason()));
                }
                transaction.execute(
                    "INSERT OR IGNORE INTO workspace_keys_v2 (workspace, key_id, key, poisoned)
                     VALUES (?1, ?2, ?3, 0)",
                    params![
                        workspace.0.as_slice(),
                        new_key_id.0.as_slice(),
                        new_wk.as_slice()
                    ],
                )?;
                outbox::queue(
                    transaction,
                    Scope::Workspace(workspace),
                    &submission,
                    created,
                )?;
                Ok(())
            })?;

        Ok(Some((new_key_id, new_wk)))
    }
}
