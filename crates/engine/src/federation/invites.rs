//! Home-server setup and Stage-1 / Stage-2 federated invite signing.

use refmd_protocol::account::{AccountLog, AccountRecordBody, HomeServerRecord};
use refmd_protocol::federation::{
    AcceptInvite, AuthorizationEntryContentV2, AuthorizationEntryV2, AuthorizationRefV2,
    FederatedInvite, FederatedInviteContent, InviteAcceptanceContent, OperationV2, SignerV2,
    federated_invite_hash, is_valid_server_name,
};
use refmd_protocol::suite::{KemSuite, SignatureSuite, kem, signature};
use refmd_protocol::sync::{AnyObject, Submission};
use refmd_protocol::wire::label::{hpke as hpke_label, signature as sig_label};
use refmd_protocol::wire::ops::{open, seal, signed};
use refmd_protocol::wire::{Hash, Id, Timestamp};

use crate::account::device_keys;
use crate::secrets::{self, name};
use crate::{Engine, Error, Scope};

struct InvitePreviewContext {
    workspace: Id,
    invite_id: Id,
    invitee_account: Id,
    encryption_generation: u32,
}

impl refmd_protocol::wire::Encode for InvitePreviewContext {
    fn encode(&self, w: &mut refmd_protocol::wire::Writer) {
        self.workspace.encode(w);
        self.invite_id.encode(w);
        self.invitee_account.encode(w);
        w.u32(self.encryption_generation);
    }
}

impl Engine {
    /// Signs and queues an `AccountRecordBody::HomeServer` record using this
    /// full device's `certification_key` (`SignatureLabel::HOME_SERVER`).
    pub fn set_home_server(&mut self, server_name: &str, created: Timestamp) -> Result<(), Error> {
        let canonical = server_name.trim().to_ascii_lowercase();
        if !is_valid_server_name(canonical.as_bytes()) {
            return Err(Error::Refused("invalid server name"));
        }
        let account = self.account()?.ok_or(Error::NoAccount)?;
        let cert_seed = secrets::get(self.store().connection(), name::CERTIFICATION_SEED)?
            .ok_or(Error::Refused("requires full device certification key"))?;
        let cert_key = signature::SigningKey::from_seed(SignatureSuite::MlDsa87, &cert_seed)?;
        let log = self.account_log(&account).ok_or(Error::NoAccount)?.clone();
        let body = AccountRecordBody::HomeServer(HomeServerRecord {
            server_name: canonical.into_bytes(),
        });
        let content = log.next_content(created, body);
        let record = signed(&cert_key, sig_label::HOME_SERVER, content)?;
        let mut check_log = log;
        check_log
            .apply(&record)
            .map_err(|_| Error::Internal("home server record rejected by account log"))?;
        let submission = Submission {
            objects: vec![AnyObject::AccountRecord(record).to_object()],
        };
        self.queue_account_submission(account, &submission, created)
    }

    /// Returns the verified home server domain recorded in this device's own
    /// `AccountLog`, if set.
    pub fn home_server(&self) -> Result<Option<String>, Error> {
        let Some(account) = self.account()? else {
            return Ok(None);
        };
        Ok(self
            .account_log(&account)
            .and_then(|log| log.home_server().map(str::to_owned)))
    }

    /// Returns the current workspace authorization frontier (`AuthorizationRefV2`)
    /// anchored to the workspace's current DAG heads (or a pending local creation
    /// entry in the outbox).
    pub fn workspace_auth_ref(&self, workspace: Id) -> Result<AuthorizationRefV2, Error> {
        if let Some(view) = self.workspace(&workspace) {
            Ok(view.dag().current_heads())
        } else if let Some(pending_head) = self.pending_auth_head(workspace)? {
            Ok(AuthorizationRefV2 {
                heads: vec![pending_head],
            })
        } else {
            Err(Error::NoWorkspace)
        }
    }
}

