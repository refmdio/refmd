//! Stored objects and channel messages (sync, sections 3 and 4).

use crate::account::{
    AccountPreferences, AccountRecord, AccountSecretsContext, EnrollmentDecline, EnrollmentRequest,
    EnrollmentResponse, EnrollmentReveal, RecoveryBackup,
};
use crate::authorization::AuthorizationEntry;
use crate::content::{
    AttachmentManifest, AuditEntry, CommentEvent, MemberProfile, Notification, Snapshot,
    UpdateBatch,
};
use crate::federation::{
    AttachmentManifestV2, AuditEntryV2, AuditKeyDeliveryV2, AuthorizationEntryV2, CommentEventV2,
    GuestKeyDeliveryV2, GuestProfileV2, LinkKeysV2, MemberProfileV2, NotificationV2,
    ResourceKeyExcerptV2, ResourceKeysV2, ResourcePurgeTombstone, ResourceTrashEvent,
    ScopedKeysDeliveryV2, SnapshotV2, UpdateBatchV2, WorkspaceKeyDeliveryV2,
};
use crate::keys::{
    AuditKeyDelivery, GuestCertificate, GuestKeyDelivery, GuestProfile, LinkKeys,
    ResourceKeyExcerpt, ResourceKeys, ScopedKeysDelivery, WorkspaceKeyDelivery,
};
use crate::wire::{
    Decode, Encode, Error, HpkeCiphertext, Id, Reader, Timestamp, Writer, decode, encode,
};

/// The largest object.
pub const MAX_OBJECT_SIZE: u64 = 1 << 23;

macro_rules! object_types {
    ($($variant:ident($type:ty) = $value:literal, $scope:ident;)+) => {
        /// `ObjectType`.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum ObjectType {
            $($variant,)+
        }

        impl ObjectType {
            /// Every object type.
            pub const ALL: &[Self] = &[$(Self::$variant,)+];

            /// The encoded value.
            pub const fn value(self) -> u16 {
                match self {
                    $(Self::$variant => $value,)+
                }
            }

            /// The type with encoded value `value`.
            pub fn from_value(value: u16) -> Result<Self, Error> {
                match value {
                    $($value => Ok(Self::$variant),)+
                    other => Err(Error::InvalidEnumeration(other)),
                }
            }

            /// The scope that objects of this type belong to.
            pub const fn scope(self) -> ScopeKind {
                match self {
                    $(Self::$variant => ScopeKind::$scope,)+
                }
            }
        }

        /// A decoded object.
        #[derive(Clone, Debug, PartialEq, Eq)]
        pub enum AnyObject {
            $($variant($type),)+
        }

        impl AnyObject {
            /// The object's type.
            pub fn object_type(&self) -> ObjectType {
                match self {
                    $(Self::$variant(_) => ObjectType::$variant,)+
                }
            }

            /// Wraps the object's encoding.
            pub fn to_object(&self) -> Object {
                let bytes = match self {
                    $(Self::$variant(value) => encode(value),)+
                };
                Object { object_type: self.object_type(), bytes }
            }
        }

        impl Object {
            /// Decodes the structure the object carries, canonically.
            pub fn parse(&self) -> Result<AnyObject, Error> {
                match self.object_type {
                    $(ObjectType::$variant => Ok(AnyObject::$variant(decode(&self.bytes)?)),)+
                }
            }
        }
    };
}

impl ObjectType {
    /// Whether admitting an object of this type changes a workspace view's
    /// state: the authorization log, resource key versions, link keys, or
    /// guest certificates. Other objects are evaluated against that state and
    /// change only the header sequence numbers that a view tracks for
    /// resubmissions, which a view created with
    /// [`super::WorkspaceView::without_sequence_tracking`] does not.
    pub const fn changes_view(self) -> bool {
        matches!(
            self,
            Self::AuthorizationEntry
                | Self::ResourceKeys
                | Self::LinkKeys
                | Self::GuestCertificate
                | Self::AuthorizationEntryV2
                | Self::ResourceKeysV2
                | Self::ResourceKeyExcerptV2
                | Self::LinkKeysV2
                | Self::ResourcePurgeTombstone
                | Self::ResourceTrashEvent
        )
    }

