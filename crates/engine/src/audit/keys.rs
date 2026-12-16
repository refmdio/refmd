//! Audit key lifecycle, delivery to holders, and title memory (v1 and v2).

use super::*;

impl Engine {
    /// The seed of the audit key pair of a generation held by this device,
    /// if it generates the key recorded for that generation.
    pub(super) fn audit_key_pair(
        &self,
        workspace: Id,
        generation: u32,
    ) -> Result<Option<kem::DecapsulationKey>, Error> {
        let Some(view) = self.workspace(&workspace) else {
            return Ok(None);
        };
        let Some(recorded) = view
            .frozen_legacy_v1()
            .and_then(|legacy| legacy.log().current().audit_key_of(generation))
        else {
            return Ok(None);
        };
        let Some(seed) =
            secrets::get(self.store().connection(), &seed_name(workspace, generation))?
        else {
            return Ok(None);
        };
        let pair = kem::DecapsulationKey::from_seed(SUITE, &seed)?;
        // A seed this device generated for a key that another holder's key
        // replaced in the log is of no use.
        Ok((pair.encapsulation_key() == recorded.0).then_some(pair))
    }

    pub(super) fn audit_key_pair_v2(
        &self,
        workspace: Id,
        key_id: Hash,
    ) -> Result<Option<kem::DecapsulationKey>, Error> {
        let Some(view) = self.workspace(&workspace) else {
            return Ok(None);
        };
        let Some(recorded) = view.current_state().audit_keys.get(&key_id) else {
            return Ok(None);
        };
        let Some(seed) = secrets::get(self.store().connection(), &seed_name_v2(workspace, key_id))?
        else {
            return Ok(None);
        };
        let pair = kem::DecapsulationKey::from_seed(SUITE, &seed)?;
        Ok((pair.encapsulation_key() == recorded.key.0).then_some(pair))
    }

    /// Opens the audit key deliveries addressed to this account and keeps
    /// their seeds, which the account encryption key may not open after it is
    /// replaced.
    pub(super) fn receive_audit_keys(&self, workspace: Id) -> Result<bool, Error> {
        let Some(account) = self.account()? else {
            return Ok(false);
        };
        let connection = self.store().connection();
        let (Some(encryption_generation), Some(seed)) = (
            secrets::get_u32(connection, name::ENCRYPTION_GENERATION)?,
            secrets::get(connection, name::ENCRYPTION_SEED)?,
        ) else {
            return Ok(false);
        };
        let account_key = kem::DecapsulationKey::from_seed(SUITE, &seed)?;
        let Some(view) = self.workspace(&workspace) else {
            return Ok(false);
        };
        let mut received = false;
        if let Some(legacy) = view.frozen_legacy_v1() {
            let state = legacy.log().current();
            for object in workspace_objects(connection, workspace, AUDIT_KEY_DELIVERY)? {
                let Ok(AnyObject::AuditKeyDelivery(delivery)) = object.parse() else {
                    continue;
                };
                let context = delivery.tbs.context;
                if context.workspace != workspace
                    || context.recipient_account != account
                    || context.encryption_generation != encryption_generation
                    || self
                        .audit_key_pair(workspace, context.audit_generation)?
                        .is_some()
                {
                    continue;
                }
                let Some(recorded) = state.audit_key_of(context.audit_generation) else {
                    continue;
                };
                let signer = &delivery.tbs.signer;
                let Some(sender) = legacy.directory().accounts.values().find_map(|log| {
                    log.certificate_at(&signer.certificate, signer.account_sequence)
                }) else {
                    continue;
                };
                let Ok(pair) = open_audit_key(
                    &delivery,
                    &context,
                    recorded,
                    &sender.signing_key,
                    &account_key,
                ) else {
                    continue;
                };
                secrets::put(
                    connection,
                    &seed_name(workspace, context.audit_generation),
                    pair.seed(),
                )?;
                received = true;
            }
        }
        for object in workspace_objects(connection, workspace, AUDIT_KEY_DELIVERY_V2)? {
            let Ok(AnyObject::AuditKeyDeliveryV2(delivery)) = object.parse() else {
                continue;
            };
            let context = delivery.tbs.context;
            if context.workspace != workspace
                || context.recipient_account != account
                || context.encryption_generation != encryption_generation
                || self
                    .audit_key_pair_v2(workspace, context.audit_key_id)?
                    .is_some()
            {
                continue;
            }
            let Some(recorded) = view.current_state().audit_keys.get(&context.audit_key_id) else {
                continue;
            };
            let Some(sender_key) = view.signer_public_key_v2(&delivery.tbs.signer) else {
                continue;
            };
            let Ok(pair) = open_audit_key_v2(
                &delivery,
                &context,
                &recorded.key,
                &sender_key,
                &account_key,
            ) else {
                continue;
            };
            secrets::put(
                connection,
                &seed_name_v2(workspace, context.audit_key_id),
                pair.seed(),
            )?;
            received = true;
        }
        Ok(received)
    }

