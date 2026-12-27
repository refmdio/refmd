//! Resource key batches (key hierarchy, section 5.2; wire format, section
//! 7.2).

use std::collections::BTreeSet;

use super::derived::{ResourceVersion, resource_key_check};
#[cfg(any(test, feature = "fuzzing", hax))]
use super::first_error;
use super::merkle::RESOURCE_KEY_TREE;
use super::{SymmetricKey, to_key};
#[cfg(any(test, feature = "fuzzing", hax))]
use crate::suite::signature;
use crate::wire::label::{aead, signature as label};
use crate::wire::ops::{decrypt, verify_signed};
#[cfg(any(test, feature = "fuzzing", hax))]
use crate::wire::ops::{encrypt, signed};
use crate::wire::{
    AeadCiphertext, Decode, Encode, Error, Hash, Id, Reader, SignaturePublicKey, Signed, Signer,
    Writer,
};

/// `ResourceKeyItem`: one version of one resource key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceKeyItem {
    pub resource: Id,
    pub version: u64,
    /// The resource key check of this version.
    pub key_check: Hash,
    pub wrapped: AeadCiphertext,
    pub previous: Option<AeadCiphertext>,
}

/// `ResourceKeyBatchContent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceKeyBatchContent {
    pub workspace: Id,
    pub epoch: u64,
    pub signer: Signer,
    pub item_count: u32,
    /// The Merkle tree hash of the items.
    pub items: Hash,
}

/// `ResourceKeyBatch`: the signed header of a batch.
pub type ResourceKeyBatch = Signed<ResourceKeyBatchContent>;

/// `ResourceKeys`: a batch with all its items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceKeys {
    pub batch: ResourceKeyBatch,
    pub items: Vec<ResourceKeyItem>,
}

/// `ResourceKeyExcerpt`: one item of a batch with its inclusion proof.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceKeyExcerpt {
    pub batch: ResourceKeyBatch,
    pub index: u32,
    pub item: ResourceKeyItem,
    pub path: Vec<Hash>,
}

/// One resource key version to include in a new batch.
#[cfg(any(test, feature = "fuzzing", hax))]
pub struct NewResourceKey<'a> {
    pub resource: Id,
    pub version: u64,
    pub key: &'a [u8; 32],
    /// The key of the previous version, for every version after the first.
    pub previous: Option<&'a [u8; 32]>,
}

/// The inputs of a new batch.
#[cfg(any(test, feature = "fuzzing", hax))]
pub struct NewResourceKeys<'a> {
    pub workspace: Id,
    /// The current epoch in the referenced authorization state.
    pub epoch: u64,
    pub workspace_key: &'a [u8; 32],
    pub signer: Signer,
    pub keys: Vec<NewResourceKey<'a>>,
    /// The sender's counter generation for the workspace key under label
    /// `refmd.v1.resource-key`, with room for one encryption per key.
    pub wrap_generation: u32,
    /// The generation for the chain encryptions under each new resource key,
    /// which is fresh and therefore 0 in practice.
    pub chain_generation: u32,
}

#[cfg(any(test, feature = "fuzzing", hax))]
impl NewResourceKeys<'_> {
    /// Wraps every key under the workspace key, chains each previous version
    /// under its successor, and signs the batch.
    // In the protocol models an error ends the trace, so the error recorded in
    // the loop is never observed there.
    #[cfg_attr(hax, hax_lib::pv_unchecked_results)]
    pub fn sign(&self, sender_key: &signature::SigningKey) -> Result<ResourceKeys, Error> {
        // The loops below have no early exit, which the protocol models
        // require; the first error is returned after the loop.
        let mut items = Vec::with_capacity(self.keys.len());
        let mut error = None;
        for key in &self.keys {
            match self.item(key) {
                Ok(item) => items.push(item),
                Err(failure) => error = first_error(error, failure),
            }
        }
        if let Some(error) = error {
            return Err(error);
        }
        let content = ResourceKeyBatchContent {
            workspace: self.workspace,
            epoch: self.epoch,
            signer: self.signer,
            item_count: u32::try_from(items.len()).map_err(|_| Error::InvalidLength)?,
            items: items_root(&items)?,
        };
        let keys = ResourceKeys {
            batch: signed(sender_key, label::RESOURCE_KEY, content)?,
            items,
        };
        keys.check_structure()?;
        Ok(keys)
    }

    /// Wraps one key of the batch.
    fn item(&self, key: &NewResourceKey<'_>) -> Result<ResourceKeyItem, Error> {
        if (key.version == 0) != key.previous.is_none() {
            return Err(Error::InvalidValue);
        }
        let certificate = self.signer.certificate;
        let version = ResourceVersion {
            workspace: self.workspace,
            resource: key.resource,
            version: key.version,
        };
        let wrapped = encrypt(
            self.workspace_key,
            aead::RESOURCE_KEY,
            &version,
            key.key,
            &certificate,
            self.wrap_generation,
        )?;
        let previous = match key.previous {
            None => None,
            Some(previous) => Some(encrypt(
                key.key,
                aead::KEY_CHAIN,
                &version,
                previous,
                &certificate,
                self.chain_generation,
            )?),
        };
        Ok(ResourceKeyItem {
            resource: key.resource,
            version: key.version,
            key_check: resource_key_check(&version, key.key),
            wrapped,
            previous,
        })
    }
}