    /// Whether this object type belongs to the v2 Content-Addressed Key DAG
    /// protocol (never delivered to legacy v1 clients).
    pub const fn is_v2(self) -> bool {
        matches!(
            self,
            Self::ScopedKeysDeliveryV2
                | Self::AuthorizationEntryV2
                | Self::WorkspaceKeyDeliveryV2
                | Self::AuditKeyDeliveryV2
                | Self::ResourceKeysV2
                | Self::ResourceKeyExcerptV2
                | Self::LinkKeysV2
                | Self::GuestProfileV2
                | Self::GuestKeyDeliveryV2
                | Self::UpdateBatchV2
                | Self::SnapshotV2
                | Self::AttachmentManifestV2
                | Self::CommentEventV2
                | Self::AuditEntryV2
                | Self::NotificationV2
                | Self::MemberProfileV2
                | Self::ResourceTrashEvent
                | Self::ResourcePurgeTombstone
        )
    }
}

impl Submission {
    /// Whether any object of the submission changes a workspace view's state
    /// ([`ObjectType::changes_view`]). A submission that does not can be
    /// evaluated concurrently against the same state.
    pub fn changes_view(&self) -> bool {
        self.objects
            .iter()
            .any(|object| object.object_type.changes_view())
    }
}

/// Whether an object belongs to an account or a workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeKind {
    Account,
    Workspace,
}

object_types! {
    AccountRecord(AccountRecord) = 1, Account;
    RecoveryBackup(RecoveryBackup) = 2, Account;
    EnrollmentRequest(EnrollmentRequest) = 3, Account;
    EnrollmentResponse(EnrollmentResponse) = 4, Account;
    EnrollmentReveal(EnrollmentReveal) = 5, Account;
    AccountSecrets(AccountSecretsTransfer) = 6, Account;
    ScopedKeysDelivery(ScopedKeysDelivery) = 7, Account;
    EnrollmentDecline(EnrollmentDecline) = 8, Account;
    AccountPreferences(AccountPreferences) = 9, Account;
    ScopedKeysDeliveryV2(ScopedKeysDeliveryV2) = 10, Account;
    AuthorizationEntry(AuthorizationEntry) = 16, Workspace;
    WorkspaceKeyDelivery(WorkspaceKeyDelivery) = 17, Workspace;
    AuditKeyDelivery(AuditKeyDelivery) = 18, Workspace;
    ResourceKeys(ResourceKeys) = 19, Workspace;
    ResourceKeyExcerpt(ResourceKeyExcerpt) = 20, Workspace;
    LinkKeys(LinkKeys) = 21, Workspace;
    GuestCertificate(GuestCertificate) = 22, Workspace;
    GuestProfile(GuestProfile) = 23, Workspace;
    GuestKeyDelivery(GuestKeyDelivery) = 24, Workspace;
    UpdateBatch(UpdateBatch) = 25, Workspace;
    Snapshot(Snapshot) = 26, Workspace;
    AttachmentManifest(AttachmentManifest) = 27, Workspace;
    CommentEvent(CommentEvent) = 28, Workspace;
    AuditEntry(AuditEntry) = 29, Workspace;
    Notification(Notification) = 30, Workspace;
    MemberProfile(MemberProfile) = 31, Workspace;
    AuthorizationEntryV2(AuthorizationEntryV2) = 32, Workspace;
    WorkspaceKeyDeliveryV2(WorkspaceKeyDeliveryV2) = 33, Workspace;
    AuditKeyDeliveryV2(AuditKeyDeliveryV2) = 34, Workspace;
    ResourceKeysV2(ResourceKeysV2) = 35, Workspace;
    ResourceKeyExcerptV2(ResourceKeyExcerptV2) = 36, Workspace;
    LinkKeysV2(LinkKeysV2) = 37, Workspace;
    GuestProfileV2(GuestProfileV2) = 38, Workspace;
    GuestKeyDeliveryV2(GuestKeyDeliveryV2) = 39, Workspace;
    UpdateBatchV2(UpdateBatchV2) = 40, Workspace;
    SnapshotV2(SnapshotV2) = 41, Workspace;
    AttachmentManifestV2(AttachmentManifestV2) = 42, Workspace;
    CommentEventV2(CommentEventV2) = 43, Workspace;
    AuditEntryV2(AuditEntryV2) = 44, Workspace;
    NotificationV2(NotificationV2) = 45, Workspace;
    MemberProfileV2(MemberProfileV2) = 46, Workspace;
    ResourceTrashEvent(ResourceTrashEvent) = 47, Workspace;
    ResourcePurgeTombstone(ResourcePurgeTombstone) = 48, Workspace;
}

