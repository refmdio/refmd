//! Invitations of email addresses, their automatic addition, and identity
//! verification between accounts (key hierarchy, section 3; sync, section
//! 11.3).
//!
//! A member who may add members signs an invitation naming the address and
//! the role, which the server holds until the address belongs to an account.
//! Any device of a member who may add members then adds that account with the
//! signed role, without waiting for anyone: the server chooses which account
//! an address belongs to (threat model, N8), but it cannot invite anyone or
//! choose the role. Users can compare the safety number of two accounts at
//! any time, and mark an account as verified on this device.

use refmd_protocol::acceptance::AcceptError;
use refmd_protocol::account::{grouped_safety_number, safety_number};
use refmd_protocol::authorization::Permission;
use refmd_protocol::sync::{Invitation, InvitationContent, invitation_email};
use refmd_protocol::wire::{Id, Timestamp};
use rusqlite::params;

use crate::{Engine, Error, Intent};

/// An invited address whose account a device of this account added.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcceptedInvitation {
    pub email: String,
    pub account: Id,
    pub workspace: Id,
}

/// What this device does with an invitation whose address now belongs to an
/// account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvitationAction {
    /// Add the account with this role.
    Add { role: Id },
    /// The account is a member already; the invitation is done.
    Done,
    /// The invitation cannot be acted on any more: it expired, its inviter
    /// may no longer give the role, or it is not valid.
    Drop,
    /// Not on this device: it may not add members, or it does not yet hold
    /// what the invitation refers to. Another device, or a later attempt,
    /// acts on it.
    Leave,
}

/// An invitation the server holds for a workspace, as a member who may add
/// members sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingInvitation {
    pub email: String,
    pub role: Id,
    /// The role's name, or `Owner`.
    pub role_name: String,
    /// The account that signed it, once its log is verified here.
    pub inviter: Option<Id>,
    /// When it was signed, in milliseconds since the Unix epoch.
    pub created: Timestamp,
    /// Whether it can no longer be acted on: it expired, or its inviter may no
    /// longer give the role.
    pub lapsed: bool,
    /// Whether the address has an account now, which a device adds.
    pub accepted: bool,
}

