//! Snapshots, attachments, comments, notifications, member profiles, and presence (v2).

use zeroize::Zeroizing;

use super::*;

/// Seals and signs a v2 snapshot.
pub fn seal_snapshot_v2(
    header: ContentHeaderV2,
    covers: Vec<Coverage>,
    state: &[u8],
    resource_key: &[u8; 32],
    sender_key: &signature::SigningKey,
    generation: u32,
) -> Result<SnapshotV2, Error> {
    #[cfg(not(hax))]
    if state.is_empty() {
        return Err(Error::InvalidLength);
    }
    if !covers
        .windows(2)
        .all(|w| w[0].sender_certificate < w[1].sender_certificate)
    {
        return Err(Error::InvalidValue);
    }
    let ctx = ResourceKeyContextV2 {
        workspace: header.workspace,
        resource: header.resource,
        resource_key_id: header.resource_key_id,
    };
    let content_key = derived_key_v2(resource_key, DerivedKey::Content, &ctx)?;
    let ciphertext = encrypt_v2(
        content_key.as_slice(),
        aead::SNAPSHOT_V2,
        &header,
        state,
        &header.signer.certificate,
        generation,
    )?;
    signed(
        sender_key,
        label::SNAPSHOT_V2,
        SnapshotContentV2 {
            header,
            covers,
            ciphertext,
        },
    )
}

