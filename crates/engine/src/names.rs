//! Member names (key hierarchy, section 6.9): the address the entry that
//! added a member attests, and the display name a member publishes, both
//! encrypted under the workspace metadata key; and the one name every part
//! of the interface shows for a member.

use refmd_protocol::authorization::{AuthorizationEntry, EncryptedMetadata, Operation};
use refmd_protocol::content::{MEMBER_NAME, MemberNameContext, MemberProfile};
use refmd_protocol::federation::{
    EncryptedMetadataV2, MemberProfileContentV2, MemberProfileV2, OperationV2,
    open_member_metadata_v2, seal_member_metadata_v2,
};
use refmd_protocol::keys::{WorkspaceEpoch, workspace_metadata_key};
use refmd_protocol::sync::{AnyObject, Object, Submission};
use refmd_protocol::wire::label::{AeadLabel, aead, signature as sig_label};
use refmd_protocol::wire::ops::{decrypt, signed};
use refmd_protocol::wire::{Id, Timestamp, decode};
use rusqlite::params;

use crate::{Engine, Error, Scope, outbox};

/// The device setting with the name this account publishes, and its revision.
const OWN_NAME: &str = "profile.name";
const OWN_REVISION: &str = "profile.revision";
/// The device setting with the revision last published to a workspace.
fn published_setting(workspace: Id) -> String {
    let hex: String = workspace
        .0
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("profile.published.{hex}")
}

/// The address a member was added with, and who added it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttestedAddress {
    pub address: String,
    /// The account whose entry added the member.
    pub added_by: Id,
}

/// Member names opened from the stored objects: every attested address
/// and published name, cached across non-name mutations via `Engine::name_generation`.
#[derive(Default)]
pub struct NameCache {
    /// `Engine::name_generation` when the names were last opened.
    generation: Option<u64>,
    #[cfg(test)]
    pub(crate) refreshes: u64,
    attested: std::collections::BTreeMap<Id, AttestedAddress>,
    names: std::collections::BTreeMap<Id, String>,
}

