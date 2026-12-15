//! Content-Addressed Key DAG cryptographic operations (v2):
//! - Workspace key deliveries & multi-parent key chaining (including boundary
//!   chaining to legacy v1 keys without reusing v1 keys as v2 KDF/AEAD IKM)
//! - Resource key batches & Merkle excerpts (`ResourceKeyItemV2`)
//! - Share link & guest keys (`LinkKeysV2`, `GuestKeyDeliveryV2`, `GuestProfileV2`)
//! - Restricted device scoped keys (`ScopedKeysDeliveryV2`)
//! - Audit keys & entries (`AuditKeyDeliveryV2`, `AuditEntryV2`)
//! - Content objects (`UpdateBatchV2`, `SnapshotV2`, `AttachmentManifestV2`,
//!   `CommentEventV2`, `NotificationV2`, `MemberProfileV2`, `PresenceMessageV2`)

use zeroize::Zeroizing;

use super::dag::{
    ChainedKey, MAX_CHAINED_KEYS, ResourceKeyIdContext, SignerV2, WorkspaceKeyIdContext,
    is_canonical_hash_list, resource_key_id, workspace_key_id,
};
use crate::content::{
    AttachmentChunks, AuditRecord, CHUNK_SIZE, CommentBody, CommentEventType, Coverage,
    NotificationBody,
};
use crate::keys::{DerivedKey, KeyItemType, SymmetricKey, TreeLabels, to_key};
use crate::suite::{KemSuite, kem, signature};
use crate::wire::label::{
    AeadLabel, DerivationLabel, aead, derivation, hash as hash_label, hpke as hpke_label,
    signature as label,
};
use crate::wire::ops::{
    decrypt_v2, derive_key, encrypt_v2, hash, open, seal, signed, verify_signed,
};
use crate::wire::{
    AeadCiphertext, Decode, Encode, Error, Hash, HpkeCiphertext, Id, KemPublicKey, Reader,
    SignaturePublicKey, Signed, Writer, decode, encode,
};

const U16_MAX: u64 = 0xffff;

/// Merkle tree labels for v2 resource key batches.
pub const RESOURCE_KEY_TREE_V2: TreeLabels = TreeLabels {
    leaf: hash_label::RESOURCE_KEY_LEAF_V2,
    node: hash_label::RESOURCE_KEY_NODE_V2,
};

// ---- Derived keys (v2 namespace) ----

/// Context for deriving the workspace metadata key of a v2 workspace `key_id`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkspaceKeyContextId {
    pub workspace: Id,
    pub workspace_key_id: Hash,
}

/// Context for deriving resource-scoped keys from a v2 `resource_key_id`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResourceKeyContextV2 {
    pub workspace: Id,
    pub resource: Id,
    pub resource_key_id: Hash,
}

const fn derived_label_v2(kind: DerivedKey) -> DerivationLabel {
    match kind {
        DerivedKey::Content => derivation::CONTENT_KEY_V2,
        DerivedKey::Metadata => derivation::METADATA_KEY_V2,
        DerivedKey::Attachment => derivation::ATTACHMENT_KEY_V2,
        DerivedKey::Comment => derivation::COMMENT_KEY_V2,
        DerivedKey::Presence => derivation::PRESENCE_KEY_V2,
    }
}

/// Derives the workspace metadata key for a v2 `workspace_key_id`.
pub fn workspace_metadata_key_v2(
    workspace_key: &[u8],
    context: &WorkspaceKeyContextId,
) -> Result<SymmetricKey, Error> {
    derive_key(
        workspace_key,
        derivation::WORKSPACE_METADATA_KEY_V2,
        context,
    )
}

/// Derives one of the five resource keys from a v2 `resource_key_id`.
pub fn derived_key_v2(
    resource_key: &[u8],
    kind: DerivedKey,
    context: &ResourceKeyContextV2,
) -> Result<SymmetricKey, Error> {
    derive_key(resource_key, derived_label_v2(kind), context)
}

// ---- Workspace Key Delivery & Multi-Parent Chaining (v2) ----

/// `WorkspaceKeyContextV2`: HPKE info context bound to `workspace_key_id`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkspaceKeyContextV2 {
    pub workspace: Id,
    pub workspace_key_id: Hash,
    pub recipient_account: Id,
    pub encryption_generation: u32,
}

/// `WorkspaceKeyDeliveryContentV2`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceKeyDeliveryContentV2 {
    pub context: WorkspaceKeyContextV2,
    pub signer: SignerV2,
    pub sealed: HpkeCiphertext,
}

pub type WorkspaceKeyDeliveryV2 = Signed<WorkspaceKeyDeliveryContentV2>;

/// Seals a v2 workspace key to a member's account encryption key and signs the
/// delivery under `refmd.v2.workspace-key`.
pub fn deliver_workspace_key_v2(
    context: WorkspaceKeyContextV2,
    workspace_key: &[u8; 32],
    recipient: &KemPublicKey,
    signer: SignerV2,
    sender_key: &signature::SigningKey,
) -> Result<WorkspaceKeyDeliveryV2, Error> {
    let sealed = seal(
        &recipient.0,
        hpke_label::WORKSPACE_KEY_V2,
        &context,
        workspace_key,
    )?;
    signed(
        sender_key,
        label::WORKSPACE_KEY_V2,
        WorkspaceKeyDeliveryContentV2 {
            context,
            signer,
            sealed,
        },
    )
}