/// Verifies and opens a v2 snapshot.
pub fn open_snapshot_v2(
    snapshot: &SnapshotV2,
    sender_signing_key: &SignaturePublicKey,
    resource_key: &[u8; 32],
) -> Result<Zeroizing<Vec<u8>>, Error> {
    let header = &snapshot.tbs.header;
    if snapshot.tbs.ciphertext.sender_certificate != header.signer.certificate {
        return Err(Error::InvalidValue);
    }
    verify_signed(sender_signing_key, label::SNAPSHOT_V2, snapshot)?;
    let ctx = ResourceKeyContextV2 {
        workspace: header.workspace,
        resource: header.resource,
        resource_key_id: header.resource_key_id,
    };
    let content_key = derived_key_v2(resource_key, DerivedKey::Content, &ctx)?;
    decrypt_v2(
        content_key.as_slice(),
        aead::SNAPSHOT_V2,
        header,
        &snapshot.tbs.ciphertext,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkContextV2 {
    pub workspace: Id,
    pub resource: Id,
    pub attachment: Id,
    pub resource_key_id: Hash,
    pub index: u32,
    pub last: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentManifestContentV2 {
    pub header: ContentHeaderV2,
    pub attachment: Id,
    pub chunk_count: u32,
    pub chunks: Hash,
}

impl AttachmentManifestContentV2 {
    /// Whether `chunks` has the manifest's non-zero chunk count and v2 hash.
    pub fn matches_chunks(&self, chunks: &crate::content::AttachmentChunks) -> bool {
        self.chunk_count > 0
            && chunks.chunks.len() == self.chunk_count as usize
            && crate::wire::ops::hash(hash_label::ATTACHMENT_CHUNKS_V2, chunks) == self.chunks
    }
}

pub type AttachmentManifestV2 = Signed<AttachmentManifestContentV2>;

/// An encrypted v2 attachment manifest and its chunks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SealedAttachmentV2 {
    pub manifest: AttachmentManifestV2,
    pub chunks: AttachmentChunks,
}

/// Encrypts `data` into 1 MiB chunks under the v2 attachment key and signs the
/// `AttachmentManifestV2`.
pub fn seal_attachment_v2(
    header: ContentHeaderV2,
    attachment: Id,
    data: &[u8],
    resource_key: &[u8; 32],
    generation: u32,
    sender_key: &signature::SigningKey,
) -> Result<SealedAttachmentV2, Error> {
    let key_ctx = ResourceKeyContextV2 {
        workspace: header.workspace,
        resource: header.resource,
        resource_key_id: header.resource_key_id,
    };
    let key = derived_key_v2(resource_key, DerivedKey::Attachment, &key_ctx)?;
    let pieces: Vec<&[u8]> = if data.is_empty() {
        vec![&[]]
    } else {
        data.chunks(CHUNK_SIZE).collect()
    };
    let count = u32::try_from(pieces.len()).map_err(|_| Error::InvalidLength)?;
    let mut chunks = Vec::with_capacity(pieces.len());
    for (index, piece) in pieces.iter().enumerate() {
        let idx = index as u32;
        let context = ChunkContextV2 {
            workspace: header.workspace,
            resource: header.resource,
            attachment,
            resource_key_id: header.resource_key_id,
            index: idx,
            last: idx + 1 == count,
        };
        chunks.push(encrypt_v2(
            key.as_slice(),
            aead::ATTACHMENT_CHUNK_V2,
            &context,
            piece,
            &header.signer.certificate,
            generation,
        )?);
    }
    let chunks = AttachmentChunks { chunks };
    let content = AttachmentManifestContentV2 {
        header,
        attachment,
        chunk_count: count,
        chunks: hash(hash_label::ATTACHMENT_CHUNKS_V2, &chunks),
    };
    Ok(SealedAttachmentV2 {
        manifest: signed(sender_key, label::ATTACHMENT_V2, content)?,
        chunks,
    })
}

/// Verifies a v2 attachment manifest and decrypts its chunks.
pub fn open_attachment_v2(
    sealed: &SealedAttachmentV2,
    signing_key: &SignaturePublicKey,
    resource_key: &[u8; 32],
) -> Result<Zeroizing<Vec<u8>>, Error> {
    let content = &sealed.manifest.tbs;
    verify_signed(signing_key, label::ATTACHMENT_V2, &sealed.manifest)?;
    if !content.matches_chunks(&sealed.chunks) {
        return Err(Error::InvalidValue);
    }
    let key_ctx = ResourceKeyContextV2 {
        workspace: content.header.workspace,
        resource: content.header.resource,
        resource_key_id: content.header.resource_key_id,
    };
    let key = derived_key_v2(resource_key, DerivedKey::Attachment, &key_ctx)?;
    let mut data = Zeroizing::new(Vec::new());
    for (index, chunk) in sealed.chunks.chunks.iter().enumerate() {
        if chunk.sender_certificate != content.header.signer.certificate {
            return Err(Error::InvalidValue);
        }
        let idx = index as u32;
        let context = ChunkContextV2 {
            workspace: content.header.workspace,
            resource: content.header.resource,
            attachment: content.attachment,
            resource_key_id: content.header.resource_key_id,
            index: idx,
            last: idx + 1 == content.chunk_count,
        };
        let plaintext = decrypt_v2(key.as_slice(), aead::ATTACHMENT_CHUNK_V2, &context, chunk)?;
        if plaintext.len() > CHUNK_SIZE {
            return Err(Error::InvalidLength);
        }
        data.extend_from_slice(&plaintext);
    }
    Ok(data)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommentEventContentV2 {
    pub header: ContentHeaderV2,
    pub comment: Id,
    pub kind: CommentEventType,
    pub ciphertext: AeadCiphertext,
}

pub type CommentEventV2 = Signed<CommentEventContentV2>;

/// Encrypts a comment event body under the v2 comment key and signs it.
pub fn seal_comment_event_v2(
    header: ContentHeaderV2,
    kind: CommentEventType,
    comment: Id,
    body: Option<&CommentBody>,
    resource_key: &[u8; 32],
    generation: u32,
    sender_key: &signature::SigningKey,
) -> Result<CommentEventV2, Error> {
    let plaintext = match (kind, body) {
        (CommentEventType::Post | CommentEventType::Edit, Some(body)) => {
            Zeroizing::new(encode(body))
        }
        (CommentEventType::Delete | CommentEventType::Resolve | CommentEventType::Reopen, None) => {
            Zeroizing::new(Vec::new())
        }
        _ => return Err(Error::InvalidValue),
    };
    let key_ctx = ResourceKeyContextV2 {
        workspace: header.workspace,
        resource: header.resource,
        resource_key_id: header.resource_key_id,
    };
    let key = derived_key_v2(resource_key, DerivedKey::Comment, &key_ctx)?;
    let ciphertext = encrypt_v2(
        key.as_slice(),
        aead::COMMENT_EVENT_V2,
        &header,
        &plaintext,
        &header.signer.certificate,
        generation,
    )?;
    signed(
        sender_key,
        label::COMMENT_EVENT_V2,
        CommentEventContentV2 {
            header,
            comment,
            kind,
            ciphertext,
        },
    )
}

/// Verifies a v2 comment event under its signer's key and decrypts its body.
pub fn open_comment_event_v2(
    event: &CommentEventV2,
    signing_key: &SignaturePublicKey,
    resource_key: &[u8; 32],
) -> Result<Option<CommentBody>, Error> {
    let content = &event.tbs;
    if content.ciphertext.sender_certificate != content.header.signer.certificate {
        return Err(Error::InvalidValue);
    }
    verify_signed(signing_key, label::COMMENT_EVENT_V2, event)?;
    let key_ctx = ResourceKeyContextV2 {
        workspace: content.header.workspace,
        resource: content.header.resource,
        resource_key_id: content.header.resource_key_id,
    };
    let key = derived_key_v2(resource_key, DerivedKey::Comment, &key_ctx)?;
    let plaintext = decrypt_v2(
        key.as_slice(),
        aead::COMMENT_EVENT_V2,
        &content.header,
        &content.ciphertext,
    )?;
    match content.kind {
        CommentEventType::Post | CommentEventType::Edit => Ok(Some(decode(&plaintext)?)),
        CommentEventType::Delete | CommentEventType::Resolve | CommentEventType::Reopen => {
            if !plaintext.is_empty() {
                return Err(Error::InvalidLength);
            }
            Ok(None)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationContextV2 {
    pub workspace: Id,
    pub recipient_account: Id,
    pub encryption_generation: u32,
    pub signer: SignerV2,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationContentV2 {
    pub context: NotificationContextV2,
    pub sealed: HpkeCiphertext,
}

pub type NotificationV2 = Signed<NotificationContentV2>;

pub fn notification_hash_v2(notification: &NotificationV2) -> Hash {
    Hash(crate::suite::hash::sha384(&[&encode(&notification.tbs)]))
}

pub fn seal_notification_v2(
    context: NotificationContextV2,
    body: &NotificationBody,
    recipient: &KemPublicKey,
    sender_key: &signature::SigningKey,
) -> Result<NotificationV2, Error> {
    if body.excerpt.len() > crate::content::NOTIFICATION_EXCERPT {
        return Err(Error::InvalidLength);
    }
    let sealed = seal(
        &recipient.0,
        hpke_label::NOTIFICATION_V2,
        &context,
        &encode(body),
    )?;
    signed(
        sender_key,
        label::NOTIFICATION_V2,
        NotificationContentV2 { context, sealed },
    )
}

/// Verifies a v2 notification under its sender's key and opens it with the
/// recipient's account encryption key.
pub fn open_notification_v2(
    notification: &NotificationV2,
    signing_key: &SignaturePublicKey,
    account_key: &kem::DecapsulationKey,
) -> Result<NotificationBody, Error> {
    verify_signed(signing_key, label::NOTIFICATION_V2, notification)?;
    decode(&open(
        account_key,
        hpke_label::NOTIFICATION_V2,
        &notification.tbs.context,
        &notification.tbs.sealed,
    )?)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemberNameContextV2 {
    pub workspace: Id,
    pub workspace_key_id: Hash,
    pub account: Id,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberProfileContentV2 {
    pub workspace: Id,
    pub account: Id,
    pub revision: u64,
    pub signer: SignerV2,
    pub name: crate::federation::dag::EncryptedMetadataV2,
}

pub type MemberProfileV2 = Signed<MemberProfileContentV2>;

/// Encrypts member metadata (display name or attested address) under the v2
/// workspace metadata key.
#[allow(clippy::too_many_arguments)]
pub fn seal_member_metadata_v2(
    workspace: Id,
    workspace_key_id: Hash,
    account: Id,
    aead_label: AeadLabel,
    plaintext: &[u8],
    workspace_key: &[u8; 32],
    sender_certificate: &Hash,
    generation: u32,
) -> Result<crate::federation::dag::EncryptedMetadataV2, Error> {
    let meta_key = workspace_metadata_key_v2(
        workspace_key,
        &WorkspaceKeyContextId {
            workspace,
            workspace_key_id,
        },
    )?;
    let ctx = MemberNameContextV2 {
        workspace,
        workspace_key_id,
        account,
    };
    let ciphertext = encrypt_v2(
        meta_key.as_slice(),
        aead_label,
        &ctx,
        plaintext,
        sender_certificate,
        generation,
    )?;
    Ok(crate::federation::dag::EncryptedMetadataV2 {
        workspace_key_id,
        ciphertext,
    })
}

/// Decrypts v2 member metadata (display name or attested address) under the
/// workspace key identified by `metadata.workspace_key_id`.
pub fn open_member_metadata_v2(
    workspace: Id,
    account: Id,
    aead_label: AeadLabel,
    metadata: &crate::federation::dag::EncryptedMetadataV2,
    workspace_key: &[u8; 32],
) -> Result<Zeroizing<Vec<u8>>, Error> {
    let meta_key = workspace_metadata_key_v2(
        workspace_key,
        &WorkspaceKeyContextId {
            workspace,
            workspace_key_id: metadata.workspace_key_id,
        },
    )?;
    let ctx = MemberNameContextV2 {
        workspace,
        workspace_key_id: metadata.workspace_key_id,
        account,
    };
    decrypt_v2(meta_key.as_slice(), aead_label, &ctx, &metadata.ciphertext)
}

/// Unsigned ephemeral presence message for v2 content-addressed resource keys
/// (also used by cross-server Presence EDU relay).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresenceContextV2 {
    pub workspace: Id,
    pub resource: Id,
    pub resource_key_id: Hash,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresenceMessageV2 {
    pub context: PresenceContextV2,
    pub ciphertext: AeadCiphertext,
}

pub fn seal_presence_v2(
    context: PresenceContextV2,
    payload: &[u8],
    resource_key: &[u8; 32],
    sender_certificate: &Hash,
    generation: u32,
) -> Result<PresenceMessageV2, Error> {
    let key_ctx = ResourceKeyContextV2 {
        workspace: context.workspace,
        resource: context.resource,
        resource_key_id: context.resource_key_id,
    };
    let presence_key = derived_key_v2(resource_key, DerivedKey::Presence, &key_ctx)?;
    let ciphertext = encrypt_v2(
        presence_key.as_slice(),
        aead::PRESENCE_V2,
        &context,
        payload,
        sender_certificate,
        generation,
    )?;
    Ok(PresenceMessageV2 {
        context,
        ciphertext,
    })
}

pub fn open_presence_v2(
    message: &PresenceMessageV2,
    resource_key: &[u8; 32],
) -> Result<Zeroizing<Vec<u8>>, Error> {
    let key_ctx = ResourceKeyContextV2 {
        workspace: message.context.workspace,
        resource: message.context.resource,
        resource_key_id: message.context.resource_key_id,
    };
    let presence_key = derived_key_v2(resource_key, DerivedKey::Presence, &key_ctx)?;
    decrypt_v2(
        presence_key.as_slice(),
        aead::PRESENCE_V2,
        &message.context,
        &message.ciphertext,
    )
}