/// `Object`: an encoded structure with its type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Object {
    pub object_type: ObjectType,
    pub bytes: Vec<u8>,
}

/// `StoredObject`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredObject {
    pub position: u64,
    pub stored: Timestamp,
    pub object: Object,
}

/// `Submission`: objects stored atomically, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Submission {
    pub objects: Vec<Object>,
}

impl Submission {
    /// Extracts up to `limit` distinct account IDs (in encounter order)
    /// referenced by authorization or key-delivery objects inside this
    /// submission so a server can preload verified account logs before
    /// evaluating the batch.
    pub fn referenced_accounts(&self, limit: usize) -> Vec<Id> {
        let mut seen = std::collections::BTreeSet::new();
        let mut ordered = Vec::new();
        fn record(
            id: Id,
            limit: usize,
            seen: &mut std::collections::BTreeSet<Id>,
            ordered: &mut Vec<Id>,
        ) {
            if ordered.len() < limit && seen.insert(id) {
                ordered.push(id);
            }
        }
        for object in &self.objects {
            if ordered.len() >= limit {
                break;
            }
            if !matches!(
                object.object_type,
                ObjectType::AuthorizationEntry
                    | ObjectType::WorkspaceKeyDelivery
                    | ObjectType::AuditKeyDelivery
                    | ObjectType::AuthorizationEntryV2
                    | ObjectType::WorkspaceKeyDeliveryV2
                    | ObjectType::AuditKeyDeliveryV2
            ) {
                continue;
            }
            let Ok(parsed) = object.parse() else {
                continue;
            };
            match parsed {
                AnyObject::AuthorizationEntryV2(entry) => {
                    record(entry.tbs.author_account, limit, &mut seen, &mut ordered);
                    match &entry.tbs.operation {
                        crate::federation::OperationV2::AddMember(op) => {
                            record(op.account, limit, &mut seen, &mut ordered)
                        }
                        crate::federation::OperationV2::AcceptInvite(op) => {
                            record(
                                op.invite.tbs.inviter_account,
                                limit,
                                &mut seen,
                                &mut ordered,
                            );
                            record(
                                op.acceptance.tbs.invitee_account,
                                limit,
                                &mut seen,
                                &mut ordered,
                            );
                        }
                        crate::federation::OperationV2::ChangeMemberRole(op) => {
                            record(op.account, limit, &mut seen, &mut ordered)
                        }
                        crate::federation::OperationV2::RemoveMember(op) => {
                            record(op.account, limit, &mut seen, &mut ordered)
                        }
                        _ => {}
                    }
                }
                AnyObject::WorkspaceKeyDeliveryV2(d) => record(
                    d.tbs.context.recipient_account,
                    limit,
                    &mut seen,
                    &mut ordered,
                ),
                AnyObject::AuditKeyDeliveryV2(d) => record(
                    d.tbs.context.recipient_account,
                    limit,
                    &mut seen,
                    &mut ordered,
                ),
                AnyObject::AuthorizationEntry(entry) => {
                    record(entry.tbs.author_account, limit, &mut seen, &mut ordered);
                    match &entry.tbs.operation {
                        crate::authorization::Operation::AddMember(op) => {
                            record(op.account, limit, &mut seen, &mut ordered)
                        }
                        crate::authorization::Operation::ChangeMemberRole(op) => {
                            record(op.account, limit, &mut seen, &mut ordered)
                        }
                        crate::authorization::Operation::RemoveMember(op) => {
                            record(op.account, limit, &mut seen, &mut ordered)
                        }
                        _ => {}
                    }
                }
                AnyObject::WorkspaceKeyDelivery(d) => record(
                    d.tbs.context.recipient_account,
                    limit,
                    &mut seen,
                    &mut ordered,
                ),
                AnyObject::AuditKeyDelivery(d) => record(
                    d.tbs.context.recipient_account,
                    limit,
                    &mut seen,
                    &mut ordered,
                ),
                _ => {}
            }
        }
        ordered
    }
}