/// Verifies and opens a v2 workspace key delivery, checking that the decrypted
/// key matches `key_id_context` (binding `auth_parents`, `key_parents`,
/// `author_certificate`, and `key`).
pub fn open_workspace_key_v2(
    delivery: &WorkspaceKeyDeliveryV2,
    expected: &WorkspaceKeyContextV2,
    key_id_context: &WorkspaceKeyIdContext,
    sender_signing_key: &SignaturePublicKey,
    account_encryption_key: &kem::DecapsulationKey,
) -> Result<SymmetricKey, Error> {
    if delivery.tbs.context != *expected {
        return Err(Error::InvalidValue);
    }
    verify_signed(sender_signing_key, label::WORKSPACE_KEY_V2, delivery)?;
    let plaintext = open(
        account_encryption_key,
        hpke_label::WORKSPACE_KEY_V2,
        expected,
        &delivery.tbs.sealed,
    )?;
    let key = to_key(&plaintext)?;
    if workspace_key_id(key_id_context, &key) != expected.workspace_key_id {
        return Err(Error::InvalidValue);
    }
    Ok(key)
}

/// AAD context for chaining one parent workspace key under a new v2 workspace
/// key (`refmd.v2.key-chain`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkspaceKeyChainContextV2 {
    pub workspace: Id,
    pub new_key_id: Hash,
    pub parent_key_id: Hash,
}

/// Encrypts a parent workspace key (v2 or boundary legacy v1) under `new_key`.
pub fn chain_workspace_key_v2(
    new_key: &[u8; 32],
    context: &WorkspaceKeyChainContextV2,
    parent_key: &[u8; 32],
    sender_certificate: &Hash,
    generation: u32,
) -> Result<ChainedKey, Error> {
    let ciphertext = encrypt_v2(
        new_key,
        aead::KEY_CHAIN_V2,
        context,
        parent_key,
        sender_certificate,
        generation,
    )?;
    Ok(ChainedKey {
        key_id: context.parent_key_id,
        ciphertext,
    })
}

/// Recovers a parent workspace key from a v2 `ChainedKey`. Callers MUST verify
/// the recovered key against the parent node's committed `key_id` (or v1
/// `workspace_key_check` for a legacy boundary parent) to detect poisoned
/// merges.
pub fn unchain_workspace_key_v2(
    new_key: &[u8; 32],
    context: &WorkspaceKeyChainContextV2,
    chained: &ChainedKey,
) -> Result<SymmetricKey, Error> {
    if chained.key_id != context.parent_key_id {
        return Err(Error::InvalidValue);
    }
    to_key(&decrypt_v2(
        new_key,
        aead::KEY_CHAIN_V2,
        context,
        &chained.ciphertext,
    )?)
}

// ---- Resource Key DAG Batches & Merkle Excerpts (v2) ----

/// AAD context for wrapping a v2 resource key under a v2 workspace key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResourceKeyWrapContextV2 {
    pub workspace: Id,
    pub resource: Id,
    pub workspace_key_id: Hash,
    pub resource_key_id: Hash,
}

/// AAD context for chaining a parent resource key under a successor resource
/// key (`refmd.v2.resource-key-chain`, bound to `resource` to block
/// cross-resource chaining).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResourceKeyChainContextV2 {
    pub workspace: Id,
    pub resource: Id,
    pub new_key_id: Hash,
    pub parent_key_id: Hash,
}

/// `ResourceKeyItemV2`: one content-addressed node in a resource's key DAG.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceKeyItemV2 {
    pub resource: Id,
    pub key_id: Hash,
    pub key_parents: Vec<Hash>,
    pub wrapped: AeadCiphertext,
    pub previous_keys: Vec<ChainedKey>,
}

/// `ResourceKeyBatchContentV2`: signed header binding `workspace_key_id` and
/// the Merkle root of `ResourceKeyItemV2` entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceKeyBatchContentV2 {
    pub workspace: Id,
    pub workspace_key_id: Hash,
    pub signer: SignerV2,
    pub item_count: u32,
    pub items: Hash,
}

pub type ResourceKeyBatchV2 = Signed<ResourceKeyBatchContentV2>;

/// `ResourceKeysV2`: a batch with all its items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceKeysV2 {
    pub batch: ResourceKeyBatchV2,
    pub items: Vec<ResourceKeyItemV2>,
}

/// `ResourceKeyExcerptV2`: one item of a v2 batch with its Merkle inclusion
/// proof (used for share-link guests).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceKeyExcerptV2 {
    pub batch: ResourceKeyBatchV2,
    pub index: u32,
    pub item: ResourceKeyItemV2,
    pub path: Vec<Hash>,
}

