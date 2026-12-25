//! The verified state of a workspace, against which submitted and received
//! objects are evaluated (sync, sections 6 and 7).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::object::{AnyObject, Object, ObjectType, Submission};
use crate::acceptance::{AcceptError, Context, ResourceKeyVersions, Verified};
use crate::account::AccountLog;
use crate::authorization::{AuthorizationEntry, AuthorizationLog, EntryError, Operation};
use crate::content::ContentHeader;
use crate::keys::{GuestCertificate, ResourceKeyBatch, ResourceKeyItem, guest_certificate_hash};
use crate::wire::{Hash, Id, encode};

/// Why a submission is rejected (sync, section 6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejection {
    /// An authorization log entry does not follow the last entry, whose
    /// sequence number is given.
    Conflict { sequence: u64 },
    /// A content header repeats a sequence number with different bytes.
    Duplicate,
    /// The object refers to a state that is not stored.
    Pending,
    /// The signer is not entitled to the object.
    Forbidden,
    /// The object fails to decode or verify, or belongs elsewhere.
    Invalid,
}

impl Rejection {
    /// The reason of the reply.
    pub const fn reason(self) -> &'static str {
        match self {
            Self::Conflict { .. } => "conflict",
            Self::Duplicate => "duplicate",
            Self::Pending => "pending",
            Self::Forbidden => "forbidden",
            Self::Invalid => "invalid",
        }
    }
}

impl From<AcceptError> for Rejection {
    fn from(error: AcceptError) -> Self {
        match error {
            AcceptError::Pending => Self::Pending,
            AcceptError::InvalidSigner
            | AcceptError::StaleAccountState
            | AcceptError::Forbidden
            | AcceptError::Discarded
            | AcceptError::Deleted => Self::Forbidden,
            AcceptError::Conflict
            | AcceptError::InvalidSignature
            | AcceptError::WrongKeyVersion
            | AcceptError::Expired
            | AcceptError::Invalid => Self::Invalid,
        }
    }
}

/// What the server records about an admitted object to store and deliver it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// The resources the object belongs to.
    pub resources: Vec<Id>,
    pub signer_certificate: Option<Hash>,
    pub header_sequence: Option<u64>,
    /// The account the object is addressed to.
    pub recipient_account: Option<Id>,
    /// The guest certificate the object is addressed to.
    pub recipient_guest: Option<Hash>,
    pub link: Option<Id>,
    /// The accounts an authorization log entry names: its author and the
    /// account it adds, changes, or removes.
    pub accounts: Vec<Id>,
    /// The content-addressed entry hash for v2 DAG authorization entries.
    pub entry_hash: Option<Hash>,
}

/// An admitted object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Admitted {
    pub object_type: ObjectType,
    pub summary: Summary,
    /// The object repeats one already stored, with the same bytes.
    pub existing: bool,
}

/// The accepted key items of a resource and the versions they produce. The
/// header of a batch, with its signature, is shared by all its items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResourceEntry {
    pub(crate) items: Vec<(Arc<ResourceKeyBatch>, ResourceKeyItem)>,
    pub(crate) versions: ResourceKeyVersions,
}

/// A change made while evaluating a submission, to undo it on rejection.
enum Undo {
    Entries(usize),
    Items(Id),
    /// The number of link key entries each resource had before.
    LinkKeys(Vec<(Id, usize)>),
    Guest(Hash),
    Sequence((Id, Hash, u64)),
    Versions(Id, ResourceKeyVersions),
}

/// The verified logs and key items of one workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceView {
    pub(crate) log: AuthorizationLog,
    pub(crate) directory: Verified,
    pub(crate) resources: BTreeMap<Id, ResourceEntry>,
    /// For each resource, the link and key version of every item of accepted
    /// link keys. Each link key record is accepted once, when it is admitted;
    /// its acceptance depends only on the logs, which never change it later.
    pub(crate) link_items: BTreeMap<Id, Vec<(Id, u64)>>,
    pub(crate) sequences: BTreeMap<(Id, Hash, u64), Hash>,
    pub(crate) track_sequences: bool,
    /// Whether resource key excerpts are admitted, for a guest's view of the
    /// objects its link channel delivers (sync, section 9.3).
    pub(crate) excerpts: bool,
}