/// The Merkle tree hash of a non-empty list of items.
// The model of the tree hash is a collision-resistant hash of the item list,
// which is what the RFC 9162 tree hash provides with labeled leaf and node
// hashes.
#[cfg_attr(
    hax,
    hax_lib::proverif::replace_body(
        "refmd_protocol__wire__types__Hash__Hash(crypto__hash(refmd__labeled(refmd__resource_key_tree, items)))"
    )
)]
fn items_root(items: &[ResourceKeyItem]) -> Result<Hash, Error> {
    if items.is_empty() {
        return Err(Error::InvalidLength);
    }
    let leaves: Vec<Hash> = items
        .iter()
        .map(|item| RESOURCE_KEY_TREE.leaf(item))
        .collect();
    Ok(RESOURCE_KEY_TREE.root(&leaves))
}

impl ResourceKeyItem {
    /// The `ResourceVersion` of this item in `workspace`.
    pub fn resource_version(&self, workspace: Id) -> ResourceVersion {
        ResourceVersion {
            workspace,
            resource: self.resource,
            version: self.version,
        }
    }

    /// Whether the item is well formed for a batch signed by `certificate`:
    /// `previous` is present exactly for versions after the first, and the
    /// sender of every ciphertext is the signer.
    fn is_well_formed(&self, certificate: &Hash) -> bool {
        let previous = match &self.previous {
            None => self.version == 0,
            Some(previous) => self.version != 0 && previous.sender_certificate == *certificate,
        };
        previous && self.wrapped.sender_certificate == *certificate
    }

    /// Whether `key` is the key of this version.
    pub fn matches(&self, workspace: Id, key: &[u8; 32]) -> bool {
        resource_key_check(&self.resource_version(workspace), key) == self.key_check
    }

    /// Unwraps the resource key with the workspace key of the batch's epoch
    /// and checks it against the key check.
    pub fn unwrap_key(
        &self,
        workspace: Id,
        workspace_key: &[u8; 32],
    ) -> Result<SymmetricKey, Error> {
        let version = self.resource_version(workspace);
        let key = to_key(&decrypt(
            workspace_key,
            aead::RESOURCE_KEY,
            &version,
            &self.wrapped,
        )?)?;
        if self.matches(workspace, &key) {
            Ok(key)
        } else {
            Err(Error::InvalidValue)
        }
    }

    /// Recovers the key of the previous version from this version's key.
    pub fn previous_key(
        &self,
        workspace: Id,
        resource_key: &[u8; 32],
    ) -> Result<Option<SymmetricKey>, Error> {
        let version = self.resource_version(workspace);
        match &self.previous {
            None => Ok(None),
            Some(previous) => Ok(Some(to_key(&decrypt(
                resource_key,
                aead::KEY_CHAIN,
                &version,
                previous,
            )?)?)),
        }
    }
}

impl ResourceKeys {
    /// Checks the structure: the item count and Merkle tree hash match, each
    /// resource appears at most once, and each item is well formed.
    pub fn check_structure(&self) -> Result<(), Error> {
        let content = &self.batch.tbs;
        if content.item_count as usize != self.items.len()
            || items_root(&self.items)? != content.items
        {
            return Err(Error::InvalidValue);
        }
        let mut resources = BTreeSet::new();
        let mut valid = true;
        for item in &self.items {
            let unique = resources.insert(item.resource);
            valid = valid && unique && item.is_well_formed(&content.signer.certificate);
        }
        if valid {
            Ok(())
        } else {
            Err(Error::InvalidValue)
        }
    }

    /// Checks the structure and the signature under the signer's device
    /// signing key. The caller evaluates the signer and the conditions of each
    /// item (authorization, section 7).
    pub fn verify(&self, signing_key: &SignaturePublicKey) -> Result<(), Error> {
        self.check_structure()?;
        verify_signed(signing_key, label::RESOURCE_KEY, &self.batch)
    }

    /// The excerpt of the item at `index`.
    pub fn excerpt(&self, index: usize) -> Option<ResourceKeyExcerpt> {
        self.excerpts([index]).pop()
    }

