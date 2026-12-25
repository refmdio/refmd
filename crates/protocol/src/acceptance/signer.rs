//! Signers and principals (authorization, section 7, "Signers").

use std::collections::BTreeMap;

use super::AcceptError;
use crate::account::{AccountLog, DeviceKind, ScopeEntry};
use crate::authorization::{
    Accounts, AuthorizationLog, Permission, Permissions, ShareLevel, WorkspaceState,
};
use crate::keys::{GuestCertificate, guest_certificate_hash, verify_guest_certificate};
use crate::wire::{Hash, Id, SignaturePublicKey, Signer};

/// Account logs and guest certificates that the client has verified or
/// retrieved.
pub trait Directory: Accounts {
    /// The account whose log contains the device certificate `certificate`.
    fn account_with_certificate(&self, certificate: &Hash) -> Option<Id>;

    /// The guest certificate whose hash is `certificate`.
    fn guest_certificate(&self, certificate: &Hash) -> Option<&GuestCertificate>;
}

/// A directory held in memory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Verified {
    pub accounts: BTreeMap<Id, AccountLog>,
    pub guests: BTreeMap<Hash, GuestCertificate>,
}

impl Verified {
    /// Adds a guest certificate, indexed by its hash.
    pub fn add_guest(&mut self, certificate: GuestCertificate) -> Hash {
        let hash = guest_certificate_hash(&certificate);
        self.guests.insert(hash, certificate);
        hash
    }
}

impl Accounts for Verified {
    fn account_log(&self, account: &Id) -> Option<&AccountLog> {
        self.accounts.get(account)
    }
}

impl Directory for Verified {
    fn account_with_certificate(&self, certificate: &Hash) -> Option<Id> {
        self.accounts
            .iter()
            .find(|(_, log)| log.contains_certificate(certificate))
            .map(|(account, _)| *account)
    }

    fn guest_certificate(&self, certificate: &Hash) -> Option<&GuestCertificate> {
        self.guests.get(certificate)
    }
}

/// The principal of a signer: its account for a device, and its guest
/// certificate for a guest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Principal {
    Account(Id),
    Guest { link: Id, certificate: Hash },
}

/// What the signer's certificate allows beyond its principal's permissions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignerKind<'a> {
    FullDevice,
    RestrictedDevice(&'a [ScopeEntry]),
    Guest,
}

/// A signer whose certificate is valid in the referenced states.
#[derive(Clone, Copy, Debug)]
pub struct ValidSigner<'a> {
    pub principal: Principal,
    pub certificate: Hash,
    pub kind: SignerKind<'a>,
    pub signing_key: &'a SignaturePublicKey,
    /// The authorization state the signer refers to.
    pub state: &'a WorkspaceState,
}

impl ValidSigner<'_> {
    /// The permissions of the signer in `state` for `resource`, or for the
    /// workspace as a whole when `resource` is `None`.
    pub fn permissions(&self, state: &WorkspaceState, resource: Option<Id>) -> Permissions {
        match self.principal {
            Principal::Account(account) => {
                let role = state
                    .member_permissions(&account)
                    .unwrap_or(Permissions::NONE);
                match self.kind {
                    SignerKind::RestrictedDevice(scope) => {
                        let granted = scope
                            .iter()
                            .filter(|entry| {
                                entry.workspace == state.workspace()
                                    && (entry.resource.is_none() || entry.resource == resource)
                            })
                            .fold(Permissions::NONE, |granted, entry| {
                                granted.union(entry.permissions)
                            });
                        role.intersection(granted)
                    }
                    _ => role,
                }
            }
            Principal::Guest { link, .. } => match state.links().get(&link) {
                Some(link) if !link.revoked() => level_permissions(link.level),
                _ => Permissions::NONE,
            },
        }
    }

    /// Whether the signer's principal is a member in `state`.
    pub fn is_member(&self, state: &WorkspaceState) -> bool {
        matches!(self.principal, Principal::Account(account) if state.members().contains_key(&account))
    }

    /// Whether the signer's principal is a member, or a guest of a link that
    /// is not revoked, in `state`.
    pub fn is_principal(&self, state: &WorkspaceState) -> bool {
        match self.principal {
            Principal::Account(_) => self.is_member(state),
            Principal::Guest { link, .. } => {
                state.links().get(&link).is_some_and(|link| !link.revoked())
            }
        }
    }

    /// Whether the signer is a full device.
    pub fn is_full_device(&self) -> bool {
        matches!(self.kind, SignerKind::FullDevice)
    }

    /// Whether the signer is a full device of a member in `state`.
    pub fn is_member_full_device(&self, state: &WorkspaceState) -> bool {
        self.is_full_device() && self.is_member(state)
    }

    /// Whether the signer may act in the workspace of `state` at all: a
    /// restricted device only in a workspace its scope names (authorization,
    /// section 6). Full devices and guests are not limited by a scope.
    pub fn in_scope(&self, state: &WorkspaceState) -> bool {
        match self.kind {
            SignerKind::RestrictedDevice(scope) => scope
                .iter()
                .any(|entry| entry.workspace == state.workspace()),
            SignerKind::FullDevice | SignerKind::Guest => true,
        }
    }
}

