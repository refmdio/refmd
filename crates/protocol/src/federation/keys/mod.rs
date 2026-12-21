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

mod audit;
mod codec;
mod content;
mod guest;

pub use audit::*;
pub use content::*;
pub use guest::*;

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
    let wrapped = wrap_resource_key_v2(
        workspace_key,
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
        previous_keys.push(chain_resource_key_v2(
            key,
            &chain_ctx,
            parent_key,
            author_certificate,
            chain_generation,
        )?);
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
            item.check_structure(sender)?;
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
        self.excerpts([index])?
            .into_iter()
            .next()
            .ok_or(Error::InvalidValue)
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
        self.item.check_structure(content.signer.certificate)?;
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
    /// Validates structural invariants shared by full batches and Merkle excerpts.
    pub fn check_structure(&self, sender: Hash) -> Result<(), Error> {
        if self.wrapped.sender_certificate != sender {
            return Err(Error::InvalidValue);
        }
        if self.key_parents.len() != self.previous_keys.len()
            || self.key_parents.len() > MAX_CHAINED_KEYS
            || !is_canonical_hash_list(&self.key_parents)
        {
            return Err(Error::InvalidValue);
        }
        for (parent, chained) in self.key_parents.iter().zip(self.previous_keys.iter()) {
            if *parent != chained.key_id || chained.ciphertext.sender_certificate != sender {
                return Err(Error::InvalidValue);
            }
        }
        Ok(())
    }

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

/// Wraps a single v2 resource key for a share link under `refmd.v2.link-key`.
#[allow(clippy::too_many_arguments)]
pub fn wrap_link_key_v2(
    workspace: Id,
    link: Id,
    wrapping_key: &[u8; 32],
    resource: Id,
    resource_key_id: Hash,
    key: &[u8; 32],
    sender_certificate: &Hash,
    generation: u32,
) -> Result<LinkKeyItemV2, Error> {
    let ctx = LinkKeyWrapContextV2 {
        workspace,
        link,
        resource,
        resource_key_id,
    };
    let wrapped = encrypt_v2(
        wrapping_key,
        aead::LINK_KEY_V2,
        &ctx,
        key,
        sender_certificate,
        generation,
    )?;
    Ok(LinkKeyItemV2 {
        resource,
        resource_key_id,
        wrapped,
    })
}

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
    let mut seen = std::collections::BTreeSet::new();
    let mut items = Vec::with_capacity(keys.len());
    for (resource, key_id, key) in keys {
        if !seen.insert((*resource, *key_id)) {
            return Err(Error::InvalidValue);
        }
        items.push(wrap_link_key_v2(
            workspace,
            link,
            wrapping_key,
            *resource,
            *key_id,
            key,
            &signer.certificate,
            generation,
        )?);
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

/// Verifies a `ScopedKeysDeliveryV2` against the account log (full active
/// sender certificate at `account_sequence`, active recipient device matching
/// `context.device`, and valid `SCOPED_KEYS_V2` signature).
pub fn accept_scoped_keys_delivery_v2<'a>(
    log: &'a crate::account::AccountLog,
    delivery: &ScopedKeysDeliveryV2,
) -> Result<&'a crate::account::DeviceCertificate, crate::sync::Rejection> {
    let content = &delivery.tbs;
    if content.context.account != log.account() {
        return Err(crate::sync::Rejection::Invalid);
    }
    if content.account_sequence > log.sequence() {
        return Err(crate::sync::Rejection::Pending);
    }
    let sender = log
        .certificate_at(&content.sender_certificate, content.account_sequence)
        .ok_or(crate::sync::Rejection::Forbidden)?;
    if !matches!(sender.kind, crate::account::DeviceKind::Full) {
        return Err(crate::sync::Rejection::Forbidden);
    }
    let recipient = log
        .valid_certificate(&content.context.device_certificate)
        .ok_or(crate::sync::Rejection::Forbidden)?;
    if recipient.device != content.context.device {
        return Err(crate::sync::Rejection::Invalid);
    }
    verify_signed(&sender.signing_key, label::SCOPED_KEYS_V2, delivery)
        .map_err(|_| crate::sync::Rejection::Invalid)?;
    Ok(sender)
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