/// Wraps a single resource key under a v2 workspace key and computes its
/// cryptographically acyclic `resource_key_id`.
#[allow(clippy::too_many_arguments)]
pub fn build_resource_key_item_v2(
    workspace: Id,
    resource: Id,
    workspace_key_id: Hash,
    workspace_key: &[u8; 32],
    key: &[u8; 32],
    parents: &[(Hash, &[u8; 32])],
    author_certificate: &Hash,
    wrap_generation: u32,
    chain_generation: u32,
) -> Result<ResourceKeyItemV2, Error> {
    let mut key_parents: Vec<Hash> = parents.iter().map(|(id, _)| *id).collect();
    key_parents.sort();
    key_parents.dedup();
    if key_parents.len() != parents.len() || key_parents.len() > MAX_CHAINED_KEYS {
        return Err(Error::InvalidValue);
    }
    let id_ctx = ResourceKeyIdContext {
        workspace,
        resource,
        workspace_key_id,
        key_parents: key_parents.clone(),
        author_certificate: *author_certificate,
    };
    let key_id = resource_key_id(&id_ctx, key);
    let wrap_ctx = ResourceKeyWrapContextV2 {
        workspace,
        resource,
        workspace_key_id,
        resource_key_id: key_id,
    };
    let wrapped = encrypt_v2(
        workspace_key,
        aead::RESOURCE_KEY_V2,
        &wrap_ctx,
        key,
        author_certificate,
        wrap_generation,
    )?;

    let mut previous_keys = Vec::with_capacity(key_parents.len());
    for parent_id in &key_parents {
        let (_, parent_key) = parents
            .iter()
            .find(|(id, _)| id == parent_id)
            .ok_or(Error::InvalidValue)?;
        let chain_ctx = ResourceKeyChainContextV2 {
            workspace,
            resource,
            new_key_id: key_id,
            parent_key_id: *parent_id,
        };
        let ct = encrypt_v2(
            key,
            aead::RESOURCE_KEY_CHAIN_V2,
            &chain_ctx,
            *parent_key,
            author_certificate,
            chain_generation,
        )?;
        previous_keys.push(ChainedKey {
            key_id: *parent_id,
            ciphertext: ct,
        });
    }

    Ok(ResourceKeyItemV2 {
        resource,
        key_id,
        key_parents,
        wrapped,
        previous_keys,
    })
}

/// Computes the Merkle root of v2 resource key items.
#[cfg_attr(
    hax,
    hax_lib::proverif::replace_body(
        "refmd_protocol__wire__types__Hash__Hash(crypto__hash(refmd__labeled(refmd__resource_key_tree_v2, items)))"
    )
)]
pub fn items_root_v2(items: &[ResourceKeyItemV2]) -> Result<Hash, Error> {
    if items.is_empty() {
        return Err(Error::InvalidLength);
    }
    let leaves: Vec<Hash> = items
        .iter()
        .map(|item| RESOURCE_KEY_TREE_V2.leaf(item))
        .collect();
    Ok(RESOURCE_KEY_TREE_V2.root(&leaves))
}

#[cfg_attr(
    hax,
    hax_lib::proverif::replace_body("refmd__tree_includes_v2(item, root)")
)]
fn verify_excerpt_path_v2(
    root: &Hash,
    item: &ResourceKeyItemV2,
    index: u32,
    count: u32,
    path: &[Hash],
) -> bool {
    let leaf = RESOURCE_KEY_TREE_V2.leaf(item);
    RESOURCE_KEY_TREE_V2.verify(&leaf, u64::from(index), u64::from(count), path, root)
}

impl ResourceKeysV2 {
    /// Signs a batch of already-built v2 resource key items.
    pub fn sign(
        workspace: Id,
        workspace_key_id: Hash,
        signer: SignerV2,
        items: Vec<ResourceKeyItemV2>,
        sender_key: &signature::SigningKey,
    ) -> Result<Self, Error> {
        let root = items_root_v2(&items)?;
        let content = ResourceKeyBatchContentV2 {
            workspace,
            workspace_key_id,
            signer,
            item_count: u32::try_from(items.len()).map_err(|_| Error::InvalidLength)?,
            items: root,
        };
        let batch = signed(sender_key, label::RESOURCE_KEY_V2, content)?;
        let keys = Self { batch, items };
        keys.check_structure()?;
        Ok(keys)
    }

    /// Structural invariants (matching sender certificates, Merkle root, unique
    /// resources per batch, canonical `key_parents == previous_keys`).
    pub fn check_structure(&self) -> Result<(), Error> {
        let content = &self.batch.tbs;
        if self.items.is_empty() || self.items.len() != content.item_count as usize {
            return Err(Error::InvalidLength);
        }
        let sender = content.signer.certificate;
        let mut seen = std::collections::BTreeSet::new();
        for item in &self.items {
            if !seen.insert(item.resource) {
                return Err(Error::InvalidValue);
            }
            if item.wrapped.sender_certificate != sender {
                return Err(Error::InvalidValue);
            }
            if item.key_parents.len() != item.previous_keys.len()
                || item.key_parents.len() > MAX_CHAINED_KEYS
                || !is_canonical_hash_list(&item.key_parents)
            {
                return Err(Error::InvalidValue);
            }
            for (parent, chained) in item.key_parents.iter().zip(item.previous_keys.iter()) {
                if *parent != chained.key_id || chained.ciphertext.sender_certificate != sender {
                    return Err(Error::InvalidValue);
                }
            }
        }
        if items_root_v2(&self.items)? != content.items {
            return Err(Error::InvalidValue);
        }
        Ok(())
    }

