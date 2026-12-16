//! Canonical wire encodings (`Encode` / `Decode`) for v2 federation key and content objects.

use zeroize::Zeroizing;

use super::*;

// ---- Canonical Wire Encodings ----

impl Encode for WorkspaceKeyContextId {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.workspace_key_id.encode(writer);
    }
}

impl Encode for ResourceKeyContextV2 {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.resource.encode(writer);
        self.resource_key_id.encode(writer);
    }
}

impl Encode for WorkspaceKeyContextV2 {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.workspace_key_id.encode(writer);
        self.recipient_account.encode(writer);
        writer.u32(self.encryption_generation);
    }
}

impl Decode for WorkspaceKeyContextV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            workspace_key_id: Hash::decode(reader)?,
            recipient_account: Id::decode(reader)?,
            encryption_generation: reader.u32()?,
        })
    }
}

impl Encode for WorkspaceKeyDeliveryContentV2 {
    fn encode(&self, writer: &mut Writer) {
        self.context.encode(writer);
        self.signer.encode(writer);
        self.sealed.encode(writer);
    }
}

impl Decode for WorkspaceKeyDeliveryContentV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            context: WorkspaceKeyContextV2::decode(reader)?,
            signer: SignerV2::decode(reader)?,
            sealed: HpkeCiphertext::decode(reader)?,
        })
    }
}

impl Encode for WorkspaceKeyChainContextV2 {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.new_key_id.encode(writer);
        self.parent_key_id.encode(writer);
    }
}

impl Encode for ResourceKeyWrapContextV2 {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.resource.encode(writer);
        self.workspace_key_id.encode(writer);
        self.resource_key_id.encode(writer);
    }
}

impl Encode for ResourceKeyChainContextV2 {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.resource.encode(writer);
        self.new_key_id.encode(writer);
        self.parent_key_id.encode(writer);
    }
}

impl Encode for ResourceKeyItemV2 {
    fn encode(&self, writer: &mut Writer) {
        self.resource.encode(writer);
        self.key_id.encode(writer);
        writer.vector(U16_MAX, &self.key_parents);
        self.wrapped.encode(writer);
        writer.vector(U16_MAX, &self.previous_keys);
    }
}

impl Decode for ResourceKeyItemV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let resource = Id::decode(reader)?;
        let key_id = Hash::decode(reader)?;
        let key_parents: Vec<Hash> = reader.vector(0, U16_MAX)?;
        if key_parents.len() > MAX_CHAINED_KEYS || !is_canonical_hash_list(&key_parents) {
            return Err(Error::InvalidValue);
        }
        let wrapped = AeadCiphertext::decode(reader)?;
        let previous_keys: Vec<ChainedKey> = reader.vector(0, U16_MAX)?;
        if previous_keys.len() != key_parents.len() {
            return Err(Error::InvalidValue);
        }
        for (p, c) in key_parents.iter().zip(previous_keys.iter()) {
            if *p != c.key_id {
                return Err(Error::InvalidValue);
            }
        }
        Ok(Self {
            resource,
            key_id,
            key_parents,
            wrapped,
            previous_keys,
        })
    }
}

impl Encode for ResourceKeyBatchContentV2 {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.workspace_key_id.encode(writer);
        self.signer.encode(writer);
        writer.u32(self.item_count);
        self.items.encode(writer);
    }
}

impl Decode for ResourceKeyBatchContentV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            workspace_key_id: Hash::decode(reader)?,
            signer: SignerV2::decode(reader)?,
            item_count: reader.u32()?,
            items: Hash::decode(reader)?,
        })
    }
}

impl Encode for ResourceKeysV2 {
    fn encode(&self, writer: &mut Writer) {
        self.batch.encode(writer);
        writer.vector(0xffff_ffff, &self.items);
    }
}

impl Decode for ResourceKeysV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            batch: ResourceKeyBatchV2::decode(reader)?,
            items: reader.vector(1, 0xffff_ffff)?,
        })
    }
}

