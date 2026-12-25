//! Zero-dependency binary checkpoint serialization and deserialization for
//! [`AccountView`] and [`FederatedWorkspaceView`].
//!
//! Server scope processes persist their verified in-memory views as binary
//! checkpoints in `scope_checkpoints` so cold wakes restore in `O(1)` without
//! re-verifying historical ML-DSA-87 signatures, while overlaying fresh
//! [`AccountLog`]s to enforce any device revocations, key rotations, or
//! `home_server` updates that occurred while a workspace scope was idle.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::acceptance::{KeyVersion, ResourceKeyVersions, Verified};
use crate::account::{AccountLog, Certified, Device, DeviceCertificate, GenerationKey};
use crate::authorization::{
    AuthorizationLog, EncryptedMetadata, Member, Permissions, Role, ShareLevel, ShareLink,
    WorkspaceSettings, WorkspaceState,
};
use crate::federation::state_res::{
    AcceptedAuditKey, AcceptedWorkspaceKey, AuthorizationDag, DagNode, NodeOrigin, NormalizedOp,
    ResolvedMember, ResolvedMetadata, ResolvedShareLink, ResolvedWorkspaceState, ResourceKeyDag,
    ResourceKeyNode,
};
use crate::federation::{
    AuthorizationRefV2, CoveredAccountSequence, EncryptedMetadataV2, FederatedWorkspaceView,
    KeyReplacementReasonV2, is_canonical_hash_list, is_valid_server_name,
};
use crate::keys::{GuestCertificate, ResourceKeyBatch, ResourceKeyItem};
use crate::sync::{AccountView, ResourceEntry, WorkspaceView as LegacyV1View};
use crate::wire::{
    Decode, Encode, Error, Hash, Id, KemPublicKey, Reader, SignaturePublicKey, Writer,
};

/// 8-byte magic header identifying an [`AccountView`] checkpoint.
pub const ACCOUNT_CHECKPOINT_MAGIC: [u8; 8] = *b"RFMDACP\0";

/// 8-byte magic header identifying a [`FederatedWorkspaceView`] checkpoint.
pub const WORKSPACE_CHECKPOINT_MAGIC: [u8; 8] = *b"RFMDWCP\0";

/// Binary format version for view checkpoints. Bump whenever any field layout
/// in this module changes so servers transparently fall back to full replay.
pub const CHECKPOINT_FORMAT_VERSION: u32 = 1;

/// Maximum serialized checkpoint size accepted on decode (256 MiB).
pub const MAX_CHECKPOINT_BYTES: usize = 256 * 1024 * 1024;

// ---- Low-level canonical primitives ----

fn write_header(writer: &mut Writer, magic: &[u8; 8]) {
    writer.fixed(magic);
    writer.u32(CHECKPOINT_FORMAT_VERSION);
}

fn open_reader<'a>(bytes: &'a [u8], expected_magic: &[u8; 8]) -> Result<Reader<'a>, Error> {
    if bytes.len() > MAX_CHECKPOINT_BYTES {
        return Err(Error::TooLarge);
    }
    let mut reader = Reader::new(bytes);
    let magic: [u8; 8] = reader.fixed()?;
    if &magic != expected_magic {
        return Err(Error::InvalidValue);
    }
    let version = reader.u32()?;
    if version != CHECKPOINT_FORMAT_VERSION {
        return Err(Error::InvalidValue);
    }
    Ok(reader)
}

fn write_bool(writer: &mut Writer, value: bool) {
    writer.u8(u8::from(value));
}

fn read_bool(reader: &mut Reader<'_>) -> Result<bool, Error> {
    match reader.u8()? {
        0 => Ok(false),
        1 => Ok(true),
        other => Err(Error::InvalidPresence(other)),
    }
}

fn write_opt<T: ?Sized>(
    writer: &mut Writer,
    value: Option<&T>,
    mut f: impl FnMut(&mut Writer, &T),
) {
    match value {
        None => writer.u8(0),
        Some(inner) => {
            writer.u8(1);
            f(writer, inner);
        }
    }
}