impl WorkspaceView {
    /// The view of a workspace from its creation entry, with the verified
    /// account logs of its principals.
    pub fn create(
        entry: &AuthorizationEntry,
        accounts: BTreeMap<Id, AccountLog>,
    ) -> Result<Self, Rejection> {
        let directory = Verified {
            accounts,
            guests: BTreeMap::new(),
        };
        let log = AuthorizationLog::create(entry, &directory).map_err(entry_rejection)?;
        Ok(Self {
            log,
            directory,
            resources: BTreeMap::new(),
            link_items: BTreeMap::new(),
            sequences: BTreeMap::new(),
            track_sequences: true,
            excerpts: false,
        })
    }

    /// Admits resource key excerpts in place of whole resource key batches,
    /// as a guest receives them. The server's views never admit excerpts:
    /// only the server creates them, from batches it holds.
    pub fn for_guest(mut self) -> Self {
        self.excerpts = true;
        self
    }

    /// Stops recording the header sequence numbers of content changes, for a
    /// holder that detects repeated sequence numbers itself, such as the
    /// server's database. Resubmissions are then not recognized here.
    pub fn without_sequence_tracking(mut self) -> Self {
        self.track_sequences = false;
        self.sequences.clear();
        self
    }

    /// The verified authorization log.
    pub fn log(&self) -> &AuthorizationLog {
        &self.log
    }

    /// The verified account logs and guest certificates.
    pub fn directory(&self) -> &Verified {
        &self.directory
    }

    /// The accepted key versions of a resource.
    pub fn resource_keys(&self, resource: &Id) -> Option<&ResourceKeyVersions> {
        self.resources.get(resource).map(|entry| &entry.versions)
    }

    /// The index in `snapshots` of the base snapshot of a resource
    /// (authorization, section 7), if any snapshot is eligible.
    pub fn base_snapshot(
        &self,
        resource: &Id,
        snapshots: &[crate::content::Snapshot],
    ) -> Option<usize> {
        let keys = self.resource_keys(resource)?;
        let context = Context::new(&self.log, &self.directory);
        let base = context.base_snapshot(snapshots, keys)?;
        snapshots
            .iter()
            .position(|snapshot| std::ptr::eq(snapshot, base))
    }

    /// Replaces the account log of `account` with a verified log that extends
    /// the one held, and re-evaluates nothing else: acceptance of stored
    /// objects never depends on later account records.
    pub fn update_account(&mut self, log: AccountLog) {
        self.directory.accounts.insert(log.account(), log);
    }

    /// Evaluates a submission without changing the view.
    pub fn evaluate(
        &mut self,
        submission: &Submission,
    ) -> Result<Vec<Admitted>, (usize, Rejection)> {
        let mut undo = Vec::new();
        let result = self.admit_all(submission, &mut undo);
        self.undo(undo);
        result
    }

    /// Evaluates a submission and, if every object is admitted, applies it.
    /// A rejected submission leaves the view unchanged.
    pub fn apply(&mut self, submission: &Submission) -> Result<Vec<Admitted>, (usize, Rejection)> {
        let mut undo = Vec::new();
        let result = self.admit_all(submission, &mut undo);
        if result.is_err() {
            self.undo(undo);
        }
        result
    }

    fn admit_all(
        &mut self,
        submission: &Submission,
        undo: &mut Vec<Undo>,
    ) -> Result<Vec<Admitted>, (usize, Rejection)> {
        submission
            .objects
            .iter()
            .enumerate()
            .map(|(index, object)| {
                self.admit(object, undo)
                    .map_err(|rejection| (index, rejection))
            })
            .collect()
    }

    fn undo(&mut self, undo: Vec<Undo>) {
        for change in undo.into_iter().rev() {
            match change {
                Undo::Entries(len) => self.log.truncate(len),
                Undo::Items(resource) => {
                    let entry = self.resources.get_mut(&resource).expect("resource");
                    entry.items.pop();
                    if entry.items.is_empty() {
                        self.resources.remove(&resource);
                    }
                }
                Undo::LinkKeys(lengths) => {
                    for (resource, length) in lengths {
                        if length == 0 {
                            self.link_items.remove(&resource);
                        } else if let Some(items) = self.link_items.get_mut(&resource) {
                            items.truncate(length);
                        }
                    }
                }
                Undo::Guest(hash) => {
                    self.directory.guests.remove(&hash);
                }
                Undo::Sequence(key) => {
                    self.sequences.remove(&key);
                }
                Undo::Versions(resource, versions) => {
                    if let Some(entry) = self.resources.get_mut(&resource) {
                        entry.versions = versions;
                    }
                }
            }
        }
    }