impl Encode for ResourceKeyExcerptV2 {
    fn encode(&self, writer: &mut Writer) {
        self.batch.encode(writer);
        writer.u32(self.index);
        self.item.encode(writer);
        writer.vector(U16_MAX, &self.path);
    }
}

impl Decode for ResourceKeyExcerptV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            batch: ResourceKeyBatchV2::decode(reader)?,
            index: reader.u32()?,
            item: ResourceKeyItemV2::decode(reader)?,
            path: reader.vector(0, U16_MAX)?,
        })
    }
}

impl Encode for LinkKeyWrapContextV2 {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.link.encode(writer);
        self.resource.encode(writer);
        self.resource_key_id.encode(writer);
    }
}

impl Encode for LinkKeyItemV2 {
    fn encode(&self, writer: &mut Writer) {
        self.resource.encode(writer);
        self.resource_key_id.encode(writer);
        self.wrapped.encode(writer);
    }
}

impl Decode for LinkKeyItemV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            resource: Id::decode(reader)?,
            resource_key_id: Hash::decode(reader)?,
            wrapped: AeadCiphertext::decode(reader)?,
        })
    }
}

impl Encode for LinkKeysContentV2 {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.link.encode(writer);
        self.signer.encode(writer);
        writer.vector(0xffff_ffff, &self.items);
    }
}

impl Decode for LinkKeysContentV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let workspace = Id::decode(reader)?;
        let link = Id::decode(reader)?;
        let signer = SignerV2::decode(reader)?;
        let items: Vec<LinkKeyItemV2> = reader.vector(1, 0xffff_ffff)?;
        let mut seen = std::collections::BTreeSet::new();
        for item in &items {
            if !seen.insert((item.resource, item.resource_key_id)) {
                return Err(Error::InvalidValue);
            }
        }
        Ok(Self {
            workspace,
            link,
            signer,
            items,
        })
    }
}

impl Encode for GuestKeyItemV2 {
    fn encode(&self, writer: &mut Writer) {
        self.resource.encode(writer);
        self.resource_key_id.encode(writer);
        writer.fixed(self.key.as_slice());
    }
}

impl Decode for GuestKeyItemV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            resource: Id::decode(reader)?,
            resource_key_id: Hash::decode(reader)?,
            key: Zeroizing::new(reader.fixed()?),
        })
    }
}

impl Encode for GuestKeysV2 {
    fn encode(&self, writer: &mut Writer) {
        writer.vector(0xffff_ffff, &self.items);
    }
}

impl Decode for GuestKeysV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            items: reader.vector(1, 0xffff_ffff)?,
        })
    }
}

impl Encode for GuestKeyContextV2 {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.link.encode(writer);
        self.guest_certificate.encode(writer);
    }
}

impl Decode for GuestKeyContextV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            link: Id::decode(reader)?,
            guest_certificate: Hash::decode(reader)?,
        })
    }
}

impl Encode for GuestKeyDeliveryContentV2 {
    fn encode(&self, writer: &mut Writer) {
        self.context.encode(writer);
        self.signer.encode(writer);
        self.sealed.encode(writer);
    }
}

impl Decode for GuestKeyDeliveryContentV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            context: GuestKeyContextV2::decode(reader)?,
            signer: SignerV2::decode(reader)?,
            sealed: HpkeCiphertext::decode(reader)?,
        })
    }
}

impl Encode for GuestProfileContentV2 {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.resource.encode(writer);
        self.resource_key_id.encode(writer);
        self.signer.encode(writer);
        self.display_name.encode(writer);
    }
}

impl Decode for GuestProfileContentV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            resource: Id::decode(reader)?,
            resource_key_id: Hash::decode(reader)?,
            signer: SignerV2::decode(reader)?,
            display_name: AeadCiphertext::decode(reader)?,
        })
    }
}

impl Encode for KeyItemV2 {
    fn encode(&self, writer: &mut Writer) {
        self.kind.encode(writer);
        self.workspace.encode(writer);
        writer.optional(self.resource.as_ref());
        self.key_id.encode(writer);
        writer.fixed(self.key.as_slice());
    }
}

