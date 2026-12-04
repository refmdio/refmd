//! Invitations whose invitees created accounts, and identity verification
//! before adding them (key hierarchy, section 3; sync, section 11.3).
//!
//! The server maps an email address to an account, which a malicious server
//! or the holder of an unverified address could abuse. The client never adds
//! such an account by itself: it shows the inviting member the identity
//! verification code of both accounts and adds the account only after the
//! member confirms.

use refmd_protocol::account::{grouped_safety_number, safety_number};
use refmd_protocol::wire::{Id, Timestamp};
use rusqlite::params;

use crate::{Engine, Error, Intent};

/// An invited address that created an account, waiting for a member of
/// this device's account to confirm adding it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcceptedInvitation {
    pub email: String,
    pub account: Id,
    pub workspace: Id,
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

    /// Records that an invited address created `account`, whose log the
    /// engine holds, until a member confirms or declines adding it.
    pub fn record_accepted_invitation(&self, invitation: &AcceptedInvitation) -> Result<(), Error> {
        self.store().connection().execute(
            "INSERT INTO settings (name, value) VALUES (?1, ?2)
             ON CONFLICT (name) DO UPDATE SET value = excluded.value",
            params![
                format!(
                    "accepted.{}.{}",
                    hex(&invitation.workspace),
                    invitation.email.trim().to_lowercase()
                ),
                invitation.account.0.to_vec()
            ],
        )?;
        Ok(())
    }

    /// The accepted invitations waiting for confirmation, of accounts that
    /// are not members yet.
    pub fn accepted_invitations(&self) -> Result<Vec<AcceptedInvitation>, Error> {
        let mut statement = self.store().connection().prepare(
            "SELECT name, value FROM settings WHERE name LIKE 'accepted.%' ORDER BY name",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        let mut invitations = Vec::new();
        for row in rows {
            let (name, value) = row?;
            let mut parts = name.splitn(3, '.');
            let (Some(_), Some(workspace), Some(email)) =
                (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let (Some(workspace), Ok(account)) = (unhex(workspace), value.try_into()) else {
                continue;
            };
            let account = Id(account);
            let member = self
                .workspace(&workspace)
                .is_some_and(|view| view.log().current().members().contains_key(&account));
            if !member {
                invitations.push(AcceptedInvitation {
                    email: email.to_owned(),
                    account,
                    workspace,
                });
            }
        }
        Ok(invitations)
    }

    /// Settles an accepted invitation: adds the account with the role the
    /// invitation remembered, after the member confirmed its identity, or
    /// declines it. Either way the server stops repeating the invitation.
    pub fn settle_invitation(
        &mut self,
        invitation: &AcceptedInvitation,
        add: bool,
        created: Timestamp,
    ) -> Result<(), Error> {
        if add {
            let role = self
                .invitation_role(invitation.workspace, &invitation.email)?
                .ok_or(Error::Refused("no role to give"))?;
            self.change_members(
                invitation.workspace,
                Intent::AddMember {
                    account: invitation.account,
                    role,
                },
                created,
            )?;
            self.remember_member_email(invitation.account, &invitation.email)?;
        }
        let email = invitation.email.trim().to_lowercase();
        let connection = self.store().connection();
        connection.execute(
            "DELETE FROM settings WHERE name = ?1",
            [format!("accepted.{}.{email}", hex(&invitation.workspace))],
        )?;
        self.queue_dismissal(invitation.workspace, &email)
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
    fn accounts_of_invited_addresses_are_added_only_once_confirmed() {
        let mut server = LocalServer::default();
        let mut alice = engine();
        let a = alice.create_account(1).unwrap().account;
        server.sync(&mut alice).unwrap();
        let mut carol = engine();
        let c = carol.create_account(1).unwrap().account;
        server.sync(&mut carol).unwrap();
        let workspace = alice.create_workspace("Team", 2).unwrap();
        server.sync(&mut alice).unwrap();
        let viewer = alice
            .roles(workspace)
            .unwrap()
            .into_iter()
            .find(|(_, name, _)| name == "Viewer")
            .unwrap()
            .0;
        alice
            .remember_invitation(workspace, "carol@example.com", viewer)
            .unwrap();

        // The server reports that the address created an account; the log
        // arrives through the account lookup.
        for record in carol.account_records(c).unwrap() {
            alice.add_account_record(c, &record).unwrap();
        }
        for record in alice.account_records(a).unwrap() {
            carol.add_account_record(a, &record).unwrap();
        }
        let code = alice.safety_number(c).unwrap();
        assert_eq!(carol.safety_number(a).as_deref(), Some(code.as_str()));
        assert_eq!(code.split(' ').count(), 12);

        let invitation = AcceptedInvitation {
            email: "carol@example.com".into(),
            account: c,
            workspace,
        };
        alice.record_accepted_invitation(&invitation).unwrap();
        assert_eq!(
            alice.accepted_invitations().unwrap(),
            vec![invitation.clone()]
        );
        assert!(
            alice
                .workspace(&workspace)
                .unwrap()
                .log()
                .current()
                .members()
                .get(&c)
                .is_none()
        );

        alice.settle_invitation(&invitation, true, 3).unwrap();
        server.sync(&mut alice).unwrap();
        let member = alice
            .workspace(&workspace)
            .unwrap()
            .log()
            .current()
            .members()[&c];
        assert_eq!(member.role, viewer);
        assert!(alice.accepted_invitations().unwrap().is_empty());
        assert_eq!(
            alice.pending_dismissals().unwrap(),
            vec![(workspace, "carol@example.com".to_owned())]
        );
        alice.dismissed(workspace, "carol@example.com").unwrap();
        assert!(alice.pending_dismissals().unwrap().is_empty());
        assert_eq!(alice.member_email(c).as_deref(), Some("carol@example.com"));

        // A declined invitation adds nobody.
        let declined = AcceptedInvitation {
            email: "dave@example.com".into(),
            account: Id([8; 16]),
            workspace,
        };
        alice.record_accepted_invitation(&declined).unwrap();
        alice.settle_invitation(&declined, false, 4).unwrap();
        assert!(alice.accepted_invitations().unwrap().is_empty());
        assert_eq!(alice.pending_dismissals().unwrap().len(), 1);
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