/// Parameters for creating a Stage-1 off-DAG signed `FederatedInvite`.
pub struct FederatedInviteParams<'a> {
    pub workspace: Id,
    pub invitee_account: Id,
    pub invitee_log: &'a AccountLog,
    pub invitee_home_server: Option<&'a str>,
    pub role: Id,
    pub workspace_name_preview: &'a str,
    pub authorization: AuthorizationRefV2,
    pub expires: Timestamp,
    pub created: Timestamp,
}

impl Engine {
    /// Creates a Stage-1 off-DAG signed `FederatedInvite` addressed to
    /// `invitee_account`, encrypting `workspace_name_preview` to the invitee's
    /// verified `AccountLog.encryption_key`.
    pub fn create_federated_invite(
        &self,
        params: FederatedInviteParams<'_>,
    ) -> Result<FederatedInvite, Error> {
        let FederatedInviteParams {
            workspace,
            invitee_account,
            invitee_log,
            invitee_home_server,
            role,
            workspace_name_preview,
            authorization,
            expires,
            created,
        } = params;
        let inviter_account = self.account()?.ok_or(Error::NoAccount)?;
        if invitee_log.account() != invitee_account {
            return Err(Error::Refused("account log mismatch"));
        }
        let inviter_log = self.account_log(&inviter_account).ok_or(Error::NoAccount)?;
        let keys = device_keys(self.store())?.ok_or(Error::NoAccount)?;
        let cert_hash =
            secrets::get_fixed::<48>(self.store().connection(), name::DEVICE_CERTIFICATE)?
                .ok_or(Error::NoAccount)?;
        let device_kind = inviter_log
            .certificate_at(&Hash(*cert_hash), inviter_log.sequence())
            .map(|c| c.kind.clone())
            .ok_or(Error::Refused("unknown device certificate"))?;
        if let Some(view) = self.workspace(&workspace) {
            let perms = view
                .current_state()
                .effective_permissions(&inviter_account, &device_kind)
                .ok_or(Error::Refused("not a workspace member"))?;
            if !perms.contains(refmd_protocol::authorization::Permission::ManageMembers) {
                return Err(Error::Refused("missing ManageMembers permission"));
            }
            if role == Id::OWNER_ROLE {
                let is_owner = view
                    .current_state()
                    .members
                    .get(&inviter_account)
                    .is_some_and(|m| m.role == Id::OWNER_ROLE)
                    && matches!(device_kind, refmd_protocol::account::DeviceKind::Full);
                if !is_owner {
                    return Err(Error::Refused("only an owner may assign Owner"));
                }
            } else {
                let role_perms = view
                    .current_state()
                    .roles
                    .get(&role)
                    .copied()
                    .ok_or(Error::Refused("unknown role"))?;
                if !perms.includes(role_perms) {
                    return Err(Error::Refused("role exceeds inviter permissions"));
                }
            }
        }
        let invite_id = Id::random()?;
        let preview_bytes = workspace_name_preview.as_bytes();
        let sealed_preview = if preview_bytes.is_empty() {
            None
        } else {
            let enc = invitee_log
                .usable_encryption_key()
                .ok_or(Error::Refused("invitee has no usable encryption key"))?;
            let ct = seal(
                &enc.key.0,
                hpke_label::INVITE_PREVIEW,
                &InvitePreviewContext {
                    workspace,
                    invite_id,
                    invitee_account,
                    encryption_generation: enc.generation,
                },
                preview_bytes,
            )?;
            Some(ct)
        };
        let content = FederatedInviteContent {
            workspace,
            invite_id,
            inviter_account,
            invitee_account,
            invitee_fingerprint: invitee_log.fingerprint(),
            invitee_home_server: invitee_home_server
                .map(|s| s.trim().to_ascii_lowercase().into_bytes()),
            role,
            expires,
            created,
            signer: SignerV2 {
                authorization,
                account_sequence: inviter_log.sequence(),
                certificate: Hash(*cert_hash),
            },
            preview: sealed_preview,
        };
        Ok(signed(&keys.signing, sig_label::FEDERATED_INVITE, content)?)
    }