fn hex(id: &Id) -> String {
    id.0.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<Id> {
    let bytes: Vec<u8> = (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(text.get(index..index + 2)?, 16).ok())
        .collect::<Option<_>>()?;
    Some(Id(bytes.try_into().ok()?))
}

fn verified_setting(account: Id) -> String {
    format!("verified.{}", hex(&account))
}

impl Engine {
    /// The sixty-digit identity verification code of this account and
    /// `other`, in twelve groups of five digits, once both logs are verified.
    pub fn safety_number(&self, other: Id) -> Option<String> {
        let own = self.account().ok()??;
        let mine = self.account_log(&own)?;
        let theirs = self.account_log(&other)?;
        Some(grouped_safety_number(&safety_number(
            (own, mine.identity_key()),
            (other, theirs.identity_key()),
        )))
    }

    /// Marks `account` as verified on this device, or removes the mark. The
    /// mark names the account's identity key, so it no longer holds once the
    /// account presents another one.
    pub fn set_identity_verified(&self, account: Id, verified: bool) -> Result<(), Error> {
        let connection = self.store().connection();
        if verified {
            let fingerprint = self
                .account_log(&account)
                .ok_or(Error::NoAccount)?
                .fingerprint();
            connection.execute(
                "INSERT INTO settings (name, value) VALUES (?1, ?2)
                 ON CONFLICT (name) DO UPDATE SET value = excluded.value",
                params![verified_setting(account), fingerprint.0.to_vec()],
            )?;
        } else {
            connection.execute(
                "DELETE FROM settings WHERE name = ?1",
                [verified_setting(account)],
            )?;
        }
        Ok(())
    }

    /// Whether the user marked `account` as verified on this device, for the
    /// identity key it presents now.
    pub fn identity_verified(&self, account: Id) -> bool {
        let Some(log) = self.account_log(&account) else {
            return false;
        };
        self.store()
            .connection()
            .query_row(
                "SELECT value FROM settings WHERE name = ?1",
                [verified_setting(account)],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .is_ok_and(|marked| marked == log.fingerprint().0)
    }

    /// Signs an invitation of `email` to a workspace with `role`, after
    /// checking that this device may add members with that role.
    pub fn sign_invitation(
        &self,
        workspace: Id,
        email: &str,
        role: Id,
        created: Timestamp,
    ) -> Result<Invitation, Error> {
        let email = invitation_email(email);
        if email.is_empty() || email.len() > refmd_protocol::sync::MAX_EMAIL as usize {
            return Err(Error::Refused("email address"));
        }
        let (keys, signer) = self.content_signer_pub(workspace)?;
        let invitation = InvitationContent {
            workspace,
            email,
            role,
            created,
            signer,
        }
        .sign(&keys.signing)?;
        // The rules others apply to it, applied first here.
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let context = refmd_protocol::acceptance::Context::new(view.log(), view.directory());
        let email = String::from_utf8_lossy(&invitation.tbs.email).into_owned();
        context
            .accept_invitation(&invitation, &email, created)
            .map_err(|_| Error::Refused("this account may not invite with that role"))?;
        Ok(invitation)
    }

    /// Decides what this device does with an invitation whose address the
    /// server says now belongs to `account`.
    pub fn invitation_action(
        &self,
        workspace: Id,
        email: &str,
        account: Id,
        invitation: &Invitation,
        now: Timestamp,
    ) -> InvitationAction {
        let Some(view) = self.workspace(&workspace) else {
            return InvitationAction::Leave;
        };
        if view.log().current().members().contains_key(&account) {
            return InvitationAction::Done;
        }
        let context = refmd_protocol::acceptance::Context::new(view.log(), view.directory());
        let role = match context.accept_invitation(invitation, email, now) {
            Ok(grant) => grant.role,
            Err(AcceptError::Pending) => return InvitationAction::Leave,
            Err(_) => return InvitationAction::Drop,
        };
        let permitted = self
            .permissions(workspace)
            .is_some_and(|permissions| permissions.contains(Permission::ManageMembers));
        if permitted {
            InvitationAction::Add { role }
        } else {
            InvitationAction::Leave
        }
    }

    /// Adds the account of an accepted invitation with `role`. The account's
    /// log must be held and verified. The server forgets the invitation once
    /// the account is a member.
    pub fn add_invited(
        &mut self,
        invitation: &AcceptedInvitation,
        role: Id,
        created: Timestamp,
    ) -> Result<(), Error> {
        if self.account_log(&invitation.account).is_none() {
            return Err(Error::NoAccount);
        }
        self.change_members(
            invitation.workspace,
            Intent::AddMember {
                account: invitation.account,
                role,
            },
            created,
        )?;
        self.remember_member_email(invitation.account, &invitation.email)
    }

    /// The invitations the server says it holds for `workspace`, as (email,
    /// signed invitation, whether the address has an account), checked here:
    /// those that do not name the workspace and the address are left out, as
    /// are those this device asked the server to forget.
    pub fn pending_invitations(
        &self,
        workspace: Id,
        held: &[(String, Invitation, bool)],
        now: Timestamp,
    ) -> Vec<PendingInvitation> {
        let Some(view) = self.workspace(&workspace) else {
            return Vec::new();
        };
        let context = refmd_protocol::acceptance::Context::new(view.log(), view.directory());
        let names: std::collections::BTreeMap<Id, String> = self
            .roles(workspace)
            .unwrap_or_default()
            .into_iter()
            .map(|(role, name, _)| (role, name))
            .chain([(Id::OWNER_ROLE, "Owner".to_owned())])
            .collect();
        let cancelled = self.pending_dismissals().unwrap_or_default();
        held.iter()
            .filter(|(email, invitation, _)| {
                invitation.tbs.workspace == workspace
                    && invitation.tbs.email == invitation_email(email)
                    && !cancelled.contains(&(workspace, email.trim().to_lowercase()))
            })
            .map(|(email, invitation, accepted)| {
                let (inviter, lapsed) = match context.accept_invitation(invitation, email, now) {
                    Ok(grant) => (Some(grant.inviter), false),
                    Err(AcceptError::Pending) => (None, false),
                    Err(_) => (None, true),
                };
                PendingInvitation {
                    email: email.trim().to_lowercase(),
                    role: invitation.tbs.role,
                    role_name: names.get(&invitation.tbs.role).cloned().unwrap_or_default(),
                    inviter,
                    created: invitation.tbs.created,
                    lapsed,
                    accepted: *accepted,
                }
            })
            .collect()
    }

    /// Records how many invitations wait for this account to be added, as the
    /// server last said. Returns whether the number changed.
    pub fn set_waiting_invitations(&self, count: u32) -> Result<bool, Error> {
        if self.waiting_invitations() == count {
            return Ok(false);
        }
        self.store().connection().execute(
            "INSERT INTO settings (name, value) VALUES ('invitations.waiting', ?1)
             ON CONFLICT (name) DO UPDATE SET value = excluded.value",
            [count.to_be_bytes().to_vec()],
        )?;
        Ok(true)
    }

    /// How many invitations wait for this account to be added.
    pub fn waiting_invitations(&self) -> u32 {
        self.store()
            .connection()
            .query_row(
                "SELECT value FROM settings WHERE name = 'invitations.waiting'",
                [],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .ok()
            .and_then(|value| value.try_into().ok())
            .map(u32::from_be_bytes)
            .unwrap_or(0)
    }

    /// Queues `dismiss_invitation` for the account channel.
    pub fn queue_dismissal(&self, workspace: Id, email: &str) -> Result<(), Error> {
        self.store().connection().execute(
            "INSERT INTO settings (name, value) VALUES (?1, x'')
             ON CONFLICT (name) DO NOTHING",
            [format!(
                "dismiss.{}.{}",
                hex(&workspace),
                email.trim().to_lowercase()
            )],
        )?;
        Ok(())
    }

    /// The dismissals waiting to be sent, as (workspace, email).
    pub fn pending_dismissals(&self) -> Result<Vec<(Id, String)>, Error> {
        let mut statement = self
            .store()
            .connection()
            .prepare("SELECT name FROM settings WHERE name LIKE 'dismiss.%'")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        let mut dismissals = Vec::new();
        for row in rows {
            let name = row?;
            let mut parts = name.splitn(3, '.');
            if let (Some(_), Some(workspace), Some(email)) =
                (parts.next(), parts.next(), parts.next())
                && let Some(workspace) = unhex(workspace)
            {
                dismissals.push((workspace, email.to_owned()));
            }
        }
        Ok(dismissals)
    }

    /// Forgets a dismissal the server received.
    pub fn dismissed(&self, workspace: Id, email: &str) -> Result<(), Error> {
        self.store().connection().execute(
            "DELETE FROM settings WHERE name = ?1",
            [format!("dismiss.{}.{email}", hex(&workspace))],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::KIND_MARKDOWN;
    use crate::store::{DatabaseKey, Store};
    use crate::testing::LocalServer;

    fn engine() -> Engine {
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap()
    }

    #[test]
    fn both_accounts_compute_the_same_safety_number() {
        let mut server = LocalServer::default();
        let mut alice = engine();
        let a = alice.create_account(1).unwrap().account;
        server.sync(&mut alice).unwrap();
        let mut carol = engine();
        let c = carol.create_account(1).unwrap().account;
        server.sync(&mut carol).unwrap();
        assert_eq!(alice.safety_number(c), None);
        for record in carol.account_records(c).unwrap() {
            alice.add_account_record(c, &record).unwrap();
        }
        for record in alice.account_records(a).unwrap() {
            carol.add_account_record(a, &record).unwrap();
        }
        let code = alice.safety_number(c).unwrap();
        assert_eq!(carol.safety_number(a).as_deref(), Some(code.as_str()));
        assert_eq!(code.split(' ').count(), 12);
    }

    #[test]
    fn trash_marks_without_signed_metadata_are_undone() {
        let mut server = LocalServer::default();
        let mut alice = engine();
        alice.create_account(1).unwrap();
        server.sync(&mut alice).unwrap();
        let workspace = alice.create_workspace("Team", 2).unwrap();
        server.sync(&mut alice).unwrap();
        let plan = alice
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        let old = alice
            .create_document(workspace, "Old", KIND_MARKDOWN, None, 3)
            .unwrap();
        alice.trash_document(workspace, old, 4).unwrap();
        for request in alice.pending_requests().unwrap() {
            alice.remove_request(request.id).unwrap();
        }
        let mallory = Id([9; 16]);
        let restored = alice
            .reconcile_trash(workspace, &[(plan, mallory), (old, mallory)])
            .unwrap();
        assert_eq!(restored, vec![(plan, mallory)]);
        let requests = alice.pending_requests().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            (requests[0].event.as_str(), requests[0].resource),
            ("restore", plan)
        );
        // The restore is not queued twice.
        assert!(
            alice
                .reconcile_trash(workspace, &[(plan, mallory)])
                .unwrap()
                .is_empty()
        );
    }
}
