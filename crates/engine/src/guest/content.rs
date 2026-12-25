//! Guest document queries, editing, search, and guest display-name profiles.

use std::collections::{BTreeMap, BTreeSet};

use refmd_protocol::authorization::ShareLevel;
use refmd_protocol::federation::{
    ContentHeaderV2, SignerV2, open_guest_profile_v2, seal_guest_profile_v2, seal_update_batch_v2,
};
use refmd_protocol::keys::{DerivedKey, derived_key, open_guest_profile};
use refmd_protocol::sync::{AnyObject, Object, ObjectType, Submission};
use refmd_protocol::wire::label::aead;
use refmd_protocol::wire::{Hash, Id, Timestamp, decode};
use rusqlite::params;
use zeroize::Zeroizing;

use super::{GuestEngine, name};
use crate::engine::Status;
use crate::{DocumentSummary, Error, Scope, SearchHit, counters, document, outbox, secrets};

impl GuestEngine {
    /// The documents and folders of the link whose keys this guest holds,
    /// except those in the trash.
    pub fn documents(&self) -> Result<Vec<DocumentSummary>, Error> {
        if !self.anchored {
            return Ok(Vec::new());
        }
        crate::queries::visible_documents_in(self.store.connection(), self.workspace)
    }

    /// Searches the titles, bodies, and tags of documents shared by this link
    /// using the SQLite FTS5 trigram index shared with [`crate::Engine`].
    pub fn search(&self, query: &str) -> Result<Vec<SearchHit>, Error> {
        if !self.anchored {
            return Ok(Vec::new());
        }
        let mut allowed = BTreeSet::new();
        allowed.insert(self.workspace);
        crate::queries::search_in(self.store.connection(), query, &allowed)
    }

    /// How many changed documents wait to be indexed for search.
    pub fn index_pending_count(&self) -> Result<u64, Error> {
        crate::queries::index_pending_count_in(self.store.connection())
    }

    /// The body of a document as stored.
    pub fn document_text(&self, resource: Id) -> Result<String, Error> {
        if !self.anchored {
            return Ok(String::new());
        }
        Ok(document::load(
            self.store.connection(),
            self.workspace,
            resource,
            &self.certificate_hash,
        )?
        .body()
        .to_string())
    }

    /// This guest's v2 signer in the latest verified state.
    pub(super) fn signer(&self) -> Result<SignerV2, Error> {
        let view = self.view.as_ref().ok_or(Error::NoWorkspace)?;
        Ok(SignerV2 {
            certificate: self.certificate_hash,
            account_sequence: 0,
            authorization: view.dag().current_heads(),
        })
    }

    /// The current v2 resource key wrapped for this guest's link.
    pub(super) fn current_key(&self, resource: Id) -> Result<(Hash, Zeroizing<[u8; 32]>), Error> {
        let view = self.view.as_ref().ok_or(Error::NoWorkspace)?;
        let dag = view.resource_keys_v2(&resource).ok_or(Error::NoWorkspace)?;
        for rk_id in view.active_resource_key_ids(&resource) {
            if dag.is_wrapped_for_link(&rk_id, &self.link)
                && let Some(key) = crate::federation::load_resource_key_in(
                    self.store.connection(),
                    self.workspace,
                    resource,
                    rk_id,
                )?
            {
                return Ok((rk_id, key));
            }
        }
        Err(Error::NoWorkspace)
    }

    /// Changes a document at the edit level, and queues the update batch.
    pub fn edit_document(
        &mut self,
        resource: Id,
        created: Timestamp,
        edit: impl FnOnce(&document::Document) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if !self.anchored {
            return Err(Error::NoWorkspace);
        }
        if self.level() != ShareLevel::Edit {
            return Err(Error::Refused("the link does not allow editing"));
        }
        if self.revoked() {
            return Err(Error::Refused("the link is revoked"));
        }
        if !self.view.as_ref().is_some_and(|v| v.is_v2()) {
            return Err(Error::Refused("workspace migration required"));
        }
        let signer = self.signer()?;
        let (rk_id, key) = self.current_key(resource)?;
        let workspace = self.workspace;
        let certificate = self.certificate_hash;
        let signing = &self.signing;
        self.store.transaction(|transaction| -> Result<(), Error> {
            let mut document = document::load(transaction, workspace, resource, &certificate)?;
            edit(&document)?;
            let Some(update) = document.take_update()? else {
                return Ok(());
            };
            let sequence = counters::next_header_sequence(transaction, &workspace.0, &resource.0)?;
            let mut base = b"update-batch-v2:".to_vec();
            base.extend_from_slice(&workspace.0);
            base.extend_from_slice(&resource.0);
            base.extend_from_slice(&rk_id.0);
            let generation =
                counters::reserve(transaction, &base, aead::UPDATE_BATCH_V2.as_str(), 1)?;
            let header = ContentHeaderV2 {
                workspace,
                resource,
                resource_key_id: rk_id,
                signer,
                sequence,
            };
            let batch = seal_update_batch_v2(header, &update, &key, signing, generation)?;
            document::save(transaction, workspace, resource, &mut document)?;
            outbox::queue(
                transaction,
                Scope::Workspace(workspace),
                &Submission {
                    objects: vec![AnyObject::UpdateBatchV2(batch).to_object()],
                },
                created,
            )?;
            Ok(())
        })
    }