    fn admit(&mut self, object: &Object, undo: &mut Vec<Undo>) -> Result<Admitted, Rejection> {
        let parsed = object.parse().map_err(|_| Rejection::Invalid)?;
        let mut summary = Summary::default();
        let mut existing = false;
        match &parsed {
            AnyObject::AuthorizationEntry(entry) => {
                let len = self.log.len();
                self.log
                    .apply(entry, &self.directory)
                    .map_err(|error| match error {
                        EntryError::WrongSequence { .. } | EntryError::BrokenChain => {
                            Rejection::Conflict {
                                sequence: self.log.current().sequence(),
                            }
                        }
                        other => entry_rejection(other),
                    })?;
                undo.push(Undo::Entries(len));
                summary.signer_certificate = Some(entry.tbs.author_certificate);
                summary.accounts.push(entry.tbs.author_account);
                match &entry.tbs.operation {
                    Operation::AddMember(operation) => summary.accounts.push(operation.account),
                    Operation::ChangeMemberRole(operation) => {
                        summary.accounts.push(operation.account)
                    }
                    Operation::RemoveMember(operation) => summary.accounts.push(operation.account),
                    _ => {}
                }
                summary.accounts.dedup();
            }
            AnyObject::ResourceKeys(keys) => {
                Context::new(&self.log, &self.directory).accept_resource_key_batch(keys)?;
                let batch = Arc::new(keys.batch.clone());
                for item in &keys.items {
                    let resource = item.resource;
                    summary.resources.push(resource);
                    self.resources
                        .entry(resource)
                        .or_insert_with(|| ResourceEntry {
                            items: Vec::new(),
                            versions: ResourceKeyVersions {
                                resource,
                                versions: Vec::new(),
                                links: BTreeMap::new(),
                            },
                        })
                        .items
                        .push((Arc::clone(&batch), item.clone()));
                    undo.push(Undo::Items(resource));
                    self.reevaluate(resource, undo)?;
                }
                summary.signer_certificate = Some(keys.batch.tbs.signer.certificate);
            }
            AnyObject::ResourceKeyExcerpt(excerpt) if self.excerpts => {
                Context::new(&self.log, &self.directory).accept_resource_key_excerpt(excerpt)?;
                let resource = excerpt.item.resource;
                self.resources
                    .entry(resource)
                    .or_insert_with(|| ResourceEntry {
                        items: Vec::new(),
                        versions: ResourceKeyVersions {
                            resource,
                            versions: Vec::new(),
                            links: BTreeMap::new(),
                        },
                    })
                    .items
                    .push((Arc::new(excerpt.batch.clone()), excerpt.item.clone()));
                undo.push(Undo::Items(resource));
                self.reevaluate(resource, undo)?;
                summary.resources.push(resource);
                summary.signer_certificate = Some(excerpt.batch.tbs.signer.certificate);
            }
            AnyObject::LinkKeys(record) => {
                Context::new(&self.log, &self.directory).accept_link_keys(record)?;
                let mut lengths = BTreeMap::new();
                for item in &record.tbs.items {
                    let entries = self.link_items.entry(item.resource).or_default();
                    lengths.entry(item.resource).or_insert(entries.len());
                    entries.push((record.tbs.link, item.version));
                }
                undo.push(Undo::LinkKeys(lengths.into_iter().collect()));
                let mut resources: Vec<Id> =
                    record.tbs.items.iter().map(|item| item.resource).collect();
                resources.dedup();
                for resource in &resources {
                    if self.resources.contains_key(resource) {
                        self.reevaluate(*resource, undo)?;
                    }
                }
                summary.resources = resources;
                summary.link = Some(record.tbs.link);
                summary.signer_certificate = Some(record.tbs.signer.certificate);
            }
            AnyObject::GuestCertificate(certificate) => {
                self.check_guest_certificate(certificate)?;
                let hash = self.add_guest(certificate.clone());
                undo.push(Undo::Guest(hash));
                summary.link = Some(certificate.tbs.link);
                summary.recipient_guest = Some(hash);
            }
            AnyObject::GuestProfile(profile) => {
                Context::new(&self.log, &self.directory).accept_guest_profile(profile)?;
                summary.link = Some(profile.tbs.link);
                summary.signer_certificate = Some(profile.tbs.guest_certificate);
            }
            AnyObject::WorkspaceKeyDelivery(delivery) => {
                Context::new(&self.log, &self.directory).accept_workspace_key_delivery(delivery)?;
                summary.recipient_account = Some(delivery.tbs.context.recipient_account);
                summary.signer_certificate = Some(delivery.tbs.signer.certificate);
            }
            AnyObject::AuditKeyDelivery(delivery) => {
                Context::new(&self.log, &self.directory).accept_audit_key_delivery(delivery)?;
                summary.recipient_account = Some(delivery.tbs.context.recipient_account);
                summary.signer_certificate = Some(delivery.tbs.signer.certificate);
            }
            AnyObject::GuestKeyDelivery(delivery) => {
                Context::new(&self.log, &self.directory).accept_guest_key_delivery(delivery)?;
                summary.recipient_guest = Some(delivery.tbs.context.guest_certificate);
                summary.link = Some(delivery.tbs.context.link);
                summary.signer_certificate = Some(delivery.tbs.signer.certificate);
            }
            AnyObject::UpdateBatch(batch) => {
                existing =
                    self.admit_content(&batch.tbs.header, object, undo, |context, keys| {
                        context.accept_update_batch(batch, keys, None).map(|_| ())
                    })?;
                content_summary(&mut summary, &batch.tbs.header);
            }
            AnyObject::Snapshot(snapshot) => {
                existing =
                    self.admit_content(&snapshot.tbs.header, object, undo, |context, keys| {
                        context.accept_snapshot(snapshot, keys, None).map(|_| ())
                    })?;
                content_summary(&mut summary, &snapshot.tbs.header);
            }
            AnyObject::AttachmentManifest(manifest) => {
                existing =
                    self.admit_content(&manifest.tbs.header, object, undo, |context, keys| {
                        context.accept_attachment(manifest, keys, None).map(|_| ())
                    })?;
                content_summary(&mut summary, &manifest.tbs.header);
            }
            AnyObject::CommentEvent(event) => {
                // The author of the comment acted on is resolved by clients;
                // the server checks the signer's permission to comment.
                existing =
                    self.admit_content(&event.tbs.header, object, undo, |context, keys| {
                        let author = context.signer(&event.tbs.header.signer)?.principal;
                        context
                            .accept_comment_event(event, Some(author), keys, None)
                            .map(|_| ())
                    })?;
                content_summary(&mut summary, &event.tbs.header);
            }
            AnyObject::AuditEntry(entry) => {
                Context::new(&self.log, &self.directory).accept_audit_entry(entry)?;
                summary.signer_certificate = Some(entry.tbs.context.signer.certificate);
            }
            AnyObject::MemberProfile(profile) => {
                Context::new(&self.log, &self.directory).accept_member_profile(profile)?;
                summary.signer_certificate = Some(profile.tbs.signer.certificate);
            }
            AnyObject::Notification(notification) => {
                Context::new(&self.log, &self.directory).accept_notification(notification)?;
                summary.recipient_account = Some(notification.tbs.context.recipient_account);
                summary.signer_certificate = Some(notification.tbs.context.signer.certificate);
            }
            AnyObject::ResourceKeyExcerpt(_)
            | AnyObject::AccountRecord(_)
            | AnyObject::RecoveryBackup(_)
            | AnyObject::EnrollmentRequest(_)
            | AnyObject::EnrollmentResponse(_)
            | AnyObject::EnrollmentReveal(_)
            | AnyObject::EnrollmentDecline(_)
            | AnyObject::AccountSecrets(_)
            | AnyObject::ScopedKeysDelivery(_)
            | AnyObject::ScopedKeysDeliveryV2(_)
            | AnyObject::AccountPreferences(_)
            | AnyObject::AuthorizationEntryV2(_)
            | AnyObject::WorkspaceKeyDeliveryV2(_)
            | AnyObject::AuditKeyDeliveryV2(_)
            | AnyObject::ResourceKeysV2(_)
            | AnyObject::ResourceKeyExcerptV2(_)
            | AnyObject::LinkKeysV2(_)
            | AnyObject::GuestProfileV2(_)
            | AnyObject::GuestKeyDeliveryV2(_)
            | AnyObject::UpdateBatchV2(_)
            | AnyObject::SnapshotV2(_)
            | AnyObject::AttachmentManifestV2(_)
            | AnyObject::CommentEventV2(_)
            | AnyObject::AuditEntryV2(_)
            | AnyObject::NotificationV2(_)
            | AnyObject::MemberProfileV2(_)
            | AnyObject::ResourceTrashEvent(_)
            | AnyObject::ResourcePurgeTombstone(_) => return Err(Rejection::Invalid),
        }
        Ok(Admitted {
            object_type: object.object_type,
            summary,
            existing,
        })
    }