/// The permissions of a guest at a link's level (authorization, section 5).
pub fn level_permissions(level: ShareLevel) -> Permissions {
    match level {
        ShareLevel::View => Permissions::NONE,
        ShareLevel::Comment => Permissions::of(&[Permission::Comment]),
        ShareLevel::Edit => Permissions::of(&[Permission::Comment, Permission::Edit]),
    }
}

/// The verified logs against which structures of one workspace are
/// evaluated.
pub struct Context<'a, D: Directory> {
    pub log: &'a AuthorizationLog,
    pub directory: &'a D,
}

impl<'a, D: Directory> Context<'a, D> {
    pub fn new(log: &'a AuthorizationLog, directory: &'a D) -> Self {
        Self { log, directory }
    }

    /// The latest verified authorization state.
    pub fn latest(&self) -> &'a WorkspaceState {
        self.log.current()
    }

    /// Evaluates a signer (authorization, section 7, "Signers").
    pub fn signer(&self, signer: &Signer) -> Result<ValidSigner<'a>, AcceptError> {
        let state = self.log.state(&signer.authorization)?;
        if state.is_deleted() {
            return Err(AcceptError::Deleted);
        }
        if let Some(account) = self.directory.account_with_certificate(&signer.certificate) {
            let log = self
                .directory
                .account_log(&account)
                .ok_or(AcceptError::Pending)?;
            if signer.account_sequence > log.sequence() {
                return Err(AcceptError::Pending);
            }
            let certificate = log
                .certificate_at(&signer.certificate, signer.account_sequence)
                .ok_or(AcceptError::InvalidSigner)?;
            if state
                .account_sequence(&account)
                .is_some_and(|recorded| signer.account_sequence < recorded)
            {
                return Err(AcceptError::StaleAccountState);
            }
            let kind = match &certificate.kind {
                DeviceKind::Full => SignerKind::FullDevice,
                DeviceKind::Restricted(scope) => SignerKind::RestrictedDevice(scope),
            };
            return Ok(ValidSigner {
                principal: Principal::Account(account),
                certificate: signer.certificate,
                kind,
                signing_key: &certificate.signing_key,
                state,
            });
        }
        let guest = self
            .directory
            .guest_certificate(&signer.certificate)
            .ok_or(AcceptError::Pending)?;
        let content = &guest.tbs;
        if signer.account_sequence != 0 || content.workspace != state.workspace() {
            return Err(AcceptError::Invalid);
        }
        let link = state
            .links()
            .get(&content.link)
            .ok_or(AcceptError::InvalidSigner)?;
        if link.revoked() || !content.matches_link(link.level, link.expires) {
            return Err(AcceptError::InvalidSigner);
        }
        verify_guest_certificate(guest, &link.grant_key).map_err(|_| AcceptError::InvalidSigner)?;
        Ok(ValidSigner {
            principal: Principal::Guest {
                link: content.link,
                certificate: signer.certificate,
            },
            certificate: signer.certificate,
            kind: SignerKind::Guest,
            signing_key: &content.signing_key,
            state,
        })
    }

    /// Whether a device signer's certificate is still valid in the latest
    /// verified state of its account log. Guests have no account log; their
    /// link is checked through their permissions.
    pub fn still_valid(&self, signer: &ValidSigner<'_>) -> bool {
        match signer.principal {
            Principal::Account(account) => self
                .directory
                .account_log(&account)
                .is_some_and(|log| log.valid_certificate(&signer.certificate).is_some()),
            Principal::Guest { .. } => true,
        }
    }

    /// Checks that a structure names the workspace of this log.
    pub(super) fn check_workspace(&self, workspace: Id) -> Result<(), AcceptError> {
        if workspace == self.log.current().workspace() {
            Ok(())
        } else {
            Err(AcceptError::Invalid)
        }
    }
}

impl<D: Directory> Context<'_, D> {
    /// Whether the device of a signer is not revoked in the latest verified
    /// state of its account log, for rule 4 of content changes
    /// (authorization, section 7). A device certified again, as when another
    /// full device of the account is removed, keeps what it wrote; only a
    /// revoked device loses what no snapshot covers. Guests have no account
    /// log; their link is checked through their permissions.
    pub fn device_still_active(&self, signer: &ValidSigner<'_>) -> bool {
        match signer.principal {
            Principal::Account(account) => self
                .directory
                .account_log(&account)
                .is_some_and(|log| log.certified_device_active(&signer.certificate)),
            Principal::Guest { .. } => true,
        }
    }
}