fn read_opt<T>(
    reader: &mut Reader<'_>,
    mut f: impl FnMut(&mut Reader<'_>) -> Result<T, Error>,
) -> Result<Option<T>, Error> {
    match reader.u8()? {
        0 => Ok(None),
        1 => Ok(Some(f(reader)?)),
        other => Err(Error::InvalidPresence(other)),
    }
}

fn write_len(writer: &mut Writer, len: usize) {
    let len_u32 = u32::try_from(len).expect("checkpoint collection length fits in u32");
    writer.u32(len_u32);
}

fn read_len(reader: &mut Reader<'_>, min_elem_bytes: usize) -> Result<usize, Error> {
    let count = reader.u32()? as usize;
    if min_elem_bytes > 0 && count.saturating_mul(min_elem_bytes) > reader.remaining() {
        return Err(Error::Truncated);
    }
    Ok(count)
}

fn write_slice<T>(writer: &mut Writer, items: &[T], mut f: impl FnMut(&mut Writer, &T)) {
    write_len(writer, items.len());
    for item in items {
        f(writer, item);
    }
}

fn read_vec<T>(
    reader: &mut Reader<'_>,
    min_elem_bytes: usize,
    mut f: impl FnMut(&mut Reader<'_>) -> Result<T, Error>,
) -> Result<Vec<T>, Error> {
    let count = read_len(reader, min_elem_bytes)?;
    let mut out = Vec::with_capacity(count.min(4096));
    for _ in 0..count {
        out.push(f(reader)?);
    }
    Ok(out)
}

fn write_btreeset<T: Ord>(
    writer: &mut Writer,
    set: &BTreeSet<T>,
    mut f: impl FnMut(&mut Writer, &T),
) {
    write_len(writer, set.len());
    for item in set {
        f(writer, item);
    }
}

fn read_btreeset<T: Ord>(
    reader: &mut Reader<'_>,
    min_elem_bytes: usize,
    mut f: impl FnMut(&mut Reader<'_>) -> Result<T, Error>,
) -> Result<BTreeSet<T>, Error> {
    let count = read_len(reader, min_elem_bytes)?;
    let mut set = BTreeSet::new();
    for _ in 0..count {
        let item = f(reader)?;
        if let Some(last) = set.last()
            && *last >= item
        {
            return Err(Error::InvalidValue);
        }
        set.insert(item);
    }
    Ok(set)
}

fn write_btreemap<K: Ord, V>(
    writer: &mut Writer,
    map: &BTreeMap<K, V>,
    mut fk: impl FnMut(&mut Writer, &K),
    mut fv: impl FnMut(&mut Writer, &V),
) {
    write_len(writer, map.len());
    for (k, v) in map {
        fk(writer, k);
        fv(writer, v);
    }
}

fn read_btreemap<K: Ord, V>(
    reader: &mut Reader<'_>,
    min_entry_bytes: usize,
    mut fk: impl FnMut(&mut Reader<'_>) -> Result<K, Error>,
    mut fv: impl FnMut(&mut Reader<'_>) -> Result<V, Error>,
) -> Result<BTreeMap<K, V>, Error> {
    let count = read_len(reader, min_entry_bytes)?;
    let mut map = BTreeMap::new();
    for _ in 0..count {
        let k = fk(reader)?;
        if let Some((last_k, _)) = map.last_key_value()
            && *last_k >= k
        {
            return Err(Error::InvalidValue);
        }
        let v = fv(reader)?;
        map.insert(k, v);
    }
    Ok(map)
}

fn write_server_name(writer: &mut Writer, server: &str) {
    writer.opaque(255, server.as_bytes());
}

fn read_server_name(reader: &mut Reader<'_>) -> Result<String, Error> {
    let raw = reader.opaque(1, 255)?;
    if !is_valid_server_name(raw) {
        return Err(Error::InvalidValue);
    }
    String::from_utf8(raw.to_vec()).map_err(|_| Error::InvalidValue)
}

fn write_frontier(writer: &mut Writer, frontier: &AuthorizationRefV2) {
    write_slice(writer, &frontier.heads, |w, h| h.encode(w));
}

fn read_frontier(reader: &mut Reader<'_>) -> Result<AuthorizationRefV2, Error> {
    let heads = read_vec(reader, 48, Hash::decode)?;
    if heads.is_empty() || !is_canonical_hash_list(&heads) {
        return Err(Error::InvalidValue);
    }
    Ok(AuthorizationRefV2 { heads })
}

// ---- AccountLog & AccountView ----

fn write_generation_key(writer: &mut Writer, gk: &GenerationKey) {
    writer.u32(gk.generation);
    gk.key.encode(writer);
}

fn read_generation_key(reader: &mut Reader<'_>) -> Result<GenerationKey, Error> {
    Ok(GenerationKey {
        generation: reader.u32()?,
        key: KemPublicKey::decode(reader)?,
    })
}

fn write_device(writer: &mut Writer, dev: &Device) {
    dev.certificate.encode(writer);
    dev.certificate_hash.encode(writer);
    writer.u64(dev.certified_at);
    writer.optional(dev.revoked_at.as_ref());
}

fn read_device(reader: &mut Reader<'_>) -> Result<Device, Error> {
    Ok(Device {
        certificate: DeviceCertificate::decode(reader)?,
        certificate_hash: Hash::decode(reader)?,
        certified_at: reader.u64()?,
        revoked_at: reader.optional()?,
    })
}

fn write_certified(writer: &mut Writer, cert: &Certified) {
    cert.certificate.encode(writer);
    writer.u64(cert.sequence);
}

fn read_certified(reader: &mut Reader<'_>) -> Result<Certified, Error> {
    Ok(Certified {
        certificate: DeviceCertificate::decode(reader)?,
        sequence: reader.u64()?,
    })
}

fn write_account_log(writer: &mut Writer, log: &AccountLog) {
    log.account.encode(writer);
    log.identity_key.encode(writer);
    writer.u64(log.sequence);
    log.last.encode(writer);
    writer.u32(log.authority_generation);
    log.certification_key.encode(writer);
    write_btreemap(writer, &log.devices, |w, k| k.encode(w), write_device);
    write_btreemap(
        writer,
        &log.certificates,
        |w, k| k.encode(w),
        write_certified,
    );
    write_opt(writer, log.encryption_key.as_ref(), write_generation_key);
    writer.u64(log.encryption_key_at);
    write_opt(writer, log.recovery_key.as_ref(), write_generation_key);
    writer.u64(log.authority_at);
    write_slice(writer, &log.full_revocations, |w, seq| w.u64(*seq));
    write_opt(writer, log.home_server.as_deref(), write_server_name);
}

fn read_account_log(reader: &mut Reader<'_>) -> Result<AccountLog, Error> {
    let account = Id::decode(reader)?;
    let identity_key = SignaturePublicKey::decode(reader)?;
    let sequence = reader.u64()?;
    let last = Hash::decode(reader)?;
    let authority_generation = reader.u32()?;
    let certification_key = SignaturePublicKey::decode(reader)?;
    let devices = read_btreemap(reader, 16 + 48 + 8 + 1, Id::decode, read_device)?;
    let certificates = read_btreemap(reader, 48 + 8, Hash::decode, read_certified)?;
    let encryption_key = read_opt(reader, read_generation_key)?;
    let encryption_key_at = reader.u64()?;
    let recovery_key = read_opt(reader, read_generation_key)?;
    let authority_at = reader.u64()?;
    let full_revocations = read_vec(reader, 8, |r| r.u64())?;
    let home_server = read_opt(reader, read_server_name)?;

    if authority_at > sequence || encryption_key_at > sequence {
        return Err(Error::InvalidValue);
    }
    if encryption_key.is_none() && encryption_key_at != 0 {
        return Err(Error::InvalidValue);
    }
    for (dev_id, dev) in &devices {
        if *dev_id != dev.certificate.device
            || dev.certified_at > sequence
            || dev.revoked_at.is_some_and(|rev| rev > sequence)
            || !certificates.contains_key(&dev.certificate_hash)
        {
            return Err(Error::InvalidValue);
        }
    }
    for cert in certificates.values() {
        if cert.sequence > sequence {
            return Err(Error::InvalidValue);
        }
    }
    for &rev_seq in &full_revocations {
        if rev_seq > sequence {
            return Err(Error::InvalidValue);
        }
    }

    Ok(AccountLog {
        account,
        identity_key,
        sequence,
        last,
        authority_generation,
        certification_key,
        devices,
        certificates,
        encryption_key,
        encryption_key_at,
        recovery_key,
        authority_at,
        full_revocations,
        home_server,
    })
}

impl AccountView {
    /// Serializes this verified account view into a self-describing binary
    /// checkpoint (`RFMDACP\0`, version [`CHECKPOINT_FORMAT_VERSION`]).
    pub fn to_checkpoint_bytes(&self) -> Vec<u8> {
        let mut writer = Writer::default();
        write_header(&mut writer, &ACCOUNT_CHECKPOINT_MAGIC);
        self.account.encode(&mut writer);
        write_opt(&mut writer, self.log.as_ref(), write_account_log);
        writer.optional(self.backup_sequence.as_ref());
        writer.into_bytes()
    }

    /// Restores an [`AccountView`] from binary checkpoint bytes, verifying
    /// header magic, format version, `account == expected_account`, internal
    /// sequence invariants, and absence of trailing bytes.
    pub fn from_checkpoint_bytes(expected_account: Id, bytes: &[u8]) -> Result<Self, Error> {
        let mut reader = open_reader(bytes, &ACCOUNT_CHECKPOINT_MAGIC)?;
        let account = Id::decode(&mut reader)?;
        if account != expected_account {
            return Err(Error::InvalidValue);
        }
        let log = read_opt(&mut reader, read_account_log)?;
        let backup_sequence = reader.optional::<u64>()?;
        reader.finish()?;

        match &log {
            Some(log) => {
                if log.account != expected_account {
                    return Err(Error::InvalidValue);
                }
                if backup_sequence.is_some() && log.recovery_key.is_none() {
                    return Err(Error::InvalidValue);
                }
            }
            None => {
                if backup_sequence.is_some() {
                    return Err(Error::InvalidValue);
                }
            }
        }

        Ok(Self {
            account,
            log,
            backup_sequence,
        })
    }
}

// ---- FederatedWorkspaceView & Nested Structures ----

fn write_resolved_metadata(writer: &mut Writer, meta: &ResolvedMetadata) {
    match meta {
        ResolvedMetadata::V1(v1) => {
            writer.u8(1);
            v1.encode(writer);
        }
        ResolvedMetadata::V2(v2) => {
            writer.u8(2);
            v2.encode(writer);
        }
    }
}

fn read_resolved_metadata(reader: &mut Reader<'_>) -> Result<ResolvedMetadata, Error> {
    match reader.u8()? {
        1 => Ok(ResolvedMetadata::V1(EncryptedMetadata::decode(reader)?)),
        2 => Ok(ResolvedMetadata::V2(EncryptedMetadataV2::decode(reader)?)),
        other => Err(Error::InvalidEnumeration(u16::from(other))),
    }
}

fn write_normalized_op(writer: &mut Writer, op: &NormalizedOp) {
    match op {
        NormalizedOp::CreateWorkspace {
            owner_fingerprint,
            roles,
            trash_retention_days,
            history_retention_days,
            private_settings,
            key_id,
            is_legacy_key,
        } => {
            writer.u8(1);
            owner_fingerprint.encode(writer);
            write_slice(writer, roles, |w, (role_id, perms, name)| {
                role_id.encode(w);
                perms.encode(w);
                write_resolved_metadata(w, name);
            });
            writer.u32(*trash_retention_days);
            writer.u32(*history_retention_days);
            write_resolved_metadata(writer, private_settings);
            key_id.encode(writer);
            write_bool(writer, *is_legacy_key);
        }
        NormalizedOp::AddMember {
            account,
            identity_fingerprint,
            role,
            home_server,
        } => {
            writer.u8(2);
            account.encode(writer);
            identity_fingerprint.encode(writer);
            role.encode(writer);
            write_opt(writer, home_server.as_deref(), write_server_name);
        }
        NormalizedOp::AcceptInvite {
            invite_hash,
            inviter_account,
            inviter_certificate,
            inviter_account_sequence,
            inviter_authorization,
            invitee_account,
            invitee_fingerprint,
            invitee_home_server,
            role,
        } => {
            writer.u8(3);
            invite_hash.encode(writer);
            inviter_account.encode(writer);
            inviter_certificate.encode(writer);
            writer.u64(*inviter_account_sequence);
            write_frontier(writer, inviter_authorization);
            invitee_account.encode(writer);
            invitee_fingerprint.encode(writer);
            write_opt(writer, invitee_home_server.as_deref(), write_server_name);
            role.encode(writer);
        }
        NormalizedOp::ChangeMemberRole { account, role } => {
            writer.u8(4);
            account.encode(writer);
            role.encode(writer);
        }
        NormalizedOp::RemoveMember { account } => {
            writer.u8(5);
            account.encode(writer);
        }
        NormalizedOp::DefineRole {
            role,
            permissions,
            name,
        } => {
            writer.u8(6);
            role.encode(writer);
            permissions.encode(writer);
            write_resolved_metadata(writer, name);
        }
        NormalizedOp::ChangeRole {
            role,
            permissions,
            name,
        } => {
            writer.u8(7);
            role.encode(writer);
            permissions.encode(writer);
            write_resolved_metadata(writer, name);
        }
        NormalizedOp::DeleteRole { role } => {
            writer.u8(8);
            role.encode(writer);
        }
        NormalizedOp::CreateShareLink {
            link,
            resource,
            level,
            expires,
            guest_limit,
            grant_key,
            access_token,
            invitee_name,
        } => {
            writer.u8(9);
            link.encode(writer);
            resource.encode(writer);
            level.encode(writer);
            writer.optional(expires.as_ref());
            writer.optional(guest_limit.as_ref());
            grant_key.encode(writer);
            access_token.encode(writer);
            write_opt(writer, invitee_name.as_ref(), write_resolved_metadata);
        }
        NormalizedOp::ChangeShareLink {
            link,
            expires,
            guest_limit,
        } => {
            writer.u8(10);
            link.encode(writer);
            writer.optional(expires.as_ref());
            writer.optional(guest_limit.as_ref());
        }
        NormalizedOp::RevokeShareLink { link } => {
            writer.u8(11);
            link.encode(writer);
        }
        NormalizedOp::ReplaceWorkspaceKey {
            reason,
            key_id,
            key_parents,
            covered_accounts,
            is_legacy_key,
        } => {
            writer.u8(12);
            reason.encode(writer);
            key_id.encode(writer);
            write_slice(writer, key_parents, |w, h| h.encode(w));
            write_slice(writer, covered_accounts, |w, c| c.encode(w));
            write_bool(writer, *is_legacy_key);
        }
        NormalizedOp::SetAuditKey {
            key_id,
            key_parents,
            key,
        } => {
            writer.u8(13);
            key_id.encode(writer);
            write_slice(writer, key_parents, |w, h| h.encode(w));
            key.encode(writer);
        }
        NormalizedOp::ChangeSettings {
            trash_retention_days,
            history_retention_days,
            private_settings,
        } => {
            writer.u8(14);
            writer.u32(*trash_retention_days);
            writer.u32(*history_retention_days);
            write_resolved_metadata(writer, private_settings);
        }
        NormalizedOp::DeleteWorkspace => {
            writer.u8(15);
        }
    }
}

fn read_normalized_op(reader: &mut Reader<'_>) -> Result<NormalizedOp, Error> {
    match reader.u8()? {
        1 => {
            let owner_fingerprint = Hash::decode(reader)?;
            let roles = read_vec(reader, 16 + 2 + 1, |r| {
                Ok((
                    Id::decode(r)?,
                    Permissions::decode(r)?,
                    read_resolved_metadata(r)?,
                ))
            })?;
            let trash_retention_days = reader.u32()?;
            let history_retention_days = reader.u32()?;
            let private_settings = read_resolved_metadata(reader)?;
            let key_id = Hash::decode(reader)?;
            let is_legacy_key = read_bool(reader)?;
            Ok(NormalizedOp::CreateWorkspace {
                owner_fingerprint,
                roles,
                trash_retention_days,
                history_retention_days,
                private_settings,
                key_id,
                is_legacy_key,
            })
        }
        2 => Ok(NormalizedOp::AddMember {
            account: Id::decode(reader)?,
            identity_fingerprint: Hash::decode(reader)?,
            role: Id::decode(reader)?,
            home_server: read_opt(reader, read_server_name)?,
        }),
        3 => Ok(NormalizedOp::AcceptInvite {
            invite_hash: Hash::decode(reader)?,
            inviter_account: Id::decode(reader)?,
            inviter_certificate: Hash::decode(reader)?,
            inviter_account_sequence: reader.u64()?,
            inviter_authorization: read_frontier(reader)?,
            invitee_account: Id::decode(reader)?,
            invitee_fingerprint: Hash::decode(reader)?,
            invitee_home_server: read_opt(reader, read_server_name)?,
            role: Id::decode(reader)?,
        }),
        4 => Ok(NormalizedOp::ChangeMemberRole {
            account: Id::decode(reader)?,
            role: Id::decode(reader)?,
        }),
        5 => Ok(NormalizedOp::RemoveMember {
            account: Id::decode(reader)?,
        }),
        6 => Ok(NormalizedOp::DefineRole {
            role: Id::decode(reader)?,
            permissions: Permissions::decode(reader)?,
            name: read_resolved_metadata(reader)?,
        }),
        7 => Ok(NormalizedOp::ChangeRole {
            role: Id::decode(reader)?,
            permissions: Permissions::decode(reader)?,
            name: read_resolved_metadata(reader)?,
        }),
        8 => Ok(NormalizedOp::DeleteRole {
            role: Id::decode(reader)?,
        }),
        9 => Ok(NormalizedOp::CreateShareLink {
            link: Id::decode(reader)?,
            resource: Id::decode(reader)?,
            level: ShareLevel::decode(reader)?,
            expires: reader.optional()?,
            guest_limit: reader.optional()?,
            grant_key: SignaturePublicKey::decode(reader)?,
            access_token: Hash::decode(reader)?,
            invitee_name: read_opt(reader, read_resolved_metadata)?,
        }),
        10 => Ok(NormalizedOp::ChangeShareLink {
            link: Id::decode(reader)?,
            expires: reader.optional()?,
            guest_limit: reader.optional()?,
        }),
        11 => Ok(NormalizedOp::RevokeShareLink {
            link: Id::decode(reader)?,
        }),
        12 => Ok(NormalizedOp::ReplaceWorkspaceKey {
            reason: KeyReplacementReasonV2::decode(reader)?,
            key_id: Hash::decode(reader)?,
            key_parents: read_vec(reader, 48, Hash::decode)?,
            covered_accounts: read_vec(reader, 16 + 8, CoveredAccountSequence::decode)?,
            is_legacy_key: read_bool(reader)?,
        }),
        13 => Ok(NormalizedOp::SetAuditKey {
            key_id: Hash::decode(reader)?,
            key_parents: read_vec(reader, 48, Hash::decode)?,
            key: KemPublicKey::decode(reader)?,
        }),
        14 => Ok(NormalizedOp::ChangeSettings {
            trash_retention_days: reader.u32()?,
            history_retention_days: reader.u32()?,
            private_settings: read_resolved_metadata(reader)?,
        }),
        15 => Ok(NormalizedOp::DeleteWorkspace),
        other => Err(Error::InvalidEnumeration(u16::from(other))),
    }
}

fn write_dag_node(writer: &mut Writer, node: &DagNode) {
    match node.origin {
        NodeOrigin::LegacyV1 { sequence } => {
            writer.u8(1);
            writer.u64(sequence);
        }
        NodeOrigin::NativeV2 => writer.u8(2),
    }
    write_slice(writer, &node.parents, |w, h| h.encode(w));
    write_slice(writer, &node.auth_parents, |w, h| h.encode(w));
    writer.u64(node.created);
    node.author_account.encode(writer);
    node.author_certificate.encode(writer);
    writer.u64(node.author_account_sequence);
    write_normalized_op(writer, &node.operation);
}

fn read_dag_node(reader: &mut Reader<'_>, hash: Hash, workspace: Id) -> Result<DagNode, Error> {
    let origin = match reader.u8()? {
        1 => NodeOrigin::LegacyV1 {
            sequence: reader.u64()?,
        },
        2 => NodeOrigin::NativeV2,
        other => return Err(Error::InvalidEnumeration(u16::from(other))),
    };
    let parents = read_vec(reader, 48, Hash::decode)?;
    let auth_parents = read_vec(reader, 48, Hash::decode)?;
    let created = reader.u64()?;
    let author_account = Id::decode(reader)?;
    let author_certificate = Hash::decode(reader)?;
    let author_account_sequence = reader.u64()?;
    let operation = read_normalized_op(reader)?;
    Ok(DagNode {
        hash,
        origin,
        workspace,
        parents,
        auth_parents,
        created,
        author_account,
        author_certificate,
        author_account_sequence,
        operation,
    })
}

fn write_authorization_dag(writer: &mut Writer, dag: &AuthorizationDag) {
    dag.workspace.encode(writer);
    dag.root.encode(writer);
    write_btreemap(writer, &dag.nodes, |w, k| k.encode(w), write_dag_node);
    write_btreemap(
        writer,
        &dag.legacy_sequences,
        |w, seq| w.u64(*seq),
        |w, h| h.encode(w),
    );
    writer.optional(dag.v2_upgrade_cutoff.as_ref());
}

fn read_authorization_dag(
    reader: &mut Reader<'_>,
    expected_workspace: Id,
) -> Result<AuthorizationDag, Error> {
    let workspace = Id::decode(reader)?;
    if workspace != expected_workspace {
        return Err(Error::InvalidValue);
    }
    let root = Hash::decode(reader)?;
    let count = read_len(reader, 48 + 1 + 4 + 4 + 8 + 16 + 48 + 8 + 1)?;
    let mut nodes = BTreeMap::new();
    for _ in 0..count {
        let hash = Hash::decode(reader)?;
        if let Some((last_h, _)) = nodes.last_key_value()
            && *last_h >= hash
        {
            return Err(Error::InvalidValue);
        }
        let node = read_dag_node(reader, hash, workspace)?;
        nodes.insert(hash, node);
    }
    if !nodes.contains_key(&root) {
        return Err(Error::InvalidValue);
    }

    let mut children: BTreeMap<Hash, BTreeSet<Hash>> = BTreeMap::new();
    for (&hash, node) in &nodes {
        for &p in node.parents.iter().chain(node.auth_parents.iter()) {
            if p == hash || !nodes.contains_key(&p) {
                return Err(Error::InvalidValue);
            }
            children.entry(p).or_default().insert(hash);
        }
    }

    let legacy_sequences = read_btreemap(reader, 8 + 48, |r| r.u64(), Hash::decode)?;
    for h in legacy_sequences.values() {
        if !nodes.contains_key(h) {
            return Err(Error::InvalidValue);
        }
    }
    let v2_upgrade_cutoff = reader.optional::<u64>()?;

    Ok(AuthorizationDag {
        workspace,
        root,
        nodes,
        children,
        legacy_sequences,
        v2_upgrade_cutoff,
        cache: BTreeMap::new(),
    })
}

fn write_resolved_state(writer: &mut Writer, state: &ResolvedWorkspaceState) {
    state.workspace.encode(writer);
    state.creator.encode(writer);
    write_frontier(writer, &state.frontier);
    write_bool(writer, state.deleted);
    write_btreemap(
        writer,
        &state.members,
        |w, k| k.encode(w),
        |w, m| {
            m.fingerprint.encode(w);
            m.role.encode(w);
            write_opt(w, m.home_server.as_deref(), write_server_name);
            w.u64(m.seniority);
        },
    );
    write_btreemap(writer, &state.roles, |w, k| k.encode(w), |w, p| p.encode(w));
    write_btreemap(
        writer,
        &state.role_names,
        |w, k| k.encode(w),
        write_resolved_metadata,
    );
    write_btreemap(
        writer,
        &state.links,
        |w, k| k.encode(w),
        |w, l| {
            l.resource.encode(w);
            l.level.encode(w);
            l.creator.encode(w);
            w.optional(l.expires.as_ref());
            w.optional(l.guest_limit.as_ref());
            l.grant_key.encode(w);
            l.access_token.encode(w);
            write_opt(w, l.invitee_name.as_ref(), write_resolved_metadata);
            w.optional(l.revoked_by.as_ref());
        },
    );
    writer.u32(state.trash_retention_days);
    writer.u32(state.history_retention_days);
    write_resolved_metadata(writer, &state.private_settings);
    write_btreemap(
        writer,
        &state.workspace_keys,
        |w, k| k.encode(w),
        |w, wk| {
            wk.entry_hash.encode(w);
            write_slice(w, &wk.key_parents, |w2, h| h.encode(w2));
            write_bool(w, wk.is_legacy_v1);
        },
    );
    write_btreeset(writer, &state.active_workspace_keys, |w, h| h.encode(w));
    write_btreeset(writer, &state.accepted_removals, |w, h| h.encode(w));
    write_btreeset(writer, &state.accepted_key_rotations, |w, h| h.encode(w));
    write_btreemap(
        writer,
        &state.covered_device_revocations,
        |w, k| k.encode(w),
        |w, seq| w.u64(*seq),
    );
    write_bool(writer, state.needs_key_replacement);
    write_btreemap(
        writer,
        &state.audit_keys,
        |w, k| k.encode(w),
        |w, ak| {
            ak.entry_hash.encode(w);
            ak.key.encode(w);
            write_slice(w, &ak.key_parents, |w2, h| h.encode(w2));
        },
    );
    write_btreeset(writer, &state.active_audit_keys, |w, h| h.encode(w));
    write_bool(writer, state.audit_pending);
    write_btreeset(writer, &state.accepted_entries, |w, h| h.encode(w));
    write_btreeset(writer, &state.consumed_invites, |w, h| h.encode(w));
    write_btreemap(
        writer,
        &state.rotation_covered_accounts,
        |w, k| k.encode(w),
        |w, inner| {
            write_btreemap(w, inner, |w2, acct| acct.encode(w2), |w2, seq| w2.u64(*seq));
        },
    );
}

fn read_resolved_state(
    reader: &mut Reader<'_>,
    expected_workspace: Id,
    dag: &AuthorizationDag,
) -> Result<ResolvedWorkspaceState, Error> {
    let workspace = Id::decode(reader)?;
    if workspace != expected_workspace {
        return Err(Error::InvalidValue);
    }
    let creator = Id::decode(reader)?;
    let frontier = read_frontier(reader)?;
    for h in &frontier.heads {
        if !dag.nodes.contains_key(h) {
            return Err(Error::InvalidValue);
        }
    }
    let deleted = read_bool(reader)?;

    let member_count = read_len(reader, 16 + 48 + 16 + 1 + 8)?;
    let mut members = BTreeMap::new();
    for _ in 0..member_count {
        let account = Id::decode(reader)?;
        if let Some((last_k, _)) = members.last_key_value()
            && *last_k >= account
        {
            return Err(Error::InvalidValue);
        }
        let fingerprint = Hash::decode(reader)?;
        let role = Id::decode(reader)?;
        let home_server = read_opt(reader, read_server_name)?;
        let seniority = reader.u64()?;
        members.insert(
            account,
            ResolvedMember {
                account,
                fingerprint,
                role,
                home_server,
                seniority,
            },
        );
    }

    let roles = read_btreemap(reader, 16 + 2, Id::decode, Permissions::decode)?;
    let role_names = read_btreemap(reader, 16 + 1, Id::decode, read_resolved_metadata)?;

    let link_count = read_len(reader, 16 + 16 + 2 + 16 + 1 + 1 + 48 + 1 + 1)?;
    let mut links = BTreeMap::new();
    for _ in 0..link_count {
        let link = Id::decode(reader)?;
        if let Some((last_k, _)) = links.last_key_value()
            && *last_k >= link
        {
            return Err(Error::InvalidValue);
        }
        let resource = Id::decode(reader)?;
        let level = ShareLevel::decode(reader)?;
        let link_creator = Id::decode(reader)?;
        let expires = reader.optional()?;
        let guest_limit = reader.optional()?;
        let grant_key = SignaturePublicKey::decode(reader)?;
        let access_token = Hash::decode(reader)?;
        let invitee_name = read_opt(reader, read_resolved_metadata)?;
        let revoked_by = reader.optional()?;
        links.insert(
            link,
            ResolvedShareLink {
                link,
                resource,
                level,
                creator: link_creator,
                expires,
                guest_limit,
                grant_key,
                access_token,
                invitee_name,
                revoked_by,
            },
        );
    }

    let trash_retention_days = reader.u32()?;
    let history_retention_days = reader.u32()?;
    let private_settings = read_resolved_metadata(reader)?;

    let wk_count = read_len(reader, 48 + 48 + 4 + 1)?;
    let mut workspace_keys = BTreeMap::new();
    for _ in 0..wk_count {
        let key_id = Hash::decode(reader)?;
        if let Some((last_k, _)) = workspace_keys.last_key_value()
            && *last_k >= key_id
        {
            return Err(Error::InvalidValue);
        }
        let entry_hash = Hash::decode(reader)?;
        let key_parents = read_vec(reader, 48, Hash::decode)?;
        let is_legacy_v1 = read_bool(reader)?;
        workspace_keys.insert(
            key_id,
            AcceptedWorkspaceKey {
                key_id,
                entry_hash,
                key_parents,
                is_legacy_v1,
            },
        );
    }

    let active_workspace_keys = read_btreeset(reader, 48, Hash::decode)?;
    let accepted_removals = read_btreeset(reader, 48, Hash::decode)?;
    let accepted_key_rotations = read_btreeset(reader, 48, Hash::decode)?;
    let covered_device_revocations = read_btreemap(reader, 16 + 8, Id::decode, |r| r.u64())?;
    let needs_key_replacement = read_bool(reader)?;

    let ak_count = read_len(reader, 48 + 48 + 4 + 4)?;
    let mut audit_keys = BTreeMap::new();
    for _ in 0..ak_count {
        let key_id = Hash::decode(reader)?;
        if let Some((last_k, _)) = audit_keys.last_key_value()
            && *last_k >= key_id
        {
            return Err(Error::InvalidValue);
        }
        let entry_hash = Hash::decode(reader)?;
        let key = KemPublicKey::decode(reader)?;
        let key_parents = read_vec(reader, 48, Hash::decode)?;
        audit_keys.insert(
            key_id,
            AcceptedAuditKey {
                key_id,
                entry_hash,
                key,
                key_parents,
            },
        );
    }

    let active_audit_keys = read_btreeset(reader, 48, Hash::decode)?;
    let audit_pending = read_bool(reader)?;
    let accepted_entries = read_btreeset(reader, 48, Hash::decode)?;
    let consumed_invites = read_btreeset(reader, 48, Hash::decode)?;
    let rotation_covered_accounts = read_btreemap(reader, 48 + 4, Hash::decode, |r| {
        read_btreemap(r, 16 + 8, Id::decode, |r2| r2.u64())
    })?;

    Ok(ResolvedWorkspaceState {
        workspace,
        creator,
        frontier,
        deleted,
        members,
        roles,
        role_names,
        links,
        trash_retention_days,
        history_retention_days,
        private_settings,
        workspace_keys,
        active_workspace_keys,
        accepted_removals,
        accepted_key_rotations,
        covered_device_revocations,
        needs_key_replacement,
        audit_keys,
        active_audit_keys,
        audit_pending,
        accepted_entries,
        consumed_invites,
        rotation_covered_accounts,
    })
}

fn write_verified_directory(writer: &mut Writer, dir: &Verified, expected_workspace: Id) {
    let _ = expected_workspace;
    write_btreemap(writer, &dir.accounts, |w, k| k.encode(w), write_account_log);
    write_btreemap(writer, &dir.guests, |w, k| k.encode(w), |w, g| g.encode(w));
}

fn read_verified_directory(
    reader: &mut Reader<'_>,
    expected_workspace: Id,
) -> Result<Verified, Error> {
    let accounts = read_btreemap(reader, 16 + 16, Id::decode, read_account_log)?;
    for (acct_id, log) in &accounts {
        if *acct_id != log.account {
            return Err(Error::InvalidValue);
        }
    }
    let guests = read_btreemap(reader, 48 + 32, Hash::decode, GuestCertificate::decode)?;
    for cert in guests.values() {
        if cert.tbs.workspace != expected_workspace {
            return Err(Error::InvalidValue);
        }
    }
    Ok(Verified { accounts, guests })
}

// ---- Legacy v1 WorkspaceView ----

fn write_v1_workspace_state(writer: &mut Writer, st: &WorkspaceState) {
    st.workspace.encode(writer);
    writer.u64(st.sequence);
    st.last.encode(writer);
    write_btreemap(
        writer,
        &st.members,
        |w, k| k.encode(w),
        |w, m| {
            m.fingerprint.encode(w);
            m.role.encode(w);
        },
    );
    write_btreemap(
        writer,
        &st.roles,
        |w, k| k.encode(w),
        |w, r| {
            r.permissions.encode(w);
            r.name.encode(w);
        },
    );
    write_btreemap(
        writer,
        &st.links,
        |w, k| k.encode(w),
        |w, l| {
            l.creator.encode(w);
            l.resource.encode(w);
            l.level.encode(w);
            w.optional(l.expires.as_ref());
            w.optional(l.guest_limit.as_ref());
            l.grant_key.encode(w);
            l.access_token.encode(w);
            w.optional(l.invitee_name.as_ref());
            w.optional(l.revoked_at.as_ref());
        },
    );
    writer.u64(st.epoch);
    write_btreemap(
        writer,
        &st.epoch_checks,
        |w, e| w.u64(*e),
        |w, h| h.encode(w),
    );
    write_bool(writer, st.removal_pending);
    writer.optional(st.last_removal.as_ref());
    writer.optional(st.last_device_revoked_replacement.as_ref());
    write_btreemap(writer, &st.audit_keys, |w, g| w.u32(*g), |w, k| k.encode(w));
    write_bool(writer, st.audit_pending);
    st.settings.encode(writer);
    write_btreemap(
        writer,
        &st.account_sequences,
        |w, k| k.encode(w),
        |w, s| w.u64(*s),
    );
    write_bool(writer, st.deleted);
}

fn read_v1_workspace_state(
    reader: &mut Reader<'_>,
    expected_workspace: Id,
) -> Result<WorkspaceState, Error> {
    let workspace = Id::decode(reader)?;
    if workspace != expected_workspace {
        return Err(Error::InvalidValue);
    }
    let sequence = reader.u64()?;
    let last = Hash::decode(reader)?;
    let members = read_btreemap(reader, 16 + 48 + 16, Id::decode, |r| {
        Ok(Member {
            fingerprint: Hash::decode(r)?,
            role: Id::decode(r)?,
        })
    })?;
    let roles = read_btreemap(reader, 16 + 2 + 8, Id::decode, |r| {
        Ok(Role {
            permissions: Permissions::decode(r)?,
            name: EncryptedMetadata::decode(r)?,
        })
    })?;
    let links = read_btreemap(reader, 16 + 16 + 16 + 2, Id::decode, |r| {
        Ok(ShareLink {
            creator: Id::decode(r)?,
            resource: Id::decode(r)?,
            level: ShareLevel::decode(r)?,
            expires: r.optional()?,
            guest_limit: r.optional()?,
            grant_key: SignaturePublicKey::decode(r)?,
            access_token: Hash::decode(r)?,
            invitee_name: r.optional()?,
            revoked_at: r.optional()?,
        })
    })?;
    let epoch = reader.u64()?;
    let epoch_checks = read_btreemap(reader, 8 + 48, |r| r.u64(), Hash::decode)?;
    let removal_pending = read_bool(reader)?;
    let last_removal = reader.optional()?;
    let last_device_revoked_replacement = reader.optional()?;
    let audit_keys = read_btreemap(reader, 4 + 4, |r| r.u32(), KemPublicKey::decode)?;
    let audit_pending = read_bool(reader)?;
    let settings = WorkspaceSettings::decode(reader)?;
    let account_sequences = read_btreemap(reader, 16 + 8, Id::decode, |r| r.u64())?;
    let deleted = read_bool(reader)?;

    Ok(WorkspaceState {
        workspace,
        sequence,
        last,
        members,
        roles,
        links,
        epoch,
        epoch_checks,
        removal_pending,
        last_removal,
        last_device_revoked_replacement,
        audit_keys,
        audit_pending,
        settings,
        account_sequences,
        deleted,
    })
}

fn write_sequences_map(writer: &mut Writer, sequences: &BTreeMap<(Id, Hash, u64), Hash>) {
    write_btreemap(
        writer,
        sequences,
        |w, (res, cert, seq)| {
            res.encode(w);
            cert.encode(w);
            w.u64(*seq);
        },
        |w, digest| digest.encode(w),
    );
}

fn read_sequences_map(reader: &mut Reader<'_>) -> Result<BTreeMap<(Id, Hash, u64), Hash>, Error> {
    read_btreemap(
        reader,
        16 + 48 + 8 + 48,
        |r| Ok((Id::decode(r)?, Hash::decode(r)?, r.u64()?)),
        Hash::decode,
    )
}

fn write_legacy_v1_view(writer: &mut Writer, legacy: &LegacyV1View, expected_workspace: Id) {
    write_slice(writer, &legacy.log.states, write_v1_workspace_state);
    write_verified_directory(writer, &legacy.directory, expected_workspace);

    // Deduplicate shared `Arc<ResourceKeyBatch>` headers across resources via
    // a batch table so multi-resource key batches stay shared in memory.
    let mut batches: Vec<&ResourceKeyBatch> = Vec::new();
    let mut batch_index_by_ptr: BTreeMap<usize, u32> = BTreeMap::new();
    for entry in legacy.resources.values() {
        for (batch, _) in &entry.items {
            let ptr = Arc::as_ptr(batch) as usize;
            batch_index_by_ptr.entry(ptr).or_insert_with(|| {
                let idx = u32::try_from(batches.len()).expect("batch table fits in u32");
                batches.push(batch);
                idx
            });
        }
    }
    write_slice(writer, &batches, |w, batch| (*batch).encode(w));

    write_btreemap(
        writer,
        &legacy.resources,
        |w, res_id| res_id.encode(w),
        |w, entry| {
            write_slice(w, &entry.items, |w2, (batch, item)| {
                let idx = batch_index_by_ptr[&(Arc::as_ptr(batch) as usize)];
                w2.u32(idx);
                item.encode(w2);
            });
            write_slice(w, &entry.versions.versions, |w2, kv| {
                w2.u64(kv.version);
                w2.u64(kv.authorization);
                w2.u64(kv.epoch);
                kv.key_check.encode(w2);
            });
            write_btreemap(
                w,
                &entry.versions.links,
                |w2, link_id| link_id.encode(w2),
                |w2, vers| write_btreeset(w2, vers, |w3, v| w3.u64(*v)),
            );
        },
    );

    write_btreemap(
        writer,
        &legacy.link_items,
        |w, res_id| res_id.encode(w),
        |w, items| {
            write_slice(w, items, |w2, (link, ver)| {
                link.encode(w2);
                w2.u64(*ver);
            });
        },
    );
    write_sequences_map(writer, &legacy.sequences);
    write_bool(writer, legacy.track_sequences);
    write_bool(writer, legacy.excerpts);
}

fn read_legacy_v1_view(
    reader: &mut Reader<'_>,
    expected_workspace: Id,
) -> Result<LegacyV1View, Error> {
    let states = read_vec(reader, 16 + 8 + 48, |r| {
        read_v1_workspace_state(r, expected_workspace)
    })?;
    if states.is_empty() {
        return Err(Error::InvalidValue);
    }
    let directory = read_verified_directory(reader, expected_workspace)?;

    let batches: Vec<Arc<ResourceKeyBatch>> = read_vec(reader, 16 + 8, |r| {
        ResourceKeyBatch::decode(r).map(Arc::new)
    })?;

    let res_count = read_len(reader, 16 + 4 + 4 + 4)?;
    let mut resources = BTreeMap::new();
    for _ in 0..res_count {
        let resource = Id::decode(reader)?;
        if let Some((last_k, _)) = resources.last_key_value()
            && *last_k >= resource
        {
            return Err(Error::InvalidValue);
        }
        let items = read_vec(reader, 4 + 16 + 8 + 48, |r| {
            let batch_idx = r.u32()? as usize;
            let batch = batches.get(batch_idx).ok_or(Error::InvalidValue)?.clone();
            let item = ResourceKeyItem::decode(r)?;
            Ok((batch, item))
        })?;
        let versions_vec = read_vec(reader, 8 + 8 + 8 + 48, |r| {
            Ok(KeyVersion {
                version: r.u64()?,
                authorization: r.u64()?,
                epoch: r.u64()?,
                key_check: Hash::decode(r)?,
            })
        })?;
        let links = read_btreemap(reader, 16 + 4, Id::decode, |r| {
            read_btreeset(r, 8, |r2| r2.u64())
        })?;
        resources.insert(
            resource,
            ResourceEntry {
                items,
                versions: ResourceKeyVersions {
                    resource,
                    versions: versions_vec,
                    links,
                },
            },
        );
    }

    let link_items = read_btreemap(reader, 16 + 4, Id::decode, |r| {
        read_vec(r, 16 + 8, |r2| Ok((Id::decode(r2)?, r2.u64()?)))
    })?;
    let sequences = read_sequences_map(reader)?;
    let track_sequences = read_bool(reader)?;
    let excerpts = read_bool(reader)?;

    Ok(LegacyV1View {
        log: AuthorizationLog { states },
        directory,
        resources,
        link_items,
        sequences,
        track_sequences,
        excerpts,
    })
}

// ---- ResourceKeyDag ----

fn write_resource_key_dag(writer: &mut Writer, dag: &ResourceKeyDag) {
    write_btreemap(
        writer,
        &dag.nodes,
        |w, k| k.encode(w),
        |w, n| {
            n.workspace_key_id.encode(w);
            write_frontier(w, &n.authorization);
            write_slice(w, &n.key_parents, |w2, h| h.encode(w2));
            n.author_certificate.encode(w);
            write_bool(w, n.is_legacy_v1);
        },
    );
    write_btreemap(
        writer,
        &dag.link_wraps,
        |w, k| k.encode(w),
        |w, links| write_btreeset(w, links, |w2, l| l.encode(w2)),
    );
    write_btreeset(writer, &dag.poisoned, |w, h| h.encode(w));
}

fn read_resource_key_dag(reader: &mut Reader<'_>) -> Result<ResourceKeyDag, Error> {
    let node_count = read_len(reader, 48 + 48 + 4 + 4 + 48 + 1)?;
    let mut nodes = BTreeMap::new();
    for _ in 0..node_count {
        let key_id = Hash::decode(reader)?;
        if let Some((last_k, _)) = nodes.last_key_value()
            && *last_k >= key_id
        {
            return Err(Error::InvalidValue);
        }
        let workspace_key_id = Hash::decode(reader)?;
        let authorization = read_frontier(reader)?;
        let key_parents = read_vec(reader, 48, Hash::decode)?;
        let author_certificate = Hash::decode(reader)?;
        let is_legacy_v1 = read_bool(reader)?;
        nodes.insert(
            key_id,
            ResourceKeyNode {
                key_id,
                workspace_key_id,
                authorization,
                key_parents,
                author_certificate,
                is_legacy_v1,
            },
        );
    }
    for (&key_id, node) in &nodes {
        for p in &node.key_parents {
            if *p == key_id || !nodes.contains_key(p) {
                return Err(Error::InvalidValue);
            }
        }
    }
    let link_wraps = read_btreemap(reader, 48 + 4, Hash::decode, |r| {
        read_btreeset(r, 16, Id::decode)
    })?;
    let poisoned = read_btreeset(reader, 48, Hash::decode)?;
    Ok(ResourceKeyDag {
        nodes,
        link_wraps,
        poisoned,
    })
}

impl FederatedWorkspaceView {
    /// Serializes this verified workspace view into a self-describing binary
    /// checkpoint (`RFMDWCP\0`, version [`CHECKPOINT_FORMAT_VERSION`]).
    pub fn to_checkpoint_bytes(&self) -> Vec<u8> {
        let mut writer = Writer::default();
        write_header(&mut writer, &WORKSPACE_CHECKPOINT_MAGIC);
        let ws = self.dag.workspace;
        write_authorization_dag(&mut writer, &self.dag);
        write_resolved_state(&mut writer, &self.current_state);
        write_verified_directory(&mut writer, &self.directory, ws);
        write_opt(&mut writer, self.legacy_v1.as_ref(), |w, legacy| {
            write_legacy_v1_view(w, legacy, ws);
        });
        write_btreemap(
            &mut writer,
            &self.resource_dags,
            |w, k| k.encode(w),
            write_resource_key_dag,
        );
        write_btreemap(
            &mut writer,
            &self.legacy_resource_key_checks,
            |w, (res, ver)| {
                res.encode(w);
                w.u64(*ver);
            },
            |w, check| check.encode(w),
        );
        write_sequences_map(&mut writer, &self.sequences);
        write_bool(&mut writer, self.track_sequences);
        write_bool(&mut writer, self.excerpts);
        write_btreeset(&mut writer, &self.purged_resources, |w, id| id.encode(w));
        write_btreemap(
            &mut writer,
            &self.trash_events,
            |w, res| res.encode(w),
            |w, set| write_btreeset(w, set, |w2, h| h.encode(w2)),
        );
        write_btreemap(
            &mut writer,
            &self.trash_event_heads,
            |w, res| res.encode(w),
            |w, set| write_btreeset(w, set, |w2, h| h.encode(w2)),
        );
        writer.into_bytes()
    }

    /// Restores a [`FederatedWorkspaceView`] from binary checkpoint bytes in
    /// `O(1)` steady-state time without re-verifying historical ML-DSA-87
    /// signatures, and overlays any newer [`AccountLog`]s in `fresh_accounts`
    /// so device revocations, encryption key rotations, and `home_server`
    /// changes on idle-stopped workspaces take immediate cryptographic effect.
    pub fn from_checkpoint_bytes(
        expected_workspace: Id,
        bytes: &[u8],
        fresh_accounts: &[AccountLog],
    ) -> Result<Self, Error> {
        let mut reader = open_reader(bytes, &WORKSPACE_CHECKPOINT_MAGIC)?;
        let mut dag = read_authorization_dag(&mut reader, expected_workspace)?;
        let current_state = read_resolved_state(&mut reader, expected_workspace, &dag)?;
        dag.cache.insert(
            current_state.frontier.frontier_hash(),
            current_state.clone(),
        );
        let directory = read_verified_directory(&mut reader, expected_workspace)?;
        let legacy_v1 = read_opt(&mut reader, |r| read_legacy_v1_view(r, expected_workspace))?;
        let resource_dags = read_btreemap(
            &mut reader,
            16 + 4 + 4 + 4,
            Id::decode,
            read_resource_key_dag,
        )?;
        let legacy_resource_key_checks = read_btreemap(
            &mut reader,
            16 + 8 + 48,
            |r| Ok((Id::decode(r)?, r.u64()?)),
            Hash::decode,
        )?;
        let sequences = read_sequences_map(&mut reader)?;
        let track_sequences = read_bool(&mut reader)?;
        let excerpts = read_bool(&mut reader)?;
        let purged_resources = read_btreeset(&mut reader, 16, Id::decode)?;
        let trash_events = read_btreemap(&mut reader, 16 + 4, Id::decode, |r| {
            read_btreeset(r, 48, Hash::decode)
        })?;
        let trash_event_heads = read_btreemap(&mut reader, 16 + 4, Id::decode, |r| {
            read_btreeset(r, 48, Hash::decode)
        })?;
        reader.finish()?;

        let mut view = Self {
            dag,
            current_state,
            directory,
            legacy_v1,
            resource_dags,
            legacy_resource_key_checks,
            sequences,
            track_sequences,
            excerpts,
            purged_resources,
            trash_events,
            trash_event_heads,
        };

        for fresh_log in fresh_accounts {
            let needs_update = view
                .directory
                .accounts
                .get(&fresh_log.account())
                .is_none_or(|old_log| old_log.sequence() < fresh_log.sequence());
            if needs_update {
                view.update_account(fresh_log.clone());
            }
        }

        Ok(view)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;
    use crate::account::{
        AccountRecordBody, DeviceKind, HomeServerRecord, KeyRecord, RecoveryBackup,
        RecoveryBackupContext, ScopeEntry,
    };
    use crate::authorization::{
        ChangeMemberRole, CreateShareLink, KeyReplacementReason, Operation, Permission,
        Permissions, ReplaceWorkspaceKey, SetAuditKey, ShareLevel, authorization_entry_hash,
    };
    use crate::federation::{
        AcceptInvite, AddMemberV2, AuditKeyIdContext, AuthorizationEntryContentV2,
        AuthorizationRefV2, ChainedKey, ContentHeaderV2, CoveredAccountSequence, CreateShareLinkV2,
        CreateWorkspaceV2, EncryptedMetadataV2, FederatedInviteContent, InviteAcceptanceContent,
        KeyReplacementReasonV2, LinkKeyItemV2, LinkKeysContentV2, OperationV2,
        ReplaceWorkspaceKeyV2, ResourceKeysV2, ResourcePurgeTombstoneContent,
        ResourceTrashEventContent, RoleDefinitionV2, SetAuditKeyV2, SignerV2, TrashAction,
        WorkspaceKeyContextId, WorkspaceKeyIdContext, WorkspaceSettingsV2, audit_key_id,
        authorization_entry_hash_v2, build_resource_key_item_v2, derive_role_id,
        federated_invite_hash, seal_update_batch_v2, sign_federated_invite, sign_invite_acceptance,
        workspace_key_id, workspace_metadata_key_v2,
    };
    use crate::keys::{
        GuestCertificateContent, LinkKeyInput, NewResourceKey, NewResourceKeys,
        guest_certificate_hash, wrap_link_keys,
    };
    use crate::sync::{AnyObject, Rejection, Submission};
    use crate::testing::{CloneKey, TestAccount, Workspace, kem_public, metadata, signing_key};
    use crate::wire::label::{aead, hpke as hpke_label, signature as sig_label};
    use crate::wire::ops::{encrypt_v2, seal, signed};
    use crate::wire::{AuthorizationRef, Signer};

    fn meta_v2(
        ws: Id,
        wk_id: Hash,
        wk: &[u8; 32],
        cert: Hash,
        generation: u32,
    ) -> EncryptedMetadataV2 {
        let ctx = WorkspaceKeyContextId {
            workspace: ws,
            workspace_key_id: wk_id,
        };
        let key = workspace_metadata_key_v2(wk, &ctx).unwrap();
        EncryptedMetadataV2 {
            workspace_key_id: wk_id,
            ciphertext: encrypt_v2(
                key.as_slice(),
                aead::WORKSPACE_METADATA_V2,
                &ctx,
                b"meta",
                &cert,
                generation,
            )
            .unwrap(),
        }
    }

    #[test]
    fn account_view_checkpoint_round_trips_empty_and_populated_states() {
        let acct_id = Id([0x11; 16]);
        let empty = AccountView::new(acct_id);
        let empty_bytes = empty.to_checkpoint_bytes();
        assert_eq!(
            &empty_bytes[..8],
            &ACCOUNT_CHECKPOINT_MAGIC,
            "account checkpoint carries RFMDACP\\0 magic"
        );
        let restored_empty = AccountView::from_checkpoint_bytes(acct_id, &empty_bytes).unwrap();
        assert_eq!(restored_empty, empty);

        // Wrong expected account ID is rejected.
        assert_eq!(
            AccountView::from_checkpoint_bytes(Id([0x22; 16]), &empty_bytes),
            Err(Error::InvalidValue)
        );

        // Build a rich AccountView with full + restricted devices, revocation,
        // authority rotation, encryption key, recovery key, home_server, and
        // recovery backup sequence.
        let mut acct = TestAccount::new();
        let full_dev1 = acct.device(DeviceKind::Full);
        let _full_dev2 = acct.device(DeviceKind::Full);
        let _restricted = acct.device(DeviceKind::Restricted(vec![ScopeEntry {
            workspace: Id([0xaa; 16]),
            resource: Some(Id([0xbb; 16])),
            permissions: Permissions::of(&[Permission::Edit, Permission::Comment]),
        }]));
        acct.revoke(&full_dev1);

        let enc_kem = kem_public();
        let rec_kem = kem_public();
        let cert_sk = acct.certification.clone_key();
        acct.push(
            &cert_sk,
            sig_label::ACCOUNT_ENCRYPTION_KEY,
            AccountRecordBody::AccountEncryptionKey(KeyRecord {
                generation: 0,
                key: enc_kem,
            }),
        );
        acct.push(
            &cert_sk,
            sig_label::RECOVERY_KEY,
            AccountRecordBody::RecoveryKey(KeyRecord {
                generation: 0,
                key: rec_kem.clone(),
            }),
        );
        acct.push(
            &cert_sk,
            sig_label::HOME_SERVER,
            AccountRecordBody::HomeServer(HomeServerRecord {
                server_name: b"alpha.example.com".to_vec(),
            }),
        );

        let mut view = AccountView::new(acct.account);
        let objects: Vec<_> = acct
            .records
            .iter()
            .map(|r| AnyObject::AccountRecord(r.clone()).to_object())
            .collect();
        view.apply(&Submission { objects }).unwrap();

        let backup_ctx = RecoveryBackupContext {
            account: acct.account,
            recovery_generation: 0,
            backup_sequence: 7,
        };
        let backup = RecoveryBackup {
            context: backup_ctx,
            ciphertext: seal(
                &rec_kem.0,
                hpke_label::RECOVERY_BACKUP,
                &backup_ctx,
                b"secret",
            )
            .unwrap(),
        };
        view.apply(&Submission {
            objects: vec![AnyObject::RecoveryBackup(backup).to_object()],
        })
        .unwrap();

        let cp = view.to_checkpoint_bytes();
        let restored = AccountView::from_checkpoint_bytes(acct.account, &cp).unwrap();
        assert_eq!(restored, view);
        assert_eq!(
            restored.log().unwrap().home_server(),
            Some("alpha.example.com")
        );
    }

    #[test]
    fn native_v2_workspace_checkpoint_round_trips_multi_thousand_resource_keys_guests_and_trash() {
        let mut owner = TestAccount::new();
        let owner_dev = owner.device(DeviceKind::Full);
        let mut member = TestAccount::new();
        let member_dev = member.device(DeviceKind::Full);
        let mut invitee = TestAccount::new();
        let invitee_dev = invitee.device(DeviceKind::Full);

        let ws = Id([0x31; 16]);
        let wk0 = [0x41; 32];
        let wk0_id = workspace_key_id(
            &WorkspaceKeyIdContext {
                workspace: ws,
                auth_parents: vec![],
                key_parents: vec![],
                author_certificate: owner_dev.certificate,
            },
            &wk0,
        );
        let salt = [0x77; 16];
        let editor_role = derive_role_id(ws, owner.account, owner_dev.certificate, salt);
        let editor_perms = Permissions::of(&[
            Permission::Edit,
            Permission::Delete,
            Permission::Purge,
            Permission::Comment,
            Permission::Share,
            Permission::ManageSharing,
        ]);

        let create = signed(
            &owner_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![],
                auth_parents: vec![],
                created: 1_000,
                author_account: owner.account,
                author_certificate: owner_dev.certificate,
                author_account_sequence: owner.sequence(),
                operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                    owner_fingerprint: owner.fingerprint(),
                    roles: vec![RoleDefinitionV2 {
                        role: editor_role,
                        salt,
                        permissions: editor_perms,
                        name: meta_v2(ws, wk0_id, &wk0, owner_dev.certificate, 0),
                    }],
                    settings: WorkspaceSettingsV2 {
                        trash_retention_days: 30,
                        history_retention_days: 90,
                        private_settings: meta_v2(ws, wk0_id, &wk0, owner_dev.certificate, 1),
                    },
                    key_id: wk0_id,
                }),
            },
        )
        .unwrap();
        let h0 = authorization_entry_hash_v2(&create);

        let accounts = BTreeMap::from([
            (owner.account, owner.log()),
            (member.account, member.log()),
            (invitee.account, invitee.log()),
        ]);
        let mut view = FederatedWorkspaceView::create_v2(&create, accounts).unwrap();

        // AddMember + AcceptInvite + SetAuditKey + CreateShareLink.
        let add_member = signed(
            &owner_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![h0],
                auth_parents: vec![h0],
                created: 2_000,
                author_account: owner.account,
                author_certificate: owner_dev.certificate,
                author_account_sequence: owner.sequence(),
                operation: OperationV2::AddMember(AddMemberV2 {
                    account: member.account,
                    identity_fingerprint: member.fingerprint(),
                    role: editor_role,
                    home_server: Some(b"beta.example.com".to_vec()),
                    address: None,
                }),
            },
        )
        .unwrap();
        let h1 = authorization_entry_hash_v2(&add_member);

        let invite = sign_federated_invite(
            FederatedInviteContent {
                workspace: ws,
                invite_id: Id([0x55; 16]),
                inviter_account: owner.account,
                invitee_account: invitee.account,
                invitee_fingerprint: invitee.fingerprint(),
                invitee_home_server: Some(b"gamma.example.com".to_vec()),
                role: editor_role,
                created: 2_500,
                expires: 10_000,
                signer: SignerV2 {
                    certificate: owner_dev.certificate,
                    account_sequence: owner.sequence(),
                    authorization: AuthorizationRefV2::single(h1),
                },
                preview: None,
            },
            &owner_dev.key,
        )
        .unwrap();
        let inv_hash = federated_invite_hash(&invite);
        let acceptance = sign_invite_acceptance(
            InviteAcceptanceContent {
                invite_hash: inv_hash,
                workspace: ws,
                invitee_account: invitee.account,
                invitee_certificate: invitee_dev.certificate,
                invitee_account_sequence: invitee.sequence(),
                created: 3_000,
            },
            &invitee_dev.key,
        )
        .unwrap();
        let accept_entry = signed(
            &invitee_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![h1],
                auth_parents: vec![h1],
                created: 3_000,
                author_account: invitee.account,
                author_certificate: invitee_dev.certificate,
                author_account_sequence: invitee.sequence(),
                operation: OperationV2::AcceptInvite(Box::new(AcceptInvite { invite, acceptance })),
            },
        )
        .unwrap();
        let h2 = authorization_entry_hash_v2(&accept_entry);

        let audit_kem = kem_public();
        let ak_id = audit_key_id(
            &AuditKeyIdContext {
                workspace: ws,
                auth_parents: vec![h2],
                key_parents: vec![],
                author_certificate: owner_dev.certificate,
            },
            &audit_kem,
        );
        let set_audit = signed(
            &owner_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![h2],
                auth_parents: vec![h2],
                created: 3_500,
                author_account: owner.account,
                author_certificate: owner_dev.certificate,
                author_account_sequence: owner.sequence(),
                operation: OperationV2::SetAuditKey(SetAuditKeyV2 {
                    key_id: ak_id,
                    key_parents: vec![],
                    key: audit_kem,
                }),
            },
        )
        .unwrap();
        let h3 = authorization_entry_hash_v2(&set_audit);

        let shared_res = Id([0x80; 16]);
        let link_id = Id([0x81; 16]);
        let grant_sk = signing_key();
        let create_link = signed(
            &owner_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![h3],
                auth_parents: vec![h3],
                created: 4_000,
                author_account: owner.account,
                author_certificate: owner_dev.certificate,
                author_account_sequence: owner.sequence(),
                operation: OperationV2::CreateShareLink(CreateShareLinkV2 {
                    link: link_id,
                    resource: shared_res,
                    level: ShareLevel::Edit,
                    expires: Some(99_000),
                    guest_limit: Some(5),
                    grant_key: SignaturePublicKey(grant_sk.verifying_key()),
                    access_token: Hash([0x99; 48]),
                    invitee_name: None,
                }),
            },
        )
        .unwrap();
        let h4 = authorization_entry_hash_v2(&create_link);

        let guest_sk = signing_key();
        let guest_cert = GuestCertificateContent {
            workspace: ws,
            link: link_id,
            guest: Id([0x82; 16]),
            signing_key: SignaturePublicKey(guest_sk.verifying_key()),
            encryption_key: kem_public(),
            level: ShareLevel::Edit,
            expires: Some(50_000),
        }
        .sign(&grant_sk)
        .unwrap();
        let guest_hash = guest_certificate_hash(&guest_cert);

        // Admit 2,500 resource keys across multiple batches + chained key + poisoned key.
        let signer = SignerV2 {
            certificate: member_dev.certificate,
            account_sequence: member.sequence(),
            authorization: AuthorizationRefV2::single(h4),
        };
        let mut stored_objects = vec![
            AnyObject::AuthorizationEntryV2(add_member).to_object(),
            AnyObject::AuthorizationEntryV2(accept_entry).to_object(),
            AnyObject::AuthorizationEntryV2(set_audit).to_object(),
            AnyObject::AuthorizationEntryV2(create_link).to_object(),
            AnyObject::GuestCertificate(guest_cert).to_object(),
        ];

        let mut shared_rk0_id = Hash::ZERO;
        let rk_secret = [0x61; 32];
        for chunk_idx in 0..25u32 {
            let mut items = Vec::with_capacity(100);
            for offset in 0..100u32 {
                let idx = chunk_idx * 100 + offset;
                let res = if idx == 0 {
                    shared_res
                } else {
                    let mut bytes = [0u8; 16];
                    bytes[..4].copy_from_slice(&idx.to_be_bytes());
                    bytes[15] = 0xee;
                    Id(bytes)
                };
                let item = build_resource_key_item_v2(
                    ws,
                    res,
                    wk0_id,
                    &wk0,
                    &rk_secret,
                    &[],
                    &member_dev.certificate,
                    idx,
                    0,
                )
                .unwrap();
                if idx == 0 {
                    shared_rk0_id = item.key_id;
                }
                items.push(item);
            }
            let rk_batch =
                ResourceKeysV2::sign(ws, wk0_id, signer.clone(), items, &member_dev.key).unwrap();
            stored_objects.push(AnyObject::ResourceKeysV2(rk_batch).to_object());
        }

        // Chain a second resource key on `shared_res`, wrap for `link_id`, plus
        // trash + restore events, purge tombstone on another resource, and content update.
        let rk2_secret = [0x62; 32];
        let chained_item = build_resource_key_item_v2(
            ws,
            shared_res,
            wk0_id,
            &wk0,
            &rk2_secret,
            &[(shared_rk0_id, &rk_secret)],
            &owner_dev.certificate,
            5_000,
            0,
        )
        .unwrap();
        let shared_rk1_id = chained_item.key_id;
        let owner_signer = SignerV2 {
            certificate: owner_dev.certificate,
            account_sequence: owner.sequence(),
            authorization: AuthorizationRefV2::single(h4),
        };
        let chained_batch = ResourceKeysV2::sign(
            ws,
            wk0_id,
            owner_signer.clone(),
            vec![chained_item],
            &owner_dev.key,
        )
        .unwrap();
        stored_objects.push(AnyObject::ResourceKeysV2(chained_batch).to_object());

        let link_keys = signed(
            &owner_dev.key,
            sig_label::LINK_KEY_V2,
            LinkKeysContentV2 {
                workspace: ws,
                link: link_id,
                signer: owner_signer.clone(),
                items: vec![LinkKeyItemV2 {
                    resource: shared_res,
                    resource_key_id: shared_rk1_id,
                    wrapped: meta_v2(ws, wk0_id, &wk0, owner_dev.certificate, 9).ciphertext,
                }],
            },
        )
        .unwrap();
        stored_objects.push(AnyObject::LinkKeysV2(link_keys).to_object());

        let trash_ev1 = signed(
            &member_dev.key,
            sig_label::RESOURCE_TRASH,
            ResourceTrashEventContent {
                workspace: ws,
                resource: shared_res,
                action: TrashAction::Trash,
                parents: vec![],
                created: 6_000,
                signer: signer.clone(),
            },
        )
        .unwrap();
        let trash_obj1 = AnyObject::ResourceTrashEvent(trash_ev1).to_object();
        let trash_h1 = Hash(crate::suite::hash::sha384(&[&crate::wire::encode(
            &trash_obj1,
        )]));
        let trash_ev2 = signed(
            &member_dev.key,
            sig_label::RESOURCE_TRASH,
            ResourceTrashEventContent {
                workspace: ws,
                resource: shared_res,
                action: TrashAction::Restore,
                parents: vec![trash_h1],
                created: 6_100,
                signer: signer.clone(),
            },
        )
        .unwrap();
        stored_objects.push(trash_obj1);
        stored_objects.push(AnyObject::ResourceTrashEvent(trash_ev2).to_object());

        let purged_res = Id([0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xee]);
        let purge = signed(
            &owner_dev.key,
            sig_label::RESOURCE_PURGE,
            ResourcePurgeTombstoneContent {
                workspace: ws,
                resource: purged_res,
                created: 7_000,
                signer: owner_signer.clone(),
            },
        )
        .unwrap();
        stored_objects.push(AnyObject::ResourcePurgeTombstone(purge).to_object());

        let update = seal_update_batch_v2(
            ContentHeaderV2 {
                workspace: ws,
                resource: shared_res,
                resource_key_id: shared_rk1_id,
                signer,
                sequence: 1,
            },
            b"hello checkpoint",
            &rk2_secret,
            &member_dev.key,
            0,
        )
        .unwrap();
        stored_objects.push(AnyObject::UpdateBatchV2(update).to_object());

        view.replay_stored_objects(&stored_objects).unwrap();

        // Poison one resource key to verify poisoned-set round-trip.
        let poisoned_res = Id([0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xee]);
        let poisoned_kid = *view
            .active_resource_key_ids(&poisoned_res)
            .iter()
            .next()
            .unwrap();
        view.mark_resource_key_poisoned(&poisoned_res, poisoned_kid);
        assert!(view.active_resource_key_ids(&poisoned_res).is_empty());

        let cp = view.to_checkpoint_bytes();
        assert_eq!(&cp[..8], &WORKSPACE_CHECKPOINT_MAGIC);

        let restored = FederatedWorkspaceView::from_checkpoint_bytes(ws, &cp, &[]).unwrap();
        assert_eq!(restored.dag.workspace, view.dag.workspace);
        assert_eq!(restored.dag.root, view.dag.root);
        assert_eq!(restored.dag.nodes, view.dag.nodes);
        assert_eq!(restored.dag.children, view.dag.children);
        assert_eq!(restored.dag.legacy_sequences, view.dag.legacy_sequences);
        assert_eq!(restored.dag.v2_upgrade_cutoff, view.dag.v2_upgrade_cutoff);
        assert!(
            restored
                .dag
                .cache
                .contains_key(&restored.current_state.frontier.frontier_hash()),
            "frontier cache is pre-seeded on decode"
        );
        assert_eq!(restored.current_state, view.current_state);
        assert_eq!(restored.directory, view.directory);
        assert!(restored.directory.guests.contains_key(&guest_hash));
        assert_eq!(restored.legacy_v1, None);
        assert_eq!(restored.resource_dags.len(), 2_500);
        assert_eq!(restored.resource_dags, view.resource_dags);
        assert_eq!(restored.sequences, view.sequences);
        assert_eq!(restored.purged_resources, BTreeSet::from([purged_res]));
        assert_eq!(restored.trash_events, view.trash_events);
        assert_eq!(restored.trash_event_heads, view.trash_event_heads);
    }

    #[test]
    fn legacy_v1_and_upgraded_v1_to_v2_workspace_checkpoints_preserve_shared_batches_and_state() {
        let mut owner = TestAccount::new();
        let owner_dev = owner.device(DeviceKind::Full);
        let mut member = TestAccount::new();
        let member_dev = member.device(DeviceKind::Full);

        let (mut ws_fixture, mut auth_log) = Workspace::create(&owner, &owner_dev);
        ws_fixture
            .add(
                &mut auth_log,
                &owner,
                &owner_dev,
                &member,
                ws_fixture.editor,
            )
            .unwrap();
        let ws = ws_fixture.workspace;

        let link_id = Id([0x51; 16]);
        let res1 = Id([0x61; 16]);
        let res2 = Id([0x62; 16]);
        let grant_sk = signing_key();
        let link_entry = ws_fixture.entry(
            &owner,
            &owner_dev,
            Operation::CreateShareLink(CreateShareLink {
                link: link_id,
                resource: res1,
                level: ShareLevel::Comment,
                expires: None,
                guest_limit: Some(10),
                grant_key: SignaturePublicKey(grant_sk.verifying_key()),
                access_token: Hash([0x33; 48]),
                invitee_name: None,
            }),
        );
        ws_fixture.apply(&mut auth_log, link_entry).unwrap();

        let rot_entry = ws_fixture.entry(
            &owner,
            &owner_dev,
            Operation::ReplaceWorkspaceKey(ReplaceWorkspaceKey {
                epoch: 1,
                reason: KeyReplacementReason::Manual,
                key_check: Hash([0x44; 48]),
                previous_key: metadata().ciphertext,
            }),
        );
        ws_fixture.apply(&mut auth_log, rot_entry).unwrap();

        let audit_entry = ws_fixture.entry(
            &owner,
            &owner_dev,
            Operation::SetAuditKey(SetAuditKey {
                generation: 0,
                key: kem_public(),
            }),
        );
        ws_fixture.apply(&mut auth_log, audit_entry).unwrap();

        let accounts =
            BTreeMap::from([(owner.account, owner.log()), (member.account, member.log())]);
        let mut view =
            FederatedWorkspaceView::create_legacy_v1(&ws_fixture.entries[0], accounts).unwrap();
        for e in &ws_fixture.entries[1..] {
            view.replay_object(&AnyObject::AuthorizationEntry(e.clone()).to_object())
                .unwrap();
        }

        let last_entry = ws_fixture.entries.last().unwrap();
        let v1_signer = Signer {
            certificate: member_dev.certificate,
            account_sequence: member.sequence(),
            authorization: AuthorizationRef {
                sequence: last_entry.tbs.sequence,
                entry: authorization_entry_hash(last_entry),
            },
        };
        let wk1 = [0x91; 32];
        let rk1 = [0xa1; 32];
        let rk2 = [0xa2; 32];
        let multi_batch = NewResourceKeys {
            workspace: ws,
            epoch: 1,
            workspace_key: &wk1,
            signer: v1_signer,
            keys: vec![
                NewResourceKey {
                    resource: res1,
                    version: 0,
                    key: &rk1,
                    previous: None,
                },
                NewResourceKey {
                    resource: res2,
                    version: 0,
                    key: &rk2,
                    previous: None,
                },
            ],
            wrap_generation: 0,
            chain_generation: 0,
        }
        .sign(&member_dev.key)
        .unwrap();
        view.replay_object(&AnyObject::ResourceKeys(multi_batch).to_object())
            .unwrap();

        let link_wrap = wrap_link_keys(
            ws,
            link_id,
            &[LinkKeyInput {
                resource: res1,
                version: 0,
                key: &rk1,
            }],
            &[0xb1; 32],
            v1_signer,
            0,
            &member_dev.key,
        )
        .unwrap();
        view.replay_object(&AnyObject::LinkKeys(link_wrap).to_object())
            .unwrap();

        let guest_cert = GuestCertificateContent {
            workspace: ws,
            link: link_id,
            guest: Id([0x71; 16]),
            signing_key: SignaturePublicKey(signing_key().verifying_key()),
            encryption_key: kem_public(),
            level: ShareLevel::Comment,
            expires: None,
        }
        .sign(&grant_sk)
        .unwrap();
        view.replay_object(&AnyObject::GuestCertificate(guest_cert).to_object())
            .unwrap();

        assert_eq!(
            view.frozen_legacy_v1().unwrap().batch_header_count(),
            1,
            "two resources from one batch share a single Arc<ResourceKeyBatch>"
        );

        // Pure legacy v1 round-trip.
        let v1_cp = view.to_checkpoint_bytes();
        let v1_restored = FederatedWorkspaceView::from_checkpoint_bytes(ws, &v1_cp, &[])
            .expect("v1 checkpoint decodes");
        assert!(!v1_restored.is_v2());
        assert_eq!(
            v1_restored.frozen_legacy_v1().unwrap().batch_header_count(),
            1,
            "batch table deduplication preserves Arc<ResourceKeyBatch> sharing"
        );
        assert_eq!(v1_restored.frozen_legacy_v1(), view.frozen_legacy_v1());
        assert_eq!(v1_restored.current_state, view.current_state);
        assert_eq!(
            v1_restored.legacy_resource_key_checks,
            view.legacy_resource_key_checks
        );

        // Now cross the one-way v1 -> v2 `ProtocolUpgrade` ratchet and round-trip again.
        let v1_tip = authorization_entry_hash(last_entry);
        let wk_v2 = [0xc2; 32];
        let wk_v2_id = workspace_key_id(
            &WorkspaceKeyIdContext {
                workspace: ws,
                auth_parents: vec![v1_tip],
                key_parents: vec![Hash([0x44; 48])],
                author_certificate: owner_dev.certificate,
            },
            &wk_v2,
        );
        let mut covered_accounts = vec![
            CoveredAccountSequence {
                account: owner.account,
                sequence: owner.sequence(),
            },
            CoveredAccountSequence {
                account: member.account,
                sequence: member.sequence(),
            },
        ];
        covered_accounts.sort();
        let upgrade = signed(
            &owner_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![v1_tip],
                auth_parents: vec![v1_tip],
                created: 10_000,
                author_account: owner.account,
                author_certificate: owner_dev.certificate,
                author_account_sequence: owner.sequence(),
                operation: OperationV2::ReplaceWorkspaceKey(ReplaceWorkspaceKeyV2 {
                    reason: KeyReplacementReasonV2::ProtocolUpgrade,
                    key_id: wk_v2_id,
                    key_parents: vec![Hash([0x44; 48])],
                    covered_accounts,
                    previous_keys: vec![ChainedKey {
                        key_id: Hash([0x44; 48]),
                        ciphertext: meta_v2(ws, wk_v2_id, &wk_v2, owner_dev.certificate, 0)
                            .ciphertext,
                    }],
                }),
            },
        )
        .unwrap();
        let mut upgraded = v1_restored;
        upgraded
            .replay_object(&AnyObject::AuthorizationEntryV2(upgrade).to_object())
            .unwrap();
        assert!(upgraded.is_v2());
        assert!(upgraded.has_legacy_v1_entries());

        let up_cp = upgraded.to_checkpoint_bytes();
        let up_restored = FederatedWorkspaceView::from_checkpoint_bytes(ws, &up_cp, &[]).unwrap();
        assert!(up_restored.is_v2());
        assert!(up_restored.has_legacy_v1_entries());
        assert_eq!(up_restored.current_state, upgraded.current_state);
        assert_eq!(up_restored.frozen_legacy_v1(), upgraded.frozen_legacy_v1());

        // Further v1 writes remain blocked after restoring the upgraded checkpoint.
        let forbidden_v1 = ws_fixture.entry(
            &owner,
            &owner_dev,
            Operation::ChangeMemberRole(ChangeMemberRole {
                account: member.account,
                role: ws_fixture.viewer,
            }),
        );
        let mut check_view = up_restored;
        assert_eq!(
            check_view.replay_object(&AnyObject::AuthorizationEntry(forbidden_v1).to_object()),
            Err(Rejection::Invalid)
        );
    }

    #[test]
    fn fresh_accounts_overlay_enforces_idle_device_revocation_immediately_on_wake() {
        let mut owner = TestAccount::new();
        let owner_dev = owner.device(DeviceKind::Full);
        let mut member = TestAccount::new();
        let compromised_dev = member.device(DeviceKind::Full);
        let _clean_dev = member.device(DeviceKind::Full);

        let ws = Id([0xd1; 16]);
        let wk0 = [0xd2; 32];
        let wk0_id = workspace_key_id(
            &WorkspaceKeyIdContext {
                workspace: ws,
                auth_parents: vec![],
                key_parents: vec![],
                author_certificate: owner_dev.certificate,
            },
            &wk0,
        );
        let create = signed(
            &owner_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![],
                auth_parents: vec![],
                created: 1_000,
                author_account: owner.account,
                author_certificate: owner_dev.certificate,
                author_account_sequence: owner.sequence(),
                operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                    owner_fingerprint: owner.fingerprint(),
                    roles: vec![],
                    settings: WorkspaceSettingsV2 {
                        trash_retention_days: 30,
                        history_retention_days: 30,
                        private_settings: meta_v2(ws, wk0_id, &wk0, owner_dev.certificate, 0),
                    },
                    key_id: wk0_id,
                }),
            },
        )
        .unwrap();
        let h0 = authorization_entry_hash_v2(&create);

        let mut view = FederatedWorkspaceView::create_v2(
            &create,
            BTreeMap::from([(owner.account, owner.log()), (member.account, member.log())]),
        )
        .unwrap();

        let add_member = signed(
            &owner_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![h0],
                auth_parents: vec![h0],
                created: 2_000,
                author_account: owner.account,
                author_certificate: owner_dev.certificate,
                author_account_sequence: owner.sequence(),
                operation: OperationV2::AddMember(AddMemberV2 {
                    account: member.account,
                    identity_fingerprint: member.fingerprint(),
                    role: Id::OWNER_ROLE,
                    home_server: None,
                    address: None,
                }),
            },
        )
        .unwrap();
        let h1 = authorization_entry_hash_v2(&add_member);
        view.replay_object(&AnyObject::AuthorizationEntryV2(add_member).to_object())
            .unwrap();
        assert!(!view.current_state().needs_key_replacement);

        // Workspace checkpoints and goes idle.
        let cp = view.to_checkpoint_bytes();

        // Pre-revocation: compromised_dev signs an entry at its old account_sequence
        // BEFORE member revokes compromised_dev on their `:account` scope, AND
        // attempts to sign a post-revocation entry referencing the new sequence.
        let pre_revocation_seq = member.sequence();
        member.revoke(&compromised_dev);
        let cert_sk = member.certification.clone_key();
        member.push(
            &cert_sk,
            sig_label::HOME_SERVER,
            AccountRecordBody::HomeServer(HomeServerRecord {
                server_name: b"member.example.org".to_vec(),
            }),
        );
        let fresh_member_log = member.log();
        assert!(fresh_member_log.sequence() > pre_revocation_seq);

        // Wake from checkpoint passing `fresh_accounts`.
        let mut woke = FederatedWorkspaceView::from_checkpoint_bytes(
            ws,
            &cp,
            std::slice::from_ref(&fresh_member_log),
        )
        .unwrap();

        // 1. Key replacement requirement & participating_servers reflect the fresh log immediately!
        assert!(
            woke.current_state().needs_key_replacement,
            "member device revocation while idle triggers needs_key_replacement on wake"
        );
        assert!(
            woke.participating_servers().contains("member.example.org"),
            "home_server update while idle is reflected immediately on wake"
        );

        // 2. Compromised device attempting to submit an authorization entry at the
        // current account sequence is rejected with Forbidden!
        let forged_entry = signed(
            &compromised_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![h1],
                auth_parents: vec![h1],
                created: 5_000,
                author_account: member.account,
                author_certificate: compromised_dev.certificate,
                author_account_sequence: fresh_member_log.sequence(),
                operation: OperationV2::DeleteWorkspace,
            },
        )
        .unwrap();
        assert_eq!(
            woke.apply(&Submission {
                objects: vec![AnyObject::AuthorizationEntryV2(forged_entry).to_object()],
            }),
            Err((0, Rejection::Forbidden))
        );
    }

    #[test]
    fn corrupt_truncated_wrong_id_and_oversized_length_checkpoints_are_rejected() {
        let mut owner = TestAccount::new();
        let owner_dev = owner.device(DeviceKind::Full);
        let ws = Id([0xe1; 16]);
        let wk0 = [0xe2; 32];
        let wk0_id = workspace_key_id(
            &WorkspaceKeyIdContext {
                workspace: ws,
                auth_parents: vec![],
                key_parents: vec![],
                author_certificate: owner_dev.certificate,
            },
            &wk0,
        );
        let create = signed(
            &owner_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![],
                auth_parents: vec![],
                created: 1_000,
                author_account: owner.account,
                author_certificate: owner_dev.certificate,
                author_account_sequence: owner.sequence(),
                operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                    owner_fingerprint: owner.fingerprint(),
                    roles: vec![],
                    settings: WorkspaceSettingsV2 {
                        trash_retention_days: 30,
                        history_retention_days: 30,
                        private_settings: meta_v2(ws, wk0_id, &wk0, owner_dev.certificate, 0),
                    },
                    key_id: wk0_id,
                }),
            },
        )
        .unwrap();
        let view = FederatedWorkspaceView::create_v2(
            &create,
            BTreeMap::from([(owner.account, owner.log())]),
        )
        .unwrap();
        let cp = view.to_checkpoint_bytes();

        // Wrong workspace ID.
        assert_eq!(
            FederatedWorkspaceView::from_checkpoint_bytes(Id([0xff; 16]), &cp, &[]),
            Err(Error::InvalidValue)
        );

        // Account magic passed to workspace decoder and vice versa.
        let acct_cp = AccountView::new(owner.account).to_checkpoint_bytes();
        assert_eq!(
            FederatedWorkspaceView::from_checkpoint_bytes(ws, &acct_cp, &[]),
            Err(Error::InvalidValue)
        );
        assert_eq!(
            AccountView::from_checkpoint_bytes(owner.account, &cp),
            Err(Error::InvalidValue)
        );

        // Wrong format version.
        let mut bad_ver = cp.clone();
        bad_ver[8..12].copy_from_slice(&99u32.to_be_bytes());
        assert_eq!(
            FederatedWorkspaceView::from_checkpoint_bytes(ws, &bad_ver, &[]),
            Err(Error::InvalidValue)
        );

        // Trailing bytes.
        let mut trailing = cp.clone();
        trailing.push(0);
        assert_eq!(
            FederatedWorkspaceView::from_checkpoint_bytes(ws, &trailing, &[]),
            Err(Error::TrailingBytes)
        );

        // Truncated at various offsets.
        for cut in [0, 4, 8, 12, 28, cp.len() / 2, cp.len() - 1] {
            assert!(
                FederatedWorkspaceView::from_checkpoint_bytes(ws, &cp[..cut], &[]).is_err(),
                "truncated at {cut} must fail"
            );
        }

        // Malicious u32::MAX node count must fail immediately with Truncated without OOM.
        let mut huge_count = Vec::new();
        huge_count.extend_from_slice(&WORKSPACE_CHECKPOINT_MAGIC);
        huge_count.extend_from_slice(&CHECKPOINT_FORMAT_VERSION.to_be_bytes());
        huge_count.extend_from_slice(&ws.0);
        huge_count.extend_from_slice(&[0xaa; 48]); // root
        huge_count.extend_from_slice(&u32::MAX.to_be_bytes()); // nodes count = 4B
        assert_eq!(
            FederatedWorkspaceView::from_checkpoint_bytes(ws, &huge_count, &[]),
            Err(Error::Truncated)
        );
    }

    #[test]
    fn replay_stored_objects_rolls_back_entire_batch_on_rejection() {
        let mut owner = TestAccount::new();
        let owner_dev = owner.device(DeviceKind::Full);
        let ws = Id([0xf1; 16]);
        let wk0 = [0xf2; 32];
        let wk0_id = workspace_key_id(
            &WorkspaceKeyIdContext {
                workspace: ws,
                auth_parents: vec![],
                key_parents: vec![],
                author_certificate: owner_dev.certificate,
            },
            &wk0,
        );
        let create = signed(
            &owner_dev.key,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace: ws,
                parents: vec![],
                auth_parents: vec![],
                created: 1_000,
                author_account: owner.account,
                author_certificate: owner_dev.certificate,
                author_account_sequence: owner.sequence(),
                operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                    owner_fingerprint: owner.fingerprint(),
                    roles: vec![],
                    settings: WorkspaceSettingsV2 {
                        trash_retention_days: 30,
                        history_retention_days: 30,
                        private_settings: meta_v2(ws, wk0_id, &wk0, owner_dev.certificate, 0),
                    },
                    key_id: wk0_id,
                }),
            },
        )
        .unwrap();
        let h0 = authorization_entry_hash_v2(&create);
        let mut view = FederatedWorkspaceView::create_v2(
            &create,
            BTreeMap::from([(owner.account, owner.log())]),
        )
        .unwrap();
        let before = view.clone();

        let res = Id([0xf3; 16]);
        let rk = [0xf4; 32];
        let item = build_resource_key_item_v2(
            ws,
            res,
            wk0_id,
            &wk0,
            &rk,
            &[],
            &owner_dev.certificate,
            0,
            0,
        )
        .unwrap();
        let rk_obj = AnyObject::ResourceKeysV2(
            ResourceKeysV2::sign(
                ws,
                wk0_id,
                SignerV2 {
                    certificate: owner_dev.certificate,
                    account_sequence: owner.sequence(),
                    authorization: AuthorizationRefV2::single(h0),
                },
                vec![item],
                &owner_dev.key,
            )
            .unwrap(),
        )
        .to_object();
        let bad_obj = crate::sync::Object {
            object_type: crate::sync::ObjectType::ResourceKeysV2,
            bytes: vec![1, 2, 3],
        };

        assert_eq!(
            view.replay_stored_objects(&[rk_obj, bad_obj]),
            Err((1, Rejection::Invalid))
        );
        assert_eq!(view, before, "failed batch rolls back earlier admissions");
    }
}