    /// Verifies the batch signature and structure.
    pub fn verify(&self, sender_signing_key: &SignaturePublicKey) -> Result<(), Error> {
        self.check_structure()?;
        verify_signed(sender_signing_key, label::RESOURCE_KEY_V2, &self.batch)
    }

    /// Produces a Merkle excerpt for item at `index`.
    pub fn excerpt(&self, index: usize) -> Result<ResourceKeyExcerptV2, Error> {
        let item = self.items.get(index).ok_or(Error::InvalidValue)?.clone();
        let leaves: Vec<Hash> = self
            .items
            .iter()
            .map(|entry| RESOURCE_KEY_TREE_V2.leaf(entry))
            .collect();
        let path = RESOURCE_KEY_TREE_V2.path(&leaves, index);
        Ok(ResourceKeyExcerptV2 {
            batch: self.batch.clone(),
            index: u32::try_from(index).map_err(|_| Error::InvalidLength)?,
            item,
            path,
        })
    }

    /// Produces Merkle excerpts for all `indices`, hashing leaves and building
    /// the Merkle tree only once ($O(N)$ instead of $O(M \cdot N)$).
    pub fn excerpts(
        &self,
        indices: impl IntoIterator<Item = usize>,
    ) -> Result<Vec<ResourceKeyExcerptV2>, Error> {
        if self.items.is_empty() {
            return Err(Error::InvalidLength);
        }
        let leaves: Vec<Hash> = self
            .items
            .iter()
            .map(|entry| RESOURCE_KEY_TREE_V2.leaf(entry))
            .collect();
        let tree = RESOURCE_KEY_TREE_V2.tree(&leaves);
        let mut out = Vec::new();
        for index in indices {
            let item = self.items.get(index).ok_or(Error::InvalidValue)?.clone();
            out.push(ResourceKeyExcerptV2 {
                batch: self.batch.clone(),
                index: u32::try_from(index).map_err(|_| Error::InvalidLength)?,
                item,
                path: tree.path(index),
            });
        }
        Ok(out)
    }
}

impl ResourceKeyExcerptV2 {
    /// Verifies the batch signature, sender certificate match, and Merkle
    /// inclusion proof.
    pub fn verify(&self, sender_signing_key: &SignaturePublicKey) -> Result<(), Error> {
        let content = &self.batch.tbs;
        if self.item.wrapped.sender_certificate != content.signer.certificate {
            return Err(Error::InvalidValue);
        }
        if self.item.key_parents.len() != self.item.previous_keys.len()
            || self.item.key_parents.len() > MAX_CHAINED_KEYS
            || !is_canonical_hash_list(&self.item.key_parents)
        {
            return Err(Error::InvalidValue);
        }
        for (parent, chained) in self
            .item
            .key_parents
            .iter()
            .zip(self.item.previous_keys.iter())
        {
            if *parent != chained.key_id
                || chained.ciphertext.sender_certificate != content.signer.certificate
            {
                return Err(Error::InvalidValue);
            }
        }
        if !verify_excerpt_path_v2(
            &content.items,
            &self.item,
            self.index,
            content.item_count,
            &self.path,
        ) {
            return Err(Error::InvalidValue);
        }
        verify_signed(sender_signing_key, label::RESOURCE_KEY_V2, &self.batch)
    }
}

impl ResourceKeyItemV2 {
    /// Unwraps this resource key under `workspace_key` and verifies it matches
    /// the committed `resource_key_id`.
    pub fn unwrap_key(
        &self,
        workspace: Id,
        workspace_key_id: Hash,
        workspace_key: &[u8; 32],
        author_certificate: &Hash,
    ) -> Result<SymmetricKey, Error> {
        if self.wrapped.sender_certificate != *author_certificate {
            return Err(Error::InvalidValue);
        }
        let wrap_ctx = ResourceKeyWrapContextV2 {
            workspace,
            resource: self.resource,
            workspace_key_id,
            resource_key_id: self.key_id,
        };
        let key = to_key(&decrypt_v2(
            workspace_key,
            aead::RESOURCE_KEY_V2,
            &wrap_ctx,
            &self.wrapped,
        )?)?;
        let id_ctx = ResourceKeyIdContext {
            workspace,
            resource: self.resource,
            workspace_key_id,
            key_parents: self.key_parents.clone(),
            author_certificate: *author_certificate,
        };
        if resource_key_id(&id_ctx, &key) != self.key_id {
            return Err(Error::InvalidValue);
        }
        Ok(key)
    }

    /// Recovers one parent resource key from `previous_keys`.
    pub fn unchain_parent(
        &self,
        workspace: Id,
        key: &[u8; 32],
        parent_key_id: Hash,
    ) -> Result<SymmetricKey, Error> {
        let chained = self
            .previous_keys
            .iter()
            .find(|c| c.key_id == parent_key_id)
            .ok_or(Error::InvalidValue)?;
        let ctx = ResourceKeyChainContextV2 {
            workspace,
            resource: self.resource,
            new_key_id: self.key_id,
            parent_key_id,
        };
        unchain_resource_key_v2(key, &ctx, chained)
    }
}