    /// Creates a Stage-2 `AuthorizationEntryV2::AcceptInvite` signed by this
    /// invitee device, ready to submit to `POST /api/federated-invites/:id/accept`.
    pub fn accept_federated_invite_entry(
        &self,
        invite: &FederatedInvite,
        parents: Vec<Hash>,
        auth_parents: Vec<Hash>,
        created: Timestamp,
    ) -> Result<AuthorizationEntryV2, Error> {
        let account = self.account()?.ok_or(Error::NoAccount)?;
        if invite.tbs.invitee_account != account {
            return Err(Error::Refused("invite is addressed to another account"));
        }
        if created > invite.tbs.expires {
            return Err(Error::Refused("invite has expired"));
        }
        if parents.is_empty() || parents.len() > refmd_protocol::federation::MAX_DAG_PARENTS {
            return Err(Error::Refused("invalid parent frontier"));
        }
        let log = self.account_log(&account).ok_or(Error::NoAccount)?;
        if invite.tbs.invitee_fingerprint != log.fingerprint() {
            return Err(Error::Refused("invite fingerprint mismatch"));
        }
        let keys = device_keys(self.store())?.ok_or(Error::NoAccount)?;
        let cert_hash =
            secrets::get_fixed::<48>(self.store().connection(), name::DEVICE_CERTIFICATE)?
                .ok_or(Error::NoAccount)?;
        let acceptance = signed(
            &keys.signing,
            sig_label::INVITE_ACCEPTANCE,
            InviteAcceptanceContent {
                invite_hash: federated_invite_hash(invite),
                workspace: invite.tbs.workspace,
                invitee_account: account,
                invitee_certificate: Hash(*cert_hash),
                invitee_account_sequence: log.sequence(),
                created,
            },
        )?;
        let entry_content = AuthorizationEntryContentV2 {
            workspace: invite.tbs.workspace,
            parents,
            auth_parents,
            author_account: account,
            author_account_sequence: log.sequence(),
            author_certificate: Hash(*cert_hash),
            created,
            operation: OperationV2::AcceptInvite(Box::new(AcceptInvite {
                invite: invite.clone(),
                acceptance,
            })),
        };
        Ok(signed(
            &keys.signing,
            sig_label::AUTHORIZATION_ENTRY_V2,
            entry_content,
        )?)
    }

    /// Decrypts the optional HPKE workspace-name preview on a Stage-1
    /// `FederatedInvite` addressed to this account.
    pub fn open_federated_invite_preview(&self, invite: &FederatedInvite) -> Option<String> {
        let preview = invite.tbs.preview.as_ref()?;
        let account = self.account().ok()??;
        if invite.tbs.invitee_account != account {
            return None;
        }
        let connection = self.store().connection();
        let generation = secrets::get_u32(connection, name::ENCRYPTION_GENERATION).ok()??;
        let seed = secrets::get(connection, name::ENCRYPTION_SEED).ok()??;
        let decaps =
            kem::DecapsulationKey::from_seed(KemSuite::MlKem1024HkdfSha384Aes256Gcm, &seed).ok()?;
        let plaintext = open(
            &decaps,
            hpke_label::INVITE_PREVIEW,
            &InvitePreviewContext {
                workspace: invite.tbs.workspace,
                invite_id: invite.tbs.invite_id,
                invitee_account: account,
                encryption_generation: generation,
            },
            preview,
        )
        .ok()?;
        String::from_utf8(plaintext.to_vec())
            .ok()
            .filter(|s| !s.trim().is_empty())
    }

    fn queue_account_submission(
        &mut self,
        account: Id,
        submission: &Submission,
        created: Timestamp,
    ) -> Result<(), Error> {
        self.store_mut().transaction(|tx| -> Result<(), Error> {
            crate::outbox::queue(tx, Scope::Account(account), submission, created)?;
            Ok(())
        })
    }
}