/// `ObjectBatch`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectBatch {
    pub objects: Vec<StoredObject>,
    pub caught_up: bool,
}

/// `AccountSecretsTransfer`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountSecretsTransfer {
    pub context: AccountSecretsContext,
    pub sealed: HpkeCiphertext,
}

/// `ResourceObjectsRequest`: the retained objects of a resource after a
/// position (sync, section 4.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResourceObjectsRequest {
    pub resource: Id,
    pub after: u64,
}

impl Encode for ObjectType {
    fn encode(&self, writer: &mut Writer) {
        writer.u16(self.value());
    }
}

impl Decode for ObjectType {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Self::from_value(reader.u16()?)
    }
}

impl Encode for Object {
    fn encode(&self, writer: &mut Writer) {
        self.object_type.encode(writer);
        writer.opaque(MAX_OBJECT_SIZE, &self.bytes);
    }
}

impl Decode for Object {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            object_type: ObjectType::decode(reader)?,
            bytes: reader.opaque(1, MAX_OBJECT_SIZE)?.to_vec(),
        })
    }
}

impl Encode for StoredObject {
    fn encode(&self, writer: &mut Writer) {
        writer.u64(self.position);
        writer.u64(self.stored);
        self.object.encode(writer);
    }
}

impl Decode for StoredObject {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            position: reader.u64()?,
            stored: reader.u64()?,
            object: Object::decode(reader)?,
        })
    }
}

impl Encode for Submission {
    fn encode(&self, writer: &mut Writer) {
        writer.vector(0xffff_ffff, &self.objects);
    }
}

impl Decode for Submission {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            objects: reader.vector(1, 0xffff_ffff)?,
        })
    }
}

impl Encode for ObjectBatch {
    fn encode(&self, writer: &mut Writer) {
        writer.vector(0xffff_ffff, &self.objects);
        writer.u8(u8::from(self.caught_up));
    }
}

impl ObjectBatch {
    /// Decodes an `ObjectBatch`, keeping objects of types this build knows and
    /// reporting unknown `(position, raw_type)` pairs instead of failing the
    /// entire batch.
    pub fn decode_lossy(bytes: &[u8]) -> Result<(Self, Vec<(u64, u16)>), Error> {
        let mut reader = Reader::new(bytes);
        let body = reader.opaque(0, 0xffff_ffff)?;
        let caught_up = match reader.u8()? {
            0 => false,
            1 => true,
            other => return Err(Error::InvalidPresence(other)),
        };
        reader.finish()?;
        let mut entries = Reader::new(body);
        let mut objects = Vec::new();
        let mut skipped = Vec::new();
        while !entries.is_empty() {
            let position = entries.u64()?;
            let stored = entries.u64()?;
            let kind = entries.u16()?;
            let object_bytes = entries.opaque(1, MAX_OBJECT_SIZE)?;
            match ObjectType::from_value(kind) {
                Ok(object_type) => objects.push(StoredObject {
                    position,
                    stored,
                    object: Object {
                        object_type,
                        bytes: object_bytes.to_vec(),
                    },
                }),
                Err(_) => skipped.push((position, kind)),
            }
        }
        Ok((Self { objects, caught_up }, skipped))
    }
}

impl Decode for ObjectBatch {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let objects = reader.vector(0, 0xffff_ffff)?;
        let caught_up = match reader.u8()? {
            0 => false,
            1 => true,
            other => return Err(Error::InvalidPresence(other)),
        };
        Ok(Self { objects, caught_up })
    }
}

impl Encode for AccountSecretsTransfer {
    fn encode(&self, writer: &mut Writer) {
        self.context.encode(writer);
        self.sealed.encode(writer);
    }
}

impl Decode for AccountSecretsTransfer {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            context: AccountSecretsContext::decode(reader)?,
            sealed: HpkeCiphertext::decode(reader)?,
        })
    }
}

impl Encode for ResourceObjectsRequest {
    fn encode(&self, writer: &mut Writer) {
        self.resource.encode(writer);
        writer.u64(self.after);
    }
}

impl Decode for ResourceObjectsRequest {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            resource: Id::decode(reader)?,
            after: reader.u64()?,
        })
    }
}