    pub(super) fn queued_audit_key_v2(&self, workspace: Id) -> Result<bool, Error> {
        let connection = self.store().connection();
        for item in outbox::pending(connection, Scope::Workspace(workspace))? {
            if let Some(Ok(AnyObject::AuthorizationEntryV2(entry))) =
                item.submission.objects.first().map(|object| object.parse())
                && matches!(entry.tbs.operation, OperationV2::SetAuditKey(_))
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn record_audit_key_v2(
        &self,
        workspace: Id,
        created: Timestamp,
    ) -> Result<(), Error> {
        let (device, certificate, account, log) = self.identity()?;
        let account_sequence = log.sequence();
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let state = view.current_state();
        let heads = view.dag().current_heads().heads;
        let key_parents: Vec<Hash> = state.active_audit_keys.iter().copied().collect();
        let pair = kem::DecapsulationKey::generate(SUITE)?;
        let key = KemPublicKey(pair.encapsulation_key());
        let key_id = audit_key_id(
            &AuditKeyIdContext {
                workspace,
                auth_parents: heads.clone(),
                key_parents: key_parents.clone(),
                author_certificate: certificate,
            },
            &key,
        );
        let entry: AuthorizationEntryV2 = signed(
            &device.signing,
            label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace,
                parents: heads.clone(),
                auth_parents: heads,
                created,
                author_account: account,
                author_certificate: certificate,
                author_account_sequence: account_sequence,
                operation: OperationV2::SetAuditKey(SetAuditKeyV2 {
                    key_id,
                    key_parents,
                    key: key.clone(),
                }),
            },
        )?;
        let entry_hash = authorization_entry_hash_v2(&entry);
        let signer = SignerV2 {
            certificate,
            account_sequence,
            authorization: AuthorizationRefV2 {
                heads: vec![entry_hash],
            },
        };
        let mut objects = vec![AnyObject::AuthorizationEntryV2(entry).to_object()];
        let mut delivered = Vec::new();
        for recipient in holders_v2(state) {
            let Some(delivery) = self.audit_delivery_v2(
                workspace,
                key_id,
                recipient,
                pair.seed(),
                signer.clone(),
                &device.signing,
            )?
            else {
                continue;
            };
            delivered.push((recipient, delivery.tbs.context.encryption_generation));
            objects.push(AnyObject::AuditKeyDeliveryV2(delivery).to_object());
        }
        let connection = self.store().connection();
        secrets::put(connection, &seed_name_v2(workspace, key_id), pair.seed())?;
        outbox::queue(
            connection,
            Scope::Workspace(workspace),
            &Submission { objects },
            created,
        )?;
        for (recipient, encryption_generation) in delivered {
            note_delivery(
                connection,
                workspace,
                &key,
                recipient,
                encryption_generation,
            )?;
        }
        Ok(())
    }

    pub(super) fn deliver_audit_key_to_holders_v2(
        &self,
        workspace: Id,
        created: Timestamp,
    ) -> Result<bool, Error> {
        let Some(account) = self.account()? else {
            return Ok(false);
        };
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let state = view.current_state();
        let Some(&key_id) = state.active_audit_keys.iter().next() else {
            return Ok(false);
        };
        let Some(recorded) = state.audit_keys.get(&key_id) else {
            return Ok(false);
        };
        let key = recorded.key.clone();
        let Some(pair) = self.audit_key_pair_v2(workspace, key_id)? else {
            return Ok(false);
        };
        let (keys, signer) = self.content_signer_v2(workspace)?;
        let connection = self.store().connection();
        let own = workspace_objects(connection, workspace, AUDIT_KEY_DELIVERY_V2)?
            .into_iter()
            .filter_map(|object| match object.parse() {
                Ok(AnyObject::AuditKeyDeliveryV2(delivery)) => Some(delivery.tbs.context),
                _ => None,
            })
            .filter(|context| {
                context.recipient_account == account && context.audit_key_id == key_id
            })
            .map(|context| context.encryption_generation)
            .collect::<BTreeSet<u32>>();
        let mut objects = Vec::new();
        let mut delivered = Vec::new();
        for recipient in holders_v2(state) {
            let Some(current) = view
                .directory()
                .accounts
                .get(&recipient)
                .or_else(|| self.account_log(&recipient))
                .and_then(|log| log.usable_encryption_key())
                .map(|k| k.generation)
            else {
                continue;
            };
            let known = if recipient == account {
                own.contains(&current)
            } else {
                delivered_before(connection, workspace, &key, recipient, current)?
            };
            if known {
                continue;
            }
            if let Some(delivery) = self.audit_delivery_v2(
                workspace,
                key_id,
                recipient,
                pair.seed(),
                signer.clone(),
                &keys.signing,
            )? {
                delivered.push((recipient, delivery.tbs.context.encryption_generation));
                objects.push(AnyObject::AuditKeyDeliveryV2(delivery).to_object());
            }
        }
        if objects.is_empty() {
            return Ok(false);
        }
        outbox::queue(
            connection,
            Scope::Workspace(workspace),
            &Submission { objects },
            created,
        )?;
        for (recipient, encryption_generation) in delivered {
            note_delivery(
                connection,
                workspace,
                &key,
                recipient,
                encryption_generation,
            )?;
        }
        Ok(true)
    }

    fn audit_delivery_v2(
        &self,
        workspace: Id,
        audit_key_id: Hash,
        recipient: Id,
        seed: &[u8; kem::SEED_LEN],
        signer: SignerV2,
        signing: &refmd_protocol::suite::signature::SigningKey,
    ) -> Result<Option<AuditKeyDeliveryV2>, Error> {
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let Some(key) = view
            .directory()
            .accounts
            .get(&recipient)
            .or_else(|| self.account_log(&recipient))
            .and_then(|log| log.usable_encryption_key())
        else {
            return Ok(None);
        };
        Ok(Some(deliver_audit_key_v2(
            AuditKeyContextV2 {
                workspace,
                audit_key_id,
                recipient_account: recipient,
                encryption_generation: key.generation,
            },
            seed,
            &key.key,
            signer,
            signing,
        )?))
    }

    /// Whether this device queued an audit key that may still take its
    /// place in the log. A queued key whose place another entry took is
    /// dropped, to be recorded again if still needed.
    pub(super) fn queued_audit_key(&self, workspace: Id) -> Result<bool, Error> {
        let Some(legacy) = self
            .workspace(&workspace)
            .and_then(|view| view.legacy_v1_active())
        else {
            return Ok(false);
        };
        let head = legacy.log().current().sequence();
        let connection = self.store().connection();
        let mut queued = false;
        for item in outbox::pending(connection, Scope::Workspace(workspace))? {
            let Some(Ok(AnyObject::AuthorizationEntry(entry))) =
                item.submission.objects.first().map(|object| object.parse())
            else {
                continue;
            };
            if !matches!(entry.tbs.operation, Operation::SetAuditKey(_)) {
                continue;
            }
            if entry.tbs.sequence > head {
                queued = true;
            } else {
                outbox::remove(connection, item.id)?;
            }
        }
        Ok(queued)
    }

    /// Records a new audit key pair in the authorization log, with the
    /// delivery of its seed to every member holding `view_audit`.
    pub(super) fn record_audit_key(&self, workspace: Id, created: Timestamp) -> Result<(), Error> {
        let (device, certificate, account, log) = self.identity()?;
        let account_sequence = log.sequence();
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let legacy = view
            .legacy_v1_active()
            .ok_or(Error::Refused("legacy v1 only"))?;
        let state = legacy.log().current();
        let generation = match state.audit_key() {
            None => 0,
            Some((generation, _)) => generation
                .checked_add(1)
                .ok_or(Error::Refused("audit key generations"))?,
        };
        let pair = kem::DecapsulationKey::generate(SUITE)?;
        let key = KemPublicKey(pair.encapsulation_key());
        let sequence = state.sequence() + 1;
        let entry: AuthorizationEntry = signed(
            &device.signing,
            label::AUTHORIZATION_ENTRY,
            AuthorizationEntryContent {
                workspace,
                sequence,
                previous: state.last_hash(),
                created,
                author_account: account,
                author_certificate: certificate,
                author_account_sequence: account_sequence,
                operation: Operation::SetAuditKey(SetAuditKey {
                    generation,
                    key: key.clone(),
                }),
            },
        )?;
        let signer = Signer {
            certificate,
            account_sequence,
            authorization: AuthorizationRef {
                sequence,
                entry: authorization_entry_hash(&entry),
            },
        };
        let mut objects = vec![AnyObject::AuthorizationEntry(entry).to_object()];
        let mut delivered = Vec::new();
        for recipient in holders(state) {
            let Some(delivery) = self.audit_delivery(
                workspace,
                generation,
                recipient,
                pair.seed(),
                signer,
                &device.signing,
            )?
            else {
                continue;
            };
            delivered.push((recipient, delivery.tbs.context.encryption_generation));
            objects.push(AnyObject::AuditKeyDelivery(delivery).to_object());
        }
        let connection = self.store().connection();
        secrets::put(connection, &seed_name(workspace, generation), pair.seed())?;
        outbox::queue(
            connection,
            Scope::Workspace(workspace),
            &Submission { objects },
            created,
        )?;
        for (recipient, encryption_generation) in delivered {
            note_delivery(
                connection,
                workspace,
                &key,
                recipient,
                encryption_generation,
            )?;
        }
        Ok(())
    }

    /// Delivers the current audit key's seed to members holding
    /// `view_audit` to whom this device has not delivered it: members granted
    /// it later, and members whose account encryption key was replaced.
    pub(super) fn deliver_audit_key_to_holders(
        &self,
        workspace: Id,
        created: Timestamp,
    ) -> Result<bool, Error> {
        let Some(account) = self.account()? else {
            return Ok(false);
        };
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let Some(legacy) = view.legacy_v1_active() else {
            return Ok(false);
        };
        let state = legacy.log().current();
        let Some((generation, key)) = state.audit_key() else {
            return Ok(false);
        };
        let key = key.clone();
        let Some(pair) = self.audit_key_pair(workspace, generation)? else {
            return Ok(false);
        };
        let (keys, signer) = self.content_signer_pub(workspace)?;
        let connection = self.store().connection();
        // Deliveries to this account are visible to it; others are known
        // only by those this device made.
        let own = workspace_objects(connection, workspace, AUDIT_KEY_DELIVERY)?
            .into_iter()
            .filter_map(|object| match object.parse() {
                Ok(AnyObject::AuditKeyDelivery(delivery)) => Some(delivery.tbs.context),
                _ => None,
            })
            .filter(|context| {
                context.recipient_account == account && context.audit_generation == generation
            })
            .map(|context| context.encryption_generation)
            .collect::<BTreeSet<u32>>();
        let mut objects = Vec::new();
        let mut delivered = Vec::new();
        for recipient in holders(state) {
            let Some(current) = view
                .directory()
                .accounts
                .get(&recipient)
                .or_else(|| self.account_log(&recipient))
                .and_then(|log| log.usable_encryption_key())
                .map(|key| key.generation)
            else {
                continue;
            };
            let known = if recipient == account {
                own.contains(&current)
            } else {
                delivered_before(connection, workspace, &key, recipient, current)?
            };
            if known {
                continue;
            }
            if let Some(delivery) = self.audit_delivery(
                workspace,
                generation,
                recipient,
                pair.seed(),
                signer,
                &keys.signing,
            )? {
                delivered.push((recipient, delivery.tbs.context.encryption_generation));
                objects.push(AnyObject::AuditKeyDelivery(delivery).to_object());
            }
        }
        if objects.is_empty() {
            return Ok(false);
        }
        outbox::queue(
            connection,
            Scope::Workspace(workspace),
            &Submission { objects },
            created,
        )?;
        for (recipient, encryption_generation) in delivered {
            note_delivery(
                connection,
                workspace,
                &key,
                recipient,
                encryption_generation,
            )?;
        }
        Ok(true)
    }

    /// The delivery of an audit key seed to a member's current account
    /// encryption key, if the member has one.
    fn audit_delivery(
        &self,
        workspace: Id,
        generation: u32,
        recipient: Id,
        seed: &[u8; kem::SEED_LEN],
        signer: Signer,
        signing: &refmd_protocol::suite::signature::SigningKey,
    ) -> Result<Option<AuditKeyDelivery>, Error> {
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let Some(key) = view
            .directory()
            .accounts
            .get(&recipient)
            .or_else(|| self.account_log(&recipient))
            .and_then(|log| log.usable_encryption_key())
        else {
            return Ok(None);
        };
        Ok(Some(deliver_audit_key(
            AuditKeyContext {
                workspace,
                audit_generation: generation,
                recipient_account: recipient,
                encryption_generation: key.generation,
            },
            seed,
            &key.key,
            signer,
            signing,
        )?))
    }

    /// Keeps the titles of the workspace's resources, so that the log still
    /// names resources after they are purged.
    pub(super) fn remember_titles(&self, workspace: Id) -> Result<(), Error> {
        let connection = self.store().connection();
        for document in self.all_documents(workspace)? {
            connection.execute(
                "INSERT INTO audit_titles (workspace, resource, title) VALUES (?1, ?2, ?3)
                 ON CONFLICT (workspace, resource) DO UPDATE SET title = excluded.title",
                params![
                    workspace.0.to_vec(),
                    document.resource.0.to_vec(),
                    document.title
                ],
            )?;
        }
        Ok(())
    }

    /// Keeps the title of one resource.
    pub(super) fn remember_title(&self, workspace: Id, resource: Id) -> Result<(), Error> {
        self.store().connection().execute(
            "INSERT INTO audit_titles (workspace, resource, title)
             SELECT workspace, resource, title FROM documents
             WHERE workspace = ?1 AND resource = ?2
             ON CONFLICT (workspace, resource) DO UPDATE SET title = excluded.title",
            params![workspace.0.to_vec(), resource.0.to_vec()],
        )?;
        Ok(())
    }

    pub(super) fn known_titles(&self, workspace: Id) -> Result<BTreeMap<Id, String>, Error> {
        let connection = self.store().connection();
        let mut statement =
            connection.prepare("SELECT resource, title FROM audit_titles WHERE workspace = ?1")?;
        let rows = statement.query_map([workspace.0.to_vec()], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut titles = BTreeMap::new();
        for row in rows {
            let (resource, title) = row?;
            if let Ok(resource) = <[u8; 16]>::try_from(resource.as_slice()) {
                titles.insert(Id(resource), title);
            }
        }
        Ok(titles)
    }
}

fn holders_v2(state: &ResolvedWorkspaceState) -> Vec<Id> {
    state
        .members
        .iter()
        .filter(|(_, member)| {
            state
                .role_permissions(member.role)
                .contains(Permission::ViewAudit)
        })
        .map(|(&account, _)| account)
        .collect()
}

fn note_delivery(
    connection: &Connection,
    workspace: Id,
    key: &KemPublicKey,
    recipient: Id,
    encryption_generation: u32,
) -> Result<(), Error> {
    connection.execute(
        "INSERT OR IGNORE INTO audit_deliveries (workspace, key, recipient, encryption_generation)
         VALUES (?1, ?2, ?3, ?4)",
        params![
            workspace.0.to_vec(),
            key_digest(key),
            recipient.0.to_vec(),
            encryption_generation
        ],
    )?;
    Ok(())
}

fn delivered_before(
    connection: &Connection,
    workspace: Id,
    key: &KemPublicKey,
    recipient: Id,
    encryption_generation: u32,
) -> Result<bool, Error> {
    Ok(connection
        .query_row(
            "SELECT 1 FROM audit_deliveries
             WHERE workspace = ?1 AND key = ?2 AND recipient = ?3 AND encryption_generation = ?4",
            params![
                workspace.0.to_vec(),
                key_digest(key),
                recipient.0.to_vec(),
                encryption_generation
            ],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}