impl Decode for KeyItemV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let kind = KeyItemType::decode(reader)?;
        let workspace = Id::decode(reader)?;
        let resource: Option<Id> = reader.optional()?;
        match (kind, resource.is_some()) {
            (KeyItemType::WorkspaceKey, false) | (KeyItemType::ResourceKey, true) => {}
            _ => return Err(Error::InvalidValue),
        }
        Ok(Self {
            kind,
            workspace,
            resource,
            key_id: Hash::decode(reader)?,
            key: Zeroizing::new(reader.fixed()?),
        })
    }
}

impl Encode for ScopedKeysV2 {
    fn encode(&self, writer: &mut Writer) {
        writer.vector(0xffff_ffff, &self.items);
    }
}

impl Decode for ScopedKeysV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            items: reader.vector(1, 0xffff_ffff)?,
        })
    }
}

impl Encode for ScopedKeysContextV2 {
    fn encode(&self, writer: &mut Writer) {
        self.account.encode(writer);
        self.device.encode(writer);
        self.device_certificate.encode(writer);
    }
}

impl Decode for ScopedKeysContextV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            account: Id::decode(reader)?,
            device: Id::decode(reader)?,
            device_certificate: Hash::decode(reader)?,
        })
    }
}

impl Encode for ScopedKeysDeliveryContentV2 {
    fn encode(&self, writer: &mut Writer) {
        self.context.encode(writer);
        self.sender_certificate.encode(writer);
        writer.u64(self.account_sequence);
        self.sealed.encode(writer);
    }
}

impl Decode for ScopedKeysDeliveryContentV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            context: ScopedKeysContextV2::decode(reader)?,
            sender_certificate: Hash::decode(reader)?,
            account_sequence: reader.u64()?,
            sealed: HpkeCiphertext::decode(reader)?,
        })
    }
}

impl Encode for AuditKeyContextV2 {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.audit_key_id.encode(writer);
        self.recipient_account.encode(writer);
        writer.u32(self.encryption_generation);
    }
}

impl Decode for AuditKeyContextV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            audit_key_id: Hash::decode(reader)?,
            recipient_account: Id::decode(reader)?,
            encryption_generation: reader.u32()?,
        })
    }
}

impl Encode for AuditKeyDeliveryContentV2 {
    fn encode(&self, writer: &mut Writer) {
        self.context.encode(writer);
        self.signer.encode(writer);
        self.sealed.encode(writer);
    }
}

impl Decode for AuditKeyDeliveryContentV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            context: AuditKeyContextV2::decode(reader)?,
            signer: SignerV2::decode(reader)?,
            sealed: HpkeCiphertext::decode(reader)?,
        })
    }
}

impl Encode for AuditContextV2 {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.audit_key_id.encode(writer);
        self.signer.encode(writer);
    }
}

impl Decode for AuditContextV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            audit_key_id: Hash::decode(reader)?,
            signer: SignerV2::decode(reader)?,
        })
    }
}

impl Encode for AuditEntryContentV2 {
    fn encode(&self, writer: &mut Writer) {
        self.context.encode(writer);
        self.sealed.encode(writer);
    }
}

impl Decode for AuditEntryContentV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            context: AuditContextV2::decode(reader)?,
            sealed: HpkeCiphertext::decode(reader)?,
        })
    }
}

impl Encode for ContentHeaderV2 {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.resource.encode(writer);
        self.resource_key_id.encode(writer);
        self.signer.encode(writer);
        writer.u64(self.sequence);
    }
}

impl Decode for ContentHeaderV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            resource: Id::decode(reader)?,
            resource_key_id: Hash::decode(reader)?,
            signer: SignerV2::decode(reader)?,
            sequence: reader.u64()?,
        })
    }
}

impl Encode for UpdateBatchContentV2 {
    fn encode(&self, writer: &mut Writer) {
        self.header.encode(writer);
        self.ciphertext.encode(writer);
    }
}