    /// Replaces a document's text. Returns whether it changed.
    pub fn set_document_text(
        &mut self,
        resource: Id,
        text: &str,
        created: Timestamp,
    ) -> Result<bool, Error> {
        if self.document_text(resource)? == text {
            return Ok(false);
        }
        self.edit_document(resource, created, |document| {
            document.replace_body(text).map(|_| ())
        })?;
        Ok(true)
    }

    pub fn rename_document(
        &mut self,
        resource: Id,
        title: &str,
        created: Timestamp,
    ) -> Result<(), Error> {
        self.edit_document(resource, created, |document| document.set_title(title))
    }

    /// The display name this guest published, if any.
    pub fn display_name(&self) -> Result<Option<String>, Error> {
        Ok(secrets::get(self.store.connection(), name::DISPLAY_NAME)?
            .and_then(|name| String::from_utf8(name.to_vec()).ok()))
    }

    /// Publishes a display name in a guest profile, encrypted with the
    /// metadata key of the shared resource (key hierarchy, section 7).
    pub fn set_display_name(
        &mut self,
        display_name: &str,
        created: Timestamp,
    ) -> Result<(), Error> {
        let resource = self.shared_resource().ok_or(Error::NoWorkspace)?;
        if !self.view.as_ref().is_some_and(|v| v.is_v2()) {
            return Err(Error::Refused("workspace migration required"));
        }
        let signer = self.signer()?;
        let (rk_id, key) = self.current_key(resource)?;
        let connection = self.store.connection();
        let mut base = b"guest-profile-v2:".to_vec();
        base.extend_from_slice(&self.certificate_hash.0);
        base.extend_from_slice(&rk_id.0);
        let generation =
            counters::reserve(connection, &base, aead::GUEST_DISPLAY_NAME_V2.as_str(), 1)?;
        let profile = seal_guest_profile_v2(
            self.workspace,
            resource,
            rk_id,
            signer,
            display_name,
            &key,
            generation,
            &self.signing,
        )?;
        outbox::queue(
            connection,
            Scope::Workspace(self.workspace),
            &Submission {
                objects: vec![AnyObject::GuestProfileV2(profile).to_object()],
            },
            created,
        )?;
        secrets::put(connection, name::DISPLAY_NAME, display_name.as_bytes())?;
        Ok(())
    }

    /// The display names that the guests of links covering the shared
    /// resource published, by guest certificate hash; the latest wins.
    pub fn guest_names(&self) -> Result<BTreeMap<Hash, String>, Error> {
        let mut names = BTreeMap::new();
        let (Some(view), Some(resource)) = (&self.view, self.shared_resource()) else {
            return Ok(names);
        };
        let (kind, id) = Scope::Workspace(self.workspace).key();
        let mut statement = self.store.connection().prepare_cached(
            "SELECT position, part, object FROM objects
             WHERE scope_kind = ?1 AND scope_id = ?2
               AND object_type IN (?4, ?5) AND status = ?3",
        )?;
        let rows = statement.query_map(
            params![
                kind,
                id.as_slice(),
                Status::Accepted as i64,
                ObjectType::GuestProfile.value() as i64,
                ObjectType::GuestProfileV2.value() as i64,
            ],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            },
        )?;
        let mut raw_rows = Vec::new();
        for row in rows {
            raw_rows.push(row?);
        }
        raw_rows.sort_by_key(|(pos, part, _)| (*pos, *part));
        for (_, _, bytes) in raw_rows {
            let Ok(object) = decode::<Object>(&bytes) else {
                continue;
            };
            match object.parse() {
                Ok(AnyObject::GuestProfile(profile)) => {
                    let Some(certificate) =
                        view.directory().guests.get(&profile.tbs.guest_certificate)
                    else {
                        continue;
                    };
                    let version =
                        document::version(self.workspace, resource, profile.tbs.key_version);
                    let Some(key) = document::resource_key(
                        self.store.connection(),
                        self.workspace,
                        resource,
                        profile.tbs.key_version,
                    )?
                    else {
                        continue;
                    };
                    let metadata_key = derived_key(&key, DerivedKey::Metadata, &version)?;
                    if let Ok(name) =
                        open_guest_profile(&profile, certificate, resource, &metadata_key)
                    {
                        names.insert(profile.tbs.guest_certificate, name);
                    }
                }
                Ok(AnyObject::GuestProfileV2(profile)) => {
                    let Some(certificate) =
                        view.directory().guests.get(&profile.tbs.signer.certificate)
                    else {
                        continue;
                    };
                    let Some(key) = crate::federation::load_resource_key_in(
                        self.store.connection(),
                        self.workspace,
                        profile.tbs.resource,
                        profile.tbs.resource_key_id,
                    )?
                    else {
                        continue;
                    };
                    if let Ok(name) =
                        open_guest_profile_v2(&profile, &certificate.tbs.signing_key, &key)
                    {
                        names.insert(profile.tbs.signer.certificate, name);
                    }
                }
                _ => {}
            }
        }
        Ok(names)
    }
}