/// Wraps a v2 resource key under a v2 workspace key (`refmd.v2.resource-key`).
pub fn wrap_resource_key_v2(
    workspace_key: &[u8; 32],
    context: &ResourceKeyWrapContextV2,
    resource_key: &[u8; 32],
    sender_certificate: &Hash,
    generation: u32,
) -> Result<AeadCiphertext, Error> {
    encrypt_v2(
        workspace_key,
        aead::RESOURCE_KEY_V2,
        context,
        resource_key,
        sender_certificate,
        generation,
    )
}

/// Chains a parent resource key under a successor v2 resource key
/// (`refmd.v2.resource-key-chain`, bound to `resource`).
pub fn chain_resource_key_v2(
    new_key: &[u8; 32],
    context: &ResourceKeyChainContextV2,
    parent_key: &[u8; 32],
    sender_certificate: &Hash,
    generation: u32,
) -> Result<ChainedKey, Error> {
    let ciphertext = encrypt_v2(
        new_key,
        aead::RESOURCE_KEY_CHAIN_V2,
        context,
        parent_key,
        sender_certificate,
        generation,
    )?;
    Ok(ChainedKey {
        key_id: context.parent_key_id,
        ciphertext,
    })
}

/// Recovers a parent workspace key from a v2 `ChainedKey` and verifies both
/// the sender certificate and the recovered key's committed `workspace_key_id`.
pub fn unchain_workspace_key_v2_verified(
    new_key: &[u8; 32],
    context: &WorkspaceKeyChainContextV2,
    chained: &ChainedKey,
    expected_sender_certificate: &Hash,
    parent_id_context: &WorkspaceKeyIdContext,
) -> Result<SymmetricKey, Error> {
    if chained.ciphertext.sender_certificate != *expected_sender_certificate {
        return Err(Error::InvalidValue);
    }
    let parent_key = unchain_workspace_key_v2(new_key, context, chained)?;
    if workspace_key_id(parent_id_context, &parent_key) != context.parent_key_id {
        return Err(Error::InvalidValue);
    }
    Ok(parent_key)
}

/// Recovers a parent resource key from a `ChainedKey` under
/// `refmd.v2.resource-key-chain`.
pub fn unchain_resource_key_v2(
    new_key: &[u8; 32],
    context: &ResourceKeyChainContextV2,
    chained: &ChainedKey,
) -> Result<SymmetricKey, Error> {
    if chained.key_id != context.parent_key_id {
        return Err(Error::InvalidValue);
    }
    to_key(&decrypt_v2(
        new_key,
        aead::RESOURCE_KEY_CHAIN_V2,
        context,
        &chained.ciphertext,
    )?)
}

/// Recovers a parent resource key from a `ChainedKey` and verifies both the
/// sender certificate and the recovered key's committed `resource_key_id`.
pub fn unchain_resource_key_v2_verified(
    new_key: &[u8; 32],
    context: &ResourceKeyChainContextV2,
    chained: &ChainedKey,
    expected_sender_certificate: &Hash,
    parent_id_context: &ResourceKeyIdContext,
) -> Result<SymmetricKey, Error> {
    if chained.ciphertext.sender_certificate != *expected_sender_certificate {
        return Err(Error::InvalidValue);
    }
    let parent_key = unchain_resource_key_v2(new_key, context, chained)?;
    if resource_key_id(parent_id_context, &parent_key) != context.parent_key_id {
        return Err(Error::InvalidValue);
    }
    Ok(parent_key)
}

// ---- Share Links & Guests (v2, AAD binds `link: Id`) ----

