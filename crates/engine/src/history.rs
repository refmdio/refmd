//! The history of a document (F-HIST-1): the versions its collaborative
//! state records, who made each, viewing a past version, and restoring one
//! as a new change. The server keeps changes for the workspace's history
//! retention period (sync, section 8.3).

use refmd_protocol::keys::crdt_peer;
use refmd_protocol::wire::{Id, Timestamp};

use crate::{Engine, Error, document};

/// A version of a document: its state right after one change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DocumentVersion {
    /// The change, as its CRDT peer and last operation.
    pub peer: u64,
    pub counter: i32,
    /// When the change was made, in milliseconds, if its author recorded it.
    pub at: Option<Timestamp>,
    /// The account that made it, when its device is known.
    pub author: Option<Id>,
    /// Whether this device made it.
    pub mine: bool,
    /// Whether this account made it, on this device or another of its own.
    pub own_account: bool,
}

impl Engine {
    /// The versions of a document, newest first.
    pub fn document_versions(
        &self,
        workspace: Id,
        resource: Id,
    ) -> Result<Vec<DocumentVersion>, Error> {
        let (_, certificate, account, _) = self.identity()?;
        let document =
            document::load(self.store().connection(), workspace, resource, &certificate)?;
        let own_peer = crdt_peer(resource, &certificate);
        // The peers of the devices of the workspace's principals.
        let mut peers = std::collections::BTreeMap::new();
        if let Some(view) = self.workspace(&workspace) {
            for (owner, log) in &view.directory().accounts {
                for device in log.devices() {
                    peers.insert(crdt_peer(resource, &device.certificate_hash), *owner);
                }
            }
        }
        let mut versions: Vec<(u32, DocumentVersion)> = document
            .changes()
            .into_iter()
            .map(|(peer, counter, timestamp, lamport)| {
                let mine = peer == own_peer;
                let author = if mine {
                    Some(account)
                } else {
                    peers.get(&peer).copied()
                };
                (
                    lamport,
                    DocumentVersion {
                        peer,
                        counter,
                        at: (timestamp > 0).then(|| timestamp as u64 * 1000),
                        author,
                        mine,
                        own_account: author == Some(account),
                    },
                )
            })
            .collect();
        versions.sort_by(|a, b| {
            b.1.at
                .cmp(&a.1.at)
                .then(b.0.cmp(&a.0))
                .then(b.1.peer.cmp(&a.1.peer))
        });
        Ok(versions.into_iter().map(|(_, version)| version).collect())
    }

    /// The text of a document at a version.
    pub fn document_text_at(
        &self,
        workspace: Id,
        resource: Id,
        version: &DocumentVersion,
    ) -> Result<Option<String>, Error> {
        let (_, certificate, _, _) = self.identity()?;
        let document =
            document::load(self.store().connection(), workspace, resource, &certificate)?;
        Ok(document.body_at(version.peer, version.counter))
    }

    /// Restores a past version as a new change, which keeps the versions in
    /// between in the history.
    pub fn restore_version(
        &mut self,
        workspace: Id,
        resource: Id,
        version: &DocumentVersion,
        created: Timestamp,
    ) -> Result<bool, Error> {
        let text = self
            .document_text_at(workspace, resource, version)?
            .ok_or(Error::Refused("no such version"))?;
        let changed = self.set_document_text(workspace, resource, &text, created)?;
        if changed {
            self.record_audit(
                workspace,
                refmd_protocol::content::AuditOperation::RestoreVersion,
                resource,
                created,
            )?;
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use crate::Engine;
    use crate::document::KIND_MARKDOWN;
    use crate::store::{DatabaseKey, Store};
    use crate::testing::LocalServer;

    #[test]
    fn past_versions_are_shown_and_restored() {
        let mut server = LocalServer::default();
        let mut alice =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        let account = alice.create_account(1).unwrap().account;
        server.sync(&mut alice).unwrap();
        let workspace = alice.create_workspace("Notes", 2).unwrap();
        server.sync(&mut alice).unwrap();
        let plan = alice
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        alice
            .set_document_text(workspace, plan, "First draft", 3)
            .unwrap();
        let versions = alice.document_versions(workspace, plan).unwrap();
        assert!(!versions.is_empty());
        assert!(
            versions.iter().all(|version| version.mine
                && version.own_account
                && version.author == Some(account))
        );
        let first = versions[0];
        assert_eq!(
            alice
                .document_text_at(workspace, plan, &first)
                .unwrap()
                .as_deref(),
            Some("First draft")
        );

        alice
            .set_document_text(workspace, plan, "Rewritten", 4)
            .unwrap();
        server.sync(&mut alice).unwrap();
        assert_eq!(alice.document_text(workspace, plan).unwrap(), "Rewritten");
        assert!(alice.restore_version(workspace, plan, &first, 5).unwrap());
        assert_eq!(alice.document_text(workspace, plan).unwrap(), "First draft");
        assert!(alice.document_versions(workspace, plan).unwrap().len() >= versions.len());
    }

    /// A version made on another device of this account is the account's own,
    /// not this device's.
    #[test]
    fn versions_from_the_account_s_other_devices_are_its_own() {
        let mut server = LocalServer::default();
        let mut desktop =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        let created = desktop.create_account(1).unwrap();
        server.sync(&mut desktop).unwrap();
        let workspace = desktop.create_workspace("Notes", 2).unwrap();
        server.sync(&mut desktop).unwrap();
        let plan = desktop
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        desktop
            .set_document_text(workspace, plan, "Plan", 3)
            .unwrap();
        server.sync(&mut desktop).unwrap();

        let mut laptop =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        laptop.prepare_device(created.account).unwrap();
        server.sync(&mut laptop).unwrap();
        laptop
            .restore_with_recovery_key(&created.recovery_key, 4)
            .unwrap();
        server.sync(&mut laptop).unwrap();
        server.sync(&mut laptop).unwrap();
        laptop
            .set_document_text(workspace, plan, "Plan from the laptop", 5)
            .unwrap();
        server.sync(&mut laptop).unwrap();
        server.sync(&mut desktop).unwrap();

        let versions = desktop.document_versions(workspace, plan).unwrap();
        let laptop_version = versions.iter().find(|version| !version.mine).unwrap();
        assert!(laptop_version.own_account);
        assert_eq!(laptop_version.author, Some(created.account));
        assert!(
            versions
                .iter()
                .any(|version| version.mine && version.own_account)
        );
    }
}
