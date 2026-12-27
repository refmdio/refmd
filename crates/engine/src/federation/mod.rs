//! Engine support for decentralized E2EE federation:
//! - Signed `HomeServerRecord` emission on opt-in handle setup
//! - Stage-1 `FederatedInvite` creation and Stage-2 `AcceptInvite` entry signing
//! - Content-addressed v2 key storage (`workspace_keys_v2`, `resource_keys_v2`)
//!   with poisoned-key quarantine
//! - Persistent `ResourceTrashEvent` and `ResourcePurgeTombstone` creation
//! - Stale-branch / eclipse warning persistence (`federation_warnings`)

mod chain;
mod invites;
mod keys;
mod lifecycle;

use refmd_protocol::federation::FederatedHandle;
#[cfg(test)]
use refmd_protocol::wire::decode;
use refmd_protocol::wire::{Hash, Id};
use zeroize::Zeroizing;

use crate::Error;

pub use invites::FederatedInviteParams;
pub(crate) use keys::{load_resource_key_in, store_resource_key_in};

/// Parsed invite destination from user input (UI / CLI).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InviteTarget {
    /// A federated handle (`@localpart:server_name`).
    FederatedHandle(FederatedHandle),
    /// A same-server email address.
    Email(String),
}

impl InviteTarget {
    /// Parses user input into either a federated `@localpart:server` handle or
    /// a traditional email address. Requiring `@` + `:` cleanly disambiguates
    /// federated handles from RefMD `@<22-char-base64url>` IDs and emails.
    pub fn parse(input: &str) -> Option<Self> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.starts_with('@') {
            return FederatedHandle::parse(trimmed).map(Self::FederatedHandle);
        }
        if !trimmed.contains(char::is_whitespace)
            && let Some((local, domain)) = trimmed.split_once('@')
            && !local.is_empty()
            && !domain.is_empty()
            && !domain.contains('@')
        {
            return Some(Self::Email(trimmed.to_ascii_lowercase()));
        }
        None
    }
}

/// Warning kind recorded when a v2 workspace receives changes signed against a
/// stale authorization branch predating a local member removal or device
/// revocation.
pub(crate) const STALE_BRANCH_WARNING: &str = "stale_branch";

/// A persisted federation warning for a workspace (e.g., eclipse / stale-branch
/// edits received after a local member removal or device revocation).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FederationWarning {
    pub workspace: Id,
    pub warning_kind: String,
    pub detail: String,
    pub recorded_at: u64,
}

pub(crate) type KeyPair = (Hash, Zeroizing<[u8; 32]>);

/// Derives the sender-counter base name for v2 workspace metadata.
pub(crate) fn metadata_base(workspace: Id, key_id: Hash) -> Vec<u8> {
    let mut base = b"workspace-metadata-v2:".to_vec();
    base.extend_from_slice(&workspace.0);
    base.extend_from_slice(&key_id.0);
    base
}

pub(crate) fn key_chain_base(workspace: Id, key_id: Hash) -> Vec<u8> {
    let mut base = b"key-chain-v2:".to_vec();
    base.extend_from_slice(&workspace.0);
    base.extend_from_slice(&key_id.0);
    base
}

pub(crate) fn resource_wrap_base(workspace: Id, wk_id: Hash) -> Vec<u8> {
    let mut base = b"resource-key-wrap-v2:".to_vec();
    base.extend_from_slice(&workspace.0);
    base.extend_from_slice(&wk_id.0);
    base
}

pub(crate) fn link_wrap_base(workspace: Id, link: Id) -> Vec<u8> {
    let mut base = b"link-v2:".to_vec();
    base.extend_from_slice(&workspace.0);
    base.extend_from_slice(&link.0);
    base
}

pub(crate) fn resource_chain_base(workspace: Id, resource: Id, rk_id: Hash) -> Vec<u8> {
    let mut base = b"resource-key-chain-v2:".to_vec();
    base.extend_from_slice(&workspace.0);
    base.extend_from_slice(&resource.0);
    base.extend_from_slice(&rk_id.0);
    base
}

pub(crate) fn random_key() -> Result<Zeroizing<[u8; 32]>, Error> {
    let mut key = Zeroizing::new([0u8; 32]);
    getrandom::fill(key.as_mut()).map_err(|_| Error::Internal("random"))?;
    Ok(key)
}

pub(crate) fn random_salt() -> Result<[u8; 16], Error> {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).map_err(|_| Error::Internal("random"))?;
    Ok(salt)
}

#[cfg(test)]
#[path = "tests/scenario.rs"]
mod scenario_tests;

#[cfg(test)]
mod tests;