/// AAD context for wrapping a v2 resource key under a share link's wrapping
/// key (includes `link: Id` to prevent cross-link substitution).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkKeyWrapContextV2 {
    pub workspace: Id,
    pub link: Id,
    pub resource: Id,
    pub resource_key_id: Hash,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkKeyItemV2 {
    pub resource: Id,
    pub resource_key_id: Hash,
    pub wrapped: AeadCiphertext,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkKeysContentV2 {
    pub workspace: Id,
    pub link: Id,
    pub signer: SignerV2,
    pub items: Vec<LinkKeyItemV2>,
}

pub type LinkKeysV2 = Signed<LinkKeysContentV2>;

/// Wraps one or more v2 resource keys for a share link.
pub fn wrap_link_keys_v2(
    workspace: Id,
    link: Id,
    wrapping_key: &[u8; 32],
    keys: &[(Id, Hash, &[u8; 32])],
    signer: SignerV2,
    sender_key: &signature::SigningKey,
    generation: u32,
) -> Result<LinkKeysV2, Error> {
    if keys.is_empty() {
        return Err(Error::InvalidLength);
    }
    let mut items = Vec::with_capacity(keys.len());
    for (resource, key_id, key) in keys {
        let ctx = LinkKeyWrapContextV2 {
            workspace,
            link,
            resource: *resource,
            resource_key_id: *key_id,
        };
        let wrapped = encrypt_v2(
            wrapping_key,
            aead::LINK_KEY_V2,
            &ctx,
            *key,
            &signer.certificate,
            generation,
        )?;
        items.push(LinkKeyItemV2 {
            resource: *resource,
            resource_key_id: *key_id,
            wrapped,
        });
    }
    signed(
        sender_key,
        label::LINK_KEY_V2,
        LinkKeysContentV2 {
            workspace,
            link,
            signer,
            items,
        },
    )
}

/// Unwraps a v2 link key item under the share link's `wrapping_key` and
/// optionally verifies the key against its committed `ResourceKeyIdContext`.
pub fn unwrap_link_key_v2(
    workspace: Id,
    link: Id,
    item: &LinkKeyItemV2,
    wrapping_key: &[u8; 32],
) -> Result<SymmetricKey, Error> {
    let ctx = LinkKeyWrapContextV2 {
        workspace,
        link,
        resource: item.resource,
        resource_key_id: item.resource_key_id,
    };
    to_key(&decrypt_v2(
        wrapping_key,
        aead::LINK_KEY_V2,
        &ctx,
        &item.wrapped,
    )?)
}

/// Unwraps a v2 link key item and verifies it matches the committed
/// `resource_key_id` (blocking compromised share-holder equivocation).
pub fn unwrap_link_key_v2_verified(
    workspace: Id,
    link: Id,
    item: &LinkKeyItemV2,
    wrapping_key: &[u8; 32],
    key_id_context: &ResourceKeyIdContext,
) -> Result<SymmetricKey, Error> {
    let key = unwrap_link_key_v2(workspace, link, item, wrapping_key)?;
    if resource_key_id(key_id_context, &key) != item.resource_key_id {
        return Err(Error::InvalidValue);
    }
    Ok(key)
}

#[derive(Clone, PartialEq, Eq)]
pub struct GuestKeyItemV2 {
    pub resource: Id,
    pub resource_key_id: Hash,
    pub key: Zeroizing<[u8; 32]>,
}

impl core::fmt::Debug for GuestKeyItemV2 {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("GuestKeyItemV2")
            .field("resource", &self.resource)
            .field("resource_key_id", &self.resource_key_id)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestKeysV2 {
    pub items: Vec<GuestKeyItemV2>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestKeyContextV2 {
    pub workspace: Id,
    pub link: Id,
    pub guest_certificate: Hash,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestKeyDeliveryContentV2 {
    pub context: GuestKeyContextV2,
    pub signer: SignerV2,
    pub sealed: HpkeCiphertext,
}

pub type GuestKeyDeliveryV2 = Signed<GuestKeyDeliveryContentV2>;

pub fn deliver_guest_keys_v2(
    context: GuestKeyContextV2,
    keys: &GuestKeysV2,
    guest_encryption_key: &KemPublicKey,
    signer: SignerV2,
    sender_key: &signature::SigningKey,
) -> Result<GuestKeyDeliveryV2, Error> {
    #[cfg(not(hax))]
    if keys.items.is_empty() {
        return Err(Error::InvalidLength);
    }
    let plaintext = Zeroizing::new(encode(keys));
    let sealed = seal(
        &guest_encryption_key.0,
        hpke_label::GUEST_KEY_V2,
        &context,
        &plaintext,
    )?;
    signed(
        sender_key,
        label::GUEST_KEY_V2,
        GuestKeyDeliveryContentV2 {
            context,
            signer,
            sealed,
        },
    )
}

pub fn open_guest_delivery_v2(
    delivery: &GuestKeyDeliveryV2,
    expected: &GuestKeyContextV2,
    sender_signing_key: &SignaturePublicKey,
    guest_decapsulation_key: &kem::DecapsulationKey,
) -> Result<GuestKeysV2, Error> {
    if delivery.tbs.context != *expected {
        return Err(Error::InvalidValue);
    }
    verify_signed(sender_signing_key, label::GUEST_KEY_V2, delivery)?;
    let plaintext = open(
        guest_decapsulation_key,
        hpke_label::GUEST_KEY_V2,
        expected,
        &delivery.tbs.sealed,
    )?;
    decode(&plaintext)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestProfileContentV2 {
    pub workspace: Id,
    pub resource: Id,
    pub resource_key_id: Hash,
    pub signer: SignerV2,
    pub display_name: AeadCiphertext,
}

pub type GuestProfileV2 = Signed<GuestProfileContentV2>;

/// Seals a guest's display name for a v2 resource key and signs the profile.
#[allow(clippy::too_many_arguments)]
pub fn seal_guest_profile_v2(
    workspace: Id,
    resource: Id,
    resource_key_id: Hash,
    signer: SignerV2,
    display_name: &str,
    resource_key: &[u8; 32],
    generation: u32,
    guest_signing_key: &signature::SigningKey,
) -> Result<GuestProfileV2, Error> {
    let key_ctx = ResourceKeyContextV2 {
        workspace,
        resource,
        resource_key_id,
    };
    let metadata_key = derived_key_v2(resource_key, DerivedKey::Metadata, &key_ctx)?;
    let display_name = encrypt_v2(
        metadata_key.as_slice(),
        aead::GUEST_DISPLAY_NAME_V2,
        &key_ctx,
        display_name.as_bytes(),
        &signer.certificate,
        generation,
    )?;
    signed(
        guest_signing_key,
        label::GUEST_PROFILE_V2,
        GuestProfileContentV2 {
            workspace,
            resource,
            resource_key_id,
            signer,
            display_name,
        },
    )
}

/// Verifies a v2 guest profile under the guest's certificate signing key and
/// decrypts its display name.
pub fn open_guest_profile_v2(
    profile: &GuestProfileV2,
    guest_signing_key: &SignaturePublicKey,
    resource_key: &[u8; 32],
) -> Result<String, Error> {
    let content = &profile.tbs;
    if content.display_name.sender_certificate != content.signer.certificate {
        return Err(Error::InvalidValue);
    }
    verify_signed(guest_signing_key, label::GUEST_PROFILE_V2, profile)?;
    let key_ctx = ResourceKeyContextV2 {
        workspace: content.workspace,
        resource: content.resource,
        resource_key_id: content.resource_key_id,
    };
    let metadata_key = derived_key_v2(resource_key, DerivedKey::Metadata, &key_ctx)?;
    let plaintext = decrypt_v2(
        metadata_key.as_slice(),
        aead::GUEST_DISPLAY_NAME_V2,
        &key_ctx,
        &content.display_name,
    )?;
    String::from_utf8(plaintext.to_vec()).map_err(|_| Error::InvalidValue)
}

// ---- Restricted Device Scoped Keys (v2, explicit `workspace` + `key_id`) ----

#[derive(Clone, PartialEq, Eq)]
pub struct KeyItemV2 {
    pub kind: KeyItemType,
    pub workspace: Id,
    pub resource: Option<Id>,
    pub key_id: Hash,
    pub key: Zeroizing<[u8; 32]>,
}

impl core::fmt::Debug for KeyItemV2 {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("KeyItemV2")
            .field("kind", &self.kind)
            .field("workspace", &self.workspace)
            .field("resource", &self.resource)
            .field("key_id", &self.key_id)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopedKeysV2 {
    pub items: Vec<KeyItemV2>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScopedKeysContextV2 {
    pub account: Id,
    pub device: Id,
    pub device_certificate: Hash,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopedKeysDeliveryContentV2 {
    pub context: ScopedKeysContextV2,
    pub sender_certificate: Hash,
    pub account_sequence: u64,
    pub sealed: HpkeCiphertext,
}

pub type ScopedKeysDeliveryV2 = Signed<ScopedKeysDeliveryContentV2>;

pub fn deliver_scoped_keys_v2(
    context: ScopedKeysContextV2,
    keys: &ScopedKeysV2,
    device_encryption_key: &KemPublicKey,
    sender_certificate: Hash,
    account_sequence: u64,
    sender_key: &signature::SigningKey,
) -> Result<ScopedKeysDeliveryV2, Error> {
    #[cfg(not(hax))]
    if keys.items.is_empty() {
        return Err(Error::InvalidLength);
    }
    let plaintext = Zeroizing::new(encode(keys));
    let sealed = seal(
        &device_encryption_key.0,
        hpke_label::SCOPED_KEYS_V2,
        &context,
        &plaintext,
    )?;
    signed(
        sender_key,
        label::SCOPED_KEYS_V2,
        ScopedKeysDeliveryContentV2 {
            context,
            sender_certificate,
            account_sequence,
            sealed,
        },
    )
}

pub fn open_scoped_keys_v2(
    delivery: &ScopedKeysDeliveryV2,
    expected: &ScopedKeysContextV2,
    sender_signing_key: &SignaturePublicKey,
    device_decapsulation_key: &kem::DecapsulationKey,
) -> Result<ScopedKeysV2, Error> {
    if delivery.tbs.context == *expected {
        verify_signed(sender_signing_key, label::SCOPED_KEYS_V2, delivery)?;
        let plaintext = open(
            device_decapsulation_key,
            hpke_label::SCOPED_KEYS_V2,
            expected,
            &delivery.tbs.sealed,
        )?;
        decode(&plaintext)
    } else {
        Err(Error::InvalidValue)
    }
}

// ---- Audit Key Delivery & Audit Entry (v2, content-addressed `audit_key_id`) ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuditKeyContextV2 {
    pub workspace: Id,
    pub audit_key_id: Hash,
    pub recipient_account: Id,
    pub encryption_generation: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditKeyDeliveryContentV2 {
    pub context: AuditKeyContextV2,
    pub signer: SignerV2,
    pub sealed: HpkeCiphertext,
}

pub type AuditKeyDeliveryV2 = Signed<AuditKeyDeliveryContentV2>;

/// Seals an audit key seed to a member's account encryption key (v2).
pub fn deliver_audit_key_v2(
    context: AuditKeyContextV2,
    audit_seed: &[u8; kem::SEED_LEN],
    account_encryption_key: &KemPublicKey,
    signer: SignerV2,
    sender_key: &signature::SigningKey,
) -> Result<AuditKeyDeliveryV2, Error> {
    let sealed = seal(
        &account_encryption_key.0,
        hpke_label::AUDIT_KEY_V2,
        &context,
        audit_seed,
    )?;
    signed(
        sender_key,
        label::AUDIT_KEY_V2,
        AuditKeyDeliveryContentV2 {
            context,
            signer,
            sealed,
        },
    )
}

/// Verifies and opens a v2 audit key delivery, confirming the derived public
/// key matches `recorded`.
pub fn open_audit_key_v2(
    delivery: &AuditKeyDeliveryV2,
    expected: &AuditKeyContextV2,
    recorded: &KemPublicKey,
    sender_signing_key: &SignaturePublicKey,
    account_encryption_key: &kem::DecapsulationKey,
) -> Result<kem::DecapsulationKey, Error> {
    if delivery.tbs.context != *expected {
        return Err(Error::InvalidValue);
    }
    verify_signed(sender_signing_key, label::AUDIT_KEY_V2, delivery)?;
    let seed = open(
        account_encryption_key,
        hpke_label::AUDIT_KEY_V2,
        expected,
        &delivery.tbs.sealed,
    )?;
    let key = kem::DecapsulationKey::from_seed(KemSuite::MlKem1024HkdfSha384Aes256Gcm, &seed)?;
    if key.encapsulation_key() == recorded.0 {
        Ok(key)
    } else {
        Err(Error::InvalidValue)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditContextV2 {
    pub workspace: Id,
    pub audit_key_id: Hash,
    pub signer: SignerV2,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditEntryContentV2 {
    pub context: AuditContextV2,
    pub sealed: HpkeCiphertext,
}

pub type AuditEntryV2 = Signed<AuditEntryContentV2>;

/// Seals an audit record under the v2 workspace audit public key.
pub fn seal_audit_entry_v2(
    context: AuditContextV2,
    record: &AuditRecord,
    audit_key: &KemPublicKey,
    sender_key: &signature::SigningKey,
) -> Result<AuditEntryV2, Error> {
    let sealed = seal(
        &audit_key.0,
        hpke_label::AUDIT_ENTRY_V2,
        &context,
        &encode(record),
    )?;
    signed(
        sender_key,
        label::AUDIT_ENTRY_V2,
        AuditEntryContentV2 { context, sealed },
    )
}

/// Verifies a v2 audit entry under its signer's key and decrypts its record.
pub fn open_audit_entry_v2(
    entry: &AuditEntryV2,
    signing_key: &SignaturePublicKey,
    audit_key: &kem::DecapsulationKey,
) -> Result<AuditRecord, Error> {
    verify_signed(signing_key, label::AUDIT_ENTRY_V2, entry)?;
    decode(&open(
        audit_key,
        hpke_label::AUDIT_ENTRY_V2,
        &entry.tbs.context,
        &entry.tbs.sealed,
    )?)
}

// ---- Content Objects (v2, bound to `resource_key_id: Hash`) ----

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentHeaderV2 {
    pub workspace: Id,
    pub resource: Id,
    pub resource_key_id: Hash,
    pub signer: SignerV2,
    pub sequence: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateBatchContentV2 {
    pub header: ContentHeaderV2,
    pub ciphertext: AeadCiphertext,
}

pub type UpdateBatchV2 = Signed<UpdateBatchContentV2>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotContentV2 {
    pub header: ContentHeaderV2,
    pub covers: Vec<Coverage>,
    pub ciphertext: AeadCiphertext,
}

pub type SnapshotV2 = Signed<SnapshotContentV2>;

/// Seals and signs a v2 update batch under `refmd.v2.content-key` +
/// `refmd.v2.sender-key` + `refmd.v2.update-batch`.
pub fn seal_update_batch_v2(
    header: ContentHeaderV2,
    updates: &[u8],
    resource_key: &[u8; 32],
    sender_key: &signature::SigningKey,
    generation: u32,
) -> Result<UpdateBatchV2, Error> {
    #[cfg(not(hax))]
    if updates.is_empty() {
        return Err(Error::InvalidLength);
    }
    let ctx = ResourceKeyContextV2 {
        workspace: header.workspace,
        resource: header.resource,
        resource_key_id: header.resource_key_id,
    };
    let content_key = derived_key_v2(resource_key, DerivedKey::Content, &ctx)?;
    let ciphertext = encrypt_v2(
        content_key.as_slice(),
        aead::UPDATE_BATCH_V2,
        &header,
        updates,
        &header.signer.certificate,
        generation,
    )?;
    signed(
        sender_key,
        label::UPDATE_BATCH_V2,
        UpdateBatchContentV2 { header, ciphertext },
    )
}

/// Verifies and opens a v2 update batch.
pub fn open_update_batch_v2(
    batch: &UpdateBatchV2,
    sender_signing_key: &SignaturePublicKey,
    resource_key: &[u8; 32],
) -> Result<Zeroizing<Vec<u8>>, Error> {
    let header = &batch.tbs.header;
    if batch.tbs.ciphertext.sender_certificate == header.signer.certificate {
        verify_signed(sender_signing_key, label::UPDATE_BATCH_V2, batch)?;
        let ctx = ResourceKeyContextV2 {
            workspace: header.workspace,
            resource: header.resource,
            resource_key_id: header.resource_key_id,
        };
        let content_key = derived_key_v2(resource_key, DerivedKey::Content, &ctx)?;
        decrypt_v2(
            content_key.as_slice(),
            aead::UPDATE_BATCH_V2,
            header,
            &batch.tbs.ciphertext,
        )
    } else {
        Err(Error::InvalidValue)
    }
}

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
    pub name: super::dag::EncryptedMetadataV2,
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
) -> Result<super::dag::EncryptedMetadataV2, Error> {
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
    Ok(super::dag::EncryptedMetadataV2 {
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
    metadata: &super::dag::EncryptedMetadataV2,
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
            name: super::dag::EncryptedMetadataV2::decode(reader)?,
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