    /// Admits a content change: its acceptance, and the uniqueness of its
    /// header sequence number. Returns whether it repeats a stored object.
    fn admit_content(
        &mut self,
        header: &ContentHeader,
        object: &Object,
        undo: &mut Vec<Undo>,
        accept: impl FnOnce(&Context<'_, Verified>, &ResourceKeyVersions) -> Result<(), AcceptError>,
    ) -> Result<bool, Rejection> {
        let key = (header.resource, header.signer.certificate, header.sequence);
        let digest = self.track_sequences.then(|| object_hash(object));
        if let (Some(stored), Some(digest)) = (self.sequences.get(&key), digest) {
            return if *stored == digest {
                Ok(true)
            } else {
                Err(Rejection::Duplicate)
            };
        }
        let keys = self
            .resources
            .get(&header.resource)
            .map(|entry| &entry.versions)
            .ok_or(Rejection::Pending)?;
        accept(&Context::new(&self.log, &self.directory), keys)?;
        if let Some(digest) = digest {
            self.sequences.insert(key, digest);
            undo.push(Undo::Sequence(key));
        }
        Ok(false)
    }

    /// Evaluates the key items of a resource again after a change to its
    /// items or to the link keys that cover it.
    fn reevaluate(&mut self, resource: Id, undo: &mut Vec<Undo>) -> Result<(), Rejection> {
        let entry = self.resources.get(&resource).expect("resource");
        let context = Context::new(&self.log, &self.directory);
        let verified: Vec<_> = entry
            .items
            .iter()
            .map(|(batch, item)| crate::acceptance::VerifiedItem::trusted(batch, item))
            .collect();
        let mut links: BTreeMap<Id, BTreeSet<u64>> = BTreeMap::new();
        for (link, version) in self.link_items.get(&resource).into_iter().flatten() {
            links.entry(*link).or_default().insert(*version);
        }
        let versions = context
            .accept_resource_key_items(resource, &verified, links)
            .map_err(|(_, _, error)| error)?;
        let previous = std::mem::replace(
            &mut self
                .resources
                .get_mut(&resource)
                .expect("resource")
                .versions,
            versions,
        );
        undo.push(Undo::Versions(resource, previous));
        Ok(())
    }

    /// The number of distinct batch headers the view stores.
    #[cfg(test)]
    pub(crate) fn batch_header_count(&self) -> usize {
        let mut headers: Vec<*const ResourceKeyBatch> = self
            .resources
            .values()
            .flat_map(|entry| entry.items.iter().map(|(batch, _)| Arc::as_ptr(batch)))
            .collect();
        headers.sort();
        headers.dedup();
        headers.len()
    }

    fn check_guest_certificate(&self, certificate: &GuestCertificate) -> Result<(), Rejection> {
        let state = self.log.current();
        if certificate.tbs.workspace != state.workspace() {
            return Err(Rejection::Invalid);
        }
        let link = state
            .links()
            .get(&certificate.tbs.link)
            .ok_or(Rejection::Pending)?;
        if link.revoked() {
            return Err(Rejection::Forbidden);
        }
        if !certificate.tbs.matches_link(link.level, link.expires) {
            return Err(Rejection::Invalid);
        }
        crate::keys::verify_guest_certificate(certificate, &link.grant_key)
            .map_err(|_| Rejection::Invalid)
    }

    fn add_guest(&mut self, certificate: GuestCertificate) -> Hash {
        let hash = guest_certificate_hash(&certificate);
        self.directory.guests.insert(hash, certificate);
        hash
    }
}

fn content_summary(summary: &mut Summary, header: &ContentHeader) {
    summary.resources = vec![header.resource];
    summary.signer_certificate = Some(header.signer.certificate);
    summary.header_sequence = Some(header.sequence);
}

/// A digest of an object's encoding, to recognize a resubmission.
fn object_hash(object: &Object) -> Hash {
    Hash(crate::suite::hash::sha384(&[&encode(object)]))
}

fn entry_rejection(error: EntryError) -> Rejection {
    match error {
        EntryError::UnknownAccountState => Rejection::Pending,
        EntryError::NotMember
        | EntryError::Forbidden
        | EntryError::InvalidCertificate
        | EntryError::AccountStateDecreased
        | EntryError::NoOwner
        | EntryError::Deleted => Rejection::Forbidden,
        EntryError::WrongSequence { .. } | EntryError::BrokenChain => {
            Rejection::Conflict { sequence: 0 }
        }
        _ => Rejection::Invalid,
    }
}