/// A name cut to at most 128 bytes at a character boundary.
fn bounded(name: &str) -> &str {
    let mut end = name.len().min(MEMBER_NAME);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

impl Engine {
    fn open_legacy_member_metadata(
        &self,
        workspace: Id,
        account: Id,
        label: AeadLabel,
        metadata: &EncryptedMetadata,
    ) -> Option<String> {
        let key = self.workspace_key(workspace, metadata.epoch).ok()??;
        let context = MemberNameContext {
            epoch: WorkspaceEpoch {
                workspace,
                epoch: metadata.epoch,
            },
            account,
        };
        let metadata_key = workspace_metadata_key(&key, &context.epoch).ok()?;
        let plaintext = decrypt(
            metadata_key.as_slice(),
            label,
            &context,
            &metadata.ciphertext,
        )
        .ok()?;
        String::from_utf8(plaintext.to_vec())
            .ok()
            .filter(|text| !text.trim().is_empty())
    }

    pub(crate) fn seal_member_metadata(
        &self,
        workspace: Id,
        account: Id,
        label: AeadLabel,
        text: &str,
    ) -> Result<EncryptedMetadataV2, Error> {
        let (_, certificate, _, _) = self.identity()?;
        let (wk_id, wk) = self
            .active_workspace_key(workspace)?
            .ok_or(Error::NoWorkspace)?;
        let generation = crate::counters::reserve(
            self.store().connection(),
            &crate::federation::metadata_base(workspace, wk_id),
            label.as_str(),
            1,
        )?;
        Ok(seal_member_metadata_v2(
            workspace,
            wk_id,
            account,
            label,
            bounded(text).as_bytes(),
            &wk,
            &certificate,
            generation,
        )?)
    }

    fn open_member_metadata(
        &self,
        workspace: Id,
        account: Id,
        label: AeadLabel,
        metadata: &EncryptedMetadataV2,
    ) -> Option<String> {
        let wk = self
            .load_workspace_key(workspace, metadata.workspace_key_id)
            .ok()??;
        let plaintext = open_member_metadata_v2(workspace, account, label, metadata, &wk).ok()?;
        String::from_utf8(plaintext.to_vec())
            .ok()
            .filter(|text| !text.trim().is_empty())
    }

    /// Accepted objects of `object_type` of every workspace scope, with the
    /// workspace, in order.
    fn workspace_objects(&self, object_type: u16) -> Vec<(Id, AnyObject)> {
        let Ok(mut statement) = self.store().connection().prepare_cached(
            "SELECT scope_id, object FROM objects
             WHERE scope_kind = 1 AND object_type = ?1 AND status = ?2 ORDER BY position",
        ) else {
            return Vec::new();
        };
        let rows = statement.query_map(
            params![
                i64::from(object_type),
                crate::engine::Status::Accepted as i64
            ],
            |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?)),
        );
        let Ok(rows) = rows else {
            return Vec::new();
        };
        rows.filter_map(Result::ok)
            .filter_map(|(scope, bytes)| {
                let workspace = Id(scope.try_into().ok()?);
                let object = decode::<Object>(&bytes).ok()?.parse().ok()?;
                Some((workspace, object))
            })
            .collect()
    }

    /// Opens every attested address and published name again when a name-bearing
    /// object, authorization entry, account record, or workspace key changed.
    fn refresh_names(&self) {
        let generation = self.name_generation.get();
        if self.names.borrow().generation == Some(generation) {
            return;
        }
        #[cfg(test)]
        let next_refreshes = self.names.borrow().refreshes + 1;
        let mut attested = std::collections::BTreeMap::new();
        for (workspace, object) in
            self.workspace_objects(refmd_protocol::sync::ObjectType::AuthorizationEntry.value())
        {
            let AnyObject::AuthorizationEntry(entry) = object else {
                continue;
            };
            let entry: AuthorizationEntry = entry;
            let Operation::AddMember(added) = &entry.tbs.operation else {
                continue;
            };
            let Some(address) = added.address.as_ref().and_then(|address| {
                self.open_legacy_member_metadata(
                    workspace,
                    added.account,
                    aead::MEMBER_ADDRESS,
                    address,
                )
            }) else {
                continue;
            };
            attested.insert(
                added.account,
                AttestedAddress {
                    address,
                    added_by: entry.tbs.author_account,
                },
            );
        }
        for (workspace, object) in
            self.workspace_objects(refmd_protocol::sync::ObjectType::AuthorizationEntryV2.value())
        {
            let AnyObject::AuthorizationEntryV2(entry) = object else {
                continue;
            };
            let OperationV2::AddMember(added) = &entry.tbs.operation else {
                continue;
            };
            let Some(address) = added.address.as_ref().and_then(|address| {
                self.open_member_metadata(
                    workspace,
                    added.account,
                    aead::MEMBER_ADDRESS_V2,
                    address,
                )
            }) else {
                continue;
            };
            attested.insert(
                added.account,
                AttestedAddress {
                    address,
                    added_by: entry.tbs.author_account,
                },
            );
        }
        enum AnyMemberProfile {
            V1(MemberProfile),
            V2(MemberProfileV2),
        }
        let mut latest: std::collections::BTreeMap<Id, (u64, Id, AnyMemberProfile)> =
            std::collections::BTreeMap::new();
        for (workspace, object) in
            self.workspace_objects(refmd_protocol::sync::ObjectType::MemberProfile.value())
        {
            let AnyObject::MemberProfile(profile) = object else {
                continue;
            };
            let Some(account) = self.profile_account(workspace, &profile) else {
                continue;
            };
            if latest
                .get(&account)
                .is_none_or(|(revision, _, _)| profile.tbs.revision > *revision)
            {
                latest.insert(
                    account,
                    (
                        profile.tbs.revision,
                        workspace,
                        AnyMemberProfile::V1(profile),
                    ),
                );
            }
        }
        for (workspace, object) in
            self.workspace_objects(refmd_protocol::sync::ObjectType::MemberProfileV2.value())
        {
            let AnyObject::MemberProfileV2(profile) = object else {
                continue;
            };
            let account = profile.tbs.account;
            if latest
                .get(&account)
                .is_none_or(|(revision, _, _)| profile.tbs.revision > *revision)
            {
                latest.insert(
                    account,
                    (
                        profile.tbs.revision,
                        workspace,
                        AnyMemberProfile::V2(profile),
                    ),
                );
            }
        }
        let names = latest
            .into_iter()
            .filter_map(|(account, (_, workspace, profile))| {
                let name = match profile {
                    AnyMemberProfile::V1(profile) => self.open_legacy_member_metadata(
                        workspace,
                        account,
                        aead::MEMBER_NAME,
                        &profile.tbs.name,
                    )?,
                    AnyMemberProfile::V2(profile) => self.open_member_metadata(
                        workspace,
                        account,
                        aead::MEMBER_NAME_V2,
                        &profile.tbs.name,
                    )?,
                };
                Some((account, name))
            })
            .collect();
        *self.names.borrow_mut() = NameCache {
            generation: Some(generation),
            #[cfg(test)]
            refreshes: next_refreshes,
            attested,
            names,
        };
    }

    /// The address that the latest entry adding `account` to a workspace
    /// attests, with its author.
    pub fn attested_address(&self, account: Id) -> Option<AttestedAddress> {
        self.refresh_names();
        self.names.borrow().attested.get(&account).cloned()
    }

    /// The display name `account` published, from its profile with the
    /// highest revision in any workspace.
    pub fn member_display_name(&self, account: Id) -> Option<String> {
        self.refresh_names();
        self.names.borrow().names.get(&account).cloned()
    }

    /// The account a profile's signer belongs to.
    fn profile_account(&self, workspace: Id, profile: &MemberProfile) -> Option<Id> {
        let legacy = self.workspace(&workspace)?.frozen_legacy_v1()?;
        let context = refmd_protocol::acceptance::Context::new(legacy.log(), legacy.directory());
        match context.signer(&profile.tbs.signer).ok()?.principal {
            refmd_protocol::acceptance::Principal::Account(account) => Some(account),
            refmd_protocol::acceptance::Principal::Guest { .. } => None,
        }
    }

    /// The name a member is shown by everywhere: the name it published, or
    /// the address it was added with.
    pub fn person_name(&self, account: Id) -> Option<String> {
        self.member_display_name(account)
            .or_else(|| self.member_email(account))
    }

    /// The name this account publishes, if the user set one on this device or
    /// published it from another device to one of their workspaces.
    pub fn own_display_name(&self) -> Result<Option<String>, Error> {
        if let Some(name) = self
            .device_setting(OWN_NAME)?
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .filter(|name| !name.trim().is_empty())
        {
            return Ok(Some(name));
        }
        Ok(self
            .account()?
            .and_then(|account| self.member_display_name(account)))
    }

    /// Sets the name this account publishes, and publishes it to every
    /// workspace of the account.
    pub fn set_display_name(&mut self, name: &str, created: Timestamp) -> Result<(), Error> {
        let name = bounded(name.trim()).to_owned();
        if name.is_empty() {
            return Err(Error::Refused("display name is required"));
        }
        let revision = self.revision()? + 1;
        self.set_device_setting(OWN_NAME, Some(name.as_bytes()))?;
        self.set_device_setting(OWN_REVISION, Some(&revision.to_be_bytes()))?;
        for workspace in self.workspace_ids() {
            self.publish_display_name(workspace, created)?;
        }
        Ok(())
    }

    fn revision(&self) -> Result<u64, Error> {
        Ok(self
            .device_setting(OWN_REVISION)?
            .and_then(|bytes| bytes.try_into().ok())
            .map(u64::from_be_bytes)
            .unwrap_or(0))
    }

    /// Publishes this account's name to `workspace` if it has not yet been
    /// published there at its current revision, as a full device of a
    /// member. Returns whether it queued a profile.
    pub fn publish_display_name(
        &mut self,
        workspace: Id,
        created: Timestamp,
    ) -> Result<bool, Error> {
        let Some(name) = self.own_display_name()? else {
            return Ok(false);
        };
        if !self.is_full_device()? {
            return Ok(false);
        }
        let revision = self.revision()?;
        let setting = published_setting(workspace);
        let published = self
            .device_setting(&setting)?
            .and_then(|bytes| bytes.try_into().ok())
            .map(u64::from_be_bytes);
        if published == Some(revision) {
            return Ok(false);
        }
        let Some(account) = self.account()? else {
            return Ok(false);
        };
        let Some(view) = self.workspace(&workspace) else {
            return Ok(false);
        };
        if !view.is_v2() || !view.current_state().members.contains_key(&account) {
            return Ok(false);
        }
        let (keys, signer) = self.content_signer(workspace)?;
        let name = self.seal_member_metadata(workspace, account, aead::MEMBER_NAME_V2, &name)?;
        let profile: MemberProfileV2 = signed(
            &keys.signing,
            sig_label::MEMBER_PROFILE_V2,
            MemberProfileContentV2 {
                workspace,
                account,
                revision,
                signer,
                name,
            },
        )?;
        let object = AnyObject::MemberProfileV2(profile).to_object();
        outbox::queue(
            self.store().connection(),
            Scope::Workspace(workspace),
            &Submission {
                objects: vec![object],
            },
            created,
        )?;
        self.set_device_setting(&setting, Some(&revision.to_be_bytes()))?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use crate::Engine;
    use crate::store::{DatabaseKey, Store};
    use crate::testing::LocalServer;

    fn engine() -> Engine {
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap()
    }

    /// Bob and Carol, added by Alice, see each other's addresses as Alice
    /// attested them, and the names they publish.
    #[test]
    fn members_see_attested_addresses_and_published_names() {
        let mut server = LocalServer::default();
        let mut alice = engine();
        let a = alice.create_account(1).unwrap().account;
        server.sync(&mut alice).unwrap();
        let mut bob = engine();
        let b = bob.create_account(1).unwrap().account;
        server.sync(&mut bob).unwrap();
        let mut carol = engine();
        let c = carol.create_account(1).unwrap().account;
        server.sync(&mut carol).unwrap();
        for (other, account) in [(&bob, b), (&carol, c)] {
            for record in other.account_records(account).unwrap() {
                alice.add_account_record(account, &record).unwrap();
            }
        }
        let workspace = alice.create_workspace("Team", 2).unwrap();
        server.sync(&mut alice).unwrap();
        // Alice's name, published before the others join.
        alice.set_display_name("Alice", 2).unwrap();
        server.sync(&mut alice).unwrap();
        let editor = alice
            .roles(workspace)
            .unwrap()
            .into_iter()
            .find(|(_, name, _)| name == "Editor")
            .unwrap()
            .0;
        for (account, email) in [(b, "bob@example.com"), (c, "carol@example.com")] {
            alice.remember_member_email(account, email).unwrap();
            let log = alice.account_log(&account).unwrap().clone();
            alice.add_member(workspace, &log, editor, 3).unwrap();
            server.sync(&mut alice).unwrap();
        }
        for engine in [&mut bob, &mut carol] {
            server.sync(engine).unwrap();
            server.sync(engine).unwrap();
        }

        // Carol never typed Bob's address; Alice's entry attests it.
        assert_eq!(carol.person_name(a).as_deref(), Some("Alice"));
        let attested = carol.attested_address(b).unwrap();
        assert_eq!(attested.address, "bob@example.com");
        assert_eq!(attested.added_by, a);
        assert_eq!(carol.member_email(b).as_deref(), Some("bob@example.com"));
        assert_eq!(carol.person_name(b).as_deref(), Some("bob@example.com"));

        // Bob publishes a name, which every member sees instead.
        bob.set_display_name("  Bob Builder ", 4).unwrap();
        server.sync(&mut bob).unwrap();
        server.sync(&mut carol).unwrap();
        assert_eq!(carol.member_display_name(b).as_deref(), Some("Bob Builder"));
        assert_eq!(carol.person_name(b).as_deref(), Some("Bob Builder"));
        server.sync(&mut alice).unwrap();
        assert_eq!(alice.person_name(b).as_deref(), Some("Bob Builder"));
        // A later name wins.
        bob.set_display_name("Robert", 5).unwrap();
        server.sync(&mut bob).unwrap();
        server.sync(&mut carol).unwrap();
        assert_eq!(carol.person_name(b).as_deref(), Some("Robert"));
        assert_eq!(bob.own_display_name().unwrap().as_deref(), Some("Robert"));
        // Nothing is published twice at the same revision.
        assert!(!bob.publish_display_name(workspace, 6).unwrap());
        // Blank display names are rejected.
        assert!(bob.set_display_name("   ", 7).is_err());
        assert_eq!(bob.own_display_name().unwrap().as_deref(), Some("Robert"));
    }

    #[test]
    fn devices_created_with_a_description_are_named() {
        let mut alice = engine();
        let created = alice.create_account_named("RefMD on Linux", 1).unwrap();
        let devices = alice.devices().unwrap();
        assert_eq!(devices[0].name.as_deref(), Some("RefMD on Linux"));
        let mut phone = engine();
        let mut server = LocalServer::default();
        server.sync(&mut alice).unwrap();
        phone.prepare_device(created.account).unwrap();
        server.sync(&mut phone).unwrap();
        phone
            .restore_with_recovery_key_named(&created.recovery_key, "Firefox on Android", 2)
            .unwrap();
        let named = phone
            .devices()
            .unwrap()
            .into_iter()
            .find(|device| device.this_device)
            .and_then(|device| device.name);
        assert_eq!(named.as_deref(), Some("Firefox on Android"));
    }

    #[test]
    fn name_cache_stays_hot_across_document_edits_fts_indexing_and_settings() {
        use crate::document::KIND_MARKDOWN;

        let mut server = LocalServer::default();
        let mut alice = engine();
        let a = alice.create_account(1).unwrap().account;
        server.sync(&mut alice).unwrap();
        let ws = alice.create_workspace("Team", 2).unwrap();
        server.sync(&mut alice).unwrap();
        alice.set_display_name("Alice", 3).unwrap();
        server.sync(&mut alice).unwrap();

        assert_eq!(alice.person_name(a).as_deref(), Some("Alice"));
        let baseline_refreshes = alice.names.borrow().refreshes;
        assert_eq!(baseline_refreshes, 1);

        // Ordinary document creations, keystrokes, FTS indexing, and UI setting writes
        // mutate SQLite (`total_changes()` grows) without touching member names.
        let doc = alice
            .create_document(ws, "Draft", KIND_MARKDOWN, None, 4)
            .unwrap();
        for step in 0..10u64 {
            alice
                .set_document_text(ws, doc, &format!("keystroke {step} #tag"), 10 + step)
                .unwrap();
        }
        alice.index_documents().unwrap();
        alice.set_ui_setting("theme", "dark", 30).unwrap();
        server.sync(&mut alice).unwrap();

        assert_eq!(alice.person_name(a).as_deref(), Some("Alice"));
        assert_eq!(
            alice.names.borrow().refreshes,
            baseline_refreshes,
            "NameCache must not thrash across document edits, FTS indexing, or settings"
        );

        // Publishing an updated profile MUST immediately invalidate and refresh NameCache.
        alice.set_display_name("Alice Updated", 40).unwrap();
        server.sync(&mut alice).unwrap();
        assert_eq!(alice.person_name(a).as_deref(), Some("Alice Updated"));
        assert_eq!(alice.names.borrow().refreshes, baseline_refreshes + 1);
    }
}