impl Decode for UpdateBatchContentV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            header: ContentHeaderV2::decode(reader)?,
            ciphertext: AeadCiphertext::decode(reader)?,
        })
    }
}

impl Encode for SnapshotContentV2 {
    fn encode(&self, writer: &mut Writer) {
        self.header.encode(writer);
        writer.vector(0xffff_ffff, &self.covers);
        self.ciphertext.encode(writer);
    }
}

impl Decode for SnapshotContentV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let header = ContentHeaderV2::decode(reader)?;
        let covers: Vec<Coverage> = reader.vector(0, 0xffff_ffff)?;
        if !covers
            .windows(2)
            .all(|w| w[0].sender_certificate < w[1].sender_certificate)
        {
            return Err(Error::InvalidValue);
        }
        let ciphertext = AeadCiphertext::decode(reader)?;
        Ok(Self {
            header,
            covers,
            ciphertext,
        })
    }
}

impl Encode for ChunkContextV2 {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.resource.encode(writer);
        self.attachment.encode(writer);
        self.resource_key_id.encode(writer);
        writer.u32(self.index);
        writer.u8(u8::from(self.last));
    }
}

impl Encode for AttachmentManifestContentV2 {
    fn encode(&self, writer: &mut Writer) {
        self.header.encode(writer);
        self.attachment.encode(writer);
        writer.u32(self.chunk_count);
        self.chunks.encode(writer);
    }
}

impl Decode for AttachmentManifestContentV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            header: ContentHeaderV2::decode(reader)?,
            attachment: Id::decode(reader)?,
            chunk_count: reader.u32()?,
            chunks: Hash::decode(reader)?,
        })
    }
}

impl Encode for CommentEventContentV2 {
    fn encode(&self, writer: &mut Writer) {
        self.header.encode(writer);
        self.comment.encode(writer);
        self.kind.encode(writer);
        self.ciphertext.encode(writer);
    }
}

impl Decode for CommentEventContentV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            header: ContentHeaderV2::decode(reader)?,
            comment: Id::decode(reader)?,
            kind: CommentEventType::decode(reader)?,
            ciphertext: AeadCiphertext::decode(reader)?,
        })
    }
}

impl Encode for NotificationContextV2 {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.recipient_account.encode(writer);
        writer.u32(self.encryption_generation);
        self.signer.encode(writer);
    }
}

impl Decode for NotificationContextV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            recipient_account: Id::decode(reader)?,
            encryption_generation: reader.u32()?,
            signer: SignerV2::decode(reader)?,
        })
    }
}

impl Encode for NotificationContentV2 {
    fn encode(&self, writer: &mut Writer) {
        self.context.encode(writer);
        self.sealed.encode(writer);
    }
}

impl Decode for NotificationContentV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            context: NotificationContextV2::decode(reader)?,
            sealed: HpkeCiphertext::decode(reader)?,
        })
    }
}

impl Encode for MemberNameContextV2 {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.workspace_key_id.encode(writer);
        self.account.encode(writer);
    }
}

impl Encode for MemberProfileContentV2 {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.account.encode(writer);
        writer.u64(self.revision);
        self.signer.encode(writer);
        self.name.encode(writer);
    }
}

impl Decode for MemberProfileContentV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            account: Id::decode(reader)?,
            revision: reader.u64()?,
            signer: SignerV2::decode(reader)?,
            name: crate::federation::dag::EncryptedMetadataV2::decode(reader)?,
        })
    }
}

impl Encode for PresenceContextV2 {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.resource.encode(writer);
        self.resource_key_id.encode(writer);
    }
}

impl Decode for PresenceContextV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            resource: Id::decode(reader)?,
            resource_key_id: Hash::decode(reader)?,
        })
    }
}

impl Encode for PresenceMessageV2 {
    fn encode(&self, writer: &mut Writer) {
        self.context.encode(writer);
        self.ciphertext.encode(writer);
    }
}

impl Decode for PresenceMessageV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            context: PresenceContextV2::decode(reader)?,
            ciphertext: AeadCiphertext::decode(reader)?,
        })
    }
}