    /// The excerpts of the items at `indices`, in that order, skipping
    /// indices beyond the last item. The tree is hashed once, so excerpts of
    /// k items of an n-item batch take O(n + k log n) hash computations.
    pub fn excerpts(&self, indices: impl IntoIterator<Item = usize>) -> Vec<ResourceKeyExcerpt> {
        let indices: Vec<usize> = indices
            .into_iter()
            .filter(|index| *index < self.items.len())
            .collect();
        if indices.is_empty() {
            return Vec::new();
        }
        let leaves: Vec<Hash> = self
            .items
            .iter()
            .map(|item| RESOURCE_KEY_TREE.leaf(item))
            .collect();
        let tree = RESOURCE_KEY_TREE.tree(&leaves);
        indices
            .into_iter()
            .filter_map(|index| {
                Some(ResourceKeyExcerpt {
                    batch: self.batch.clone(),
                    index: u32::try_from(index).ok()?,
                    item: self.items[index].clone(),
                    path: tree.path(index),
                })
            })
            .collect()
    }
}

impl ResourceKeyExcerpt {
    /// Checks the inclusion proof and the item's structure.
    // The model of an inclusion proof is ideal: the item is one of the items
    // whose tree hash the batch signs. The structure of the item is not part
    // of the model.
    #[cfg_attr(
        hax,
        hax_lib::proverif::replace_body(
            "let refmd_protocol__wire__types__Hash__Hash(digest) = refmd_protocol__keys__resource__ResourceKeyBatchContent__ResourceKeyBatchContent__items(refmd_protocol__wire__types__Signed__Signed__tbs(refmd_protocol__keys__resource__ResourceKeyExcerpt__ResourceKeyExcerpt__batch(self))) in let (=True()) = refmd__tree_includes(refmd_protocol__keys__resource__ResourceKeyExcerpt__ResourceKeyExcerpt__item(self), digest) in rust_primitives__hax__Tuple0__Tuple0"
        )
    )]
    pub fn check_structure(&self) -> Result<(), Error> {
        let content = &self.batch.tbs;
        let leaf = RESOURCE_KEY_TREE.leaf(&self.item);
        let included = RESOURCE_KEY_TREE.verify(
            &leaf,
            u64::from(self.index),
            u64::from(content.item_count),
            &self.path,
            &content.items,
        );
        if included && self.item.is_well_formed(&content.signer.certificate) {
            Ok(())
        } else {
            Err(Error::InvalidValue)
        }
    }

    /// Checks the inclusion proof, the item, and the batch signature.
    pub fn verify(&self, signing_key: &SignaturePublicKey) -> Result<(), Error> {
        self.check_structure()?;
        verify_signed(signing_key, label::RESOURCE_KEY, &self.batch)
    }
}

impl Encode for ResourceKeyItem {
    fn encode(&self, writer: &mut Writer) {
        self.resource.encode(writer);
        writer.u64(self.version);
        self.key_check.encode(writer);
        self.wrapped.encode(writer);
        writer.optional(self.previous.as_ref());
    }
}

impl Decode for ResourceKeyItem {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            resource: Id::decode(reader)?,
            version: reader.u64()?,
            key_check: Hash::decode(reader)?,
            wrapped: AeadCiphertext::decode(reader)?,
            previous: reader.optional()?,
        })
    }
}

impl Encode for ResourceKeyBatchContent {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        writer.u64(self.epoch);
        self.signer.encode(writer);
        writer.u32(self.item_count);
        self.items.encode(writer);
    }
}

impl Decode for ResourceKeyBatchContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            epoch: reader.u64()?,
            signer: Signer::decode(reader)?,
            item_count: reader.u32()?,
            items: Hash::decode(reader)?,
        })
    }
}

impl Encode for ResourceKeys {
    fn encode(&self, writer: &mut Writer) {
        self.batch.encode(writer);
        writer.vector(0xffff_ffff, &self.items);
    }
}

impl Decode for ResourceKeys {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            batch: ResourceKeyBatch::decode(reader)?,
            items: reader.vector(1, 0xffff_ffff)?,
        })
    }
}

impl Encode for ResourceKeyExcerpt {
    fn encode(&self, writer: &mut Writer) {
        self.batch.encode(writer);
        writer.u32(self.index);
        self.item.encode(writer);
        writer.vector(0xffff, &self.path);
    }
}

impl Decode for ResourceKeyExcerpt {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            batch: ResourceKeyBatch::decode(reader)?,
            index: reader.u32()?,
            item: ResourceKeyItem::decode(reader)?,
            path: reader.vector(0, 0xffff)?,
        })
    }
}
