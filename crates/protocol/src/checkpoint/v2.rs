//! Binary checkpoint codec for v2 federated authorization DAGs, resolved state,
//! and resource key DAGs.

use std::collections::{BTreeMap, BTreeSet};

use crate::authorization::{EncryptedMetadata, Permissions, ShareLevel};
use crate::federation::state_res::{
    AcceptedAuditKey, AcceptedWorkspaceKey, AuthorizationDag, DagNode, NodeOrigin, NormalizedOp,
    ResolvedMember, ResolvedMetadata, ResolvedShareLink, ResolvedWorkspaceState, ResourceKeyDag,
    ResourceKeyNode,
};
use crate::federation::{CoveredAccountSequence, EncryptedMetadataV2, KeyReplacementReasonV2};
use crate::wire::{
    Decode, Encode, Error, Hash, Id, KemPublicKey, Reader, SignaturePublicKey, Writer,
};

use super::codec::{
    read_bool, read_btreemap, read_btreeset, read_frontier, read_len, read_opt, read_server_name,
    read_vec, write_bool, write_btreemap, write_btreeset, write_frontier, write_opt,
    write_server_name, write_slice,
};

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

pub(super) fn write_authorization_dag(writer: &mut Writer, dag: &AuthorizationDag) {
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

pub(super) fn read_authorization_dag(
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

pub(super) fn write_resolved_state(writer: &mut Writer, state: &ResolvedWorkspaceState) {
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

pub(super) fn read_resolved_state(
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

pub(super) fn write_resource_key_dag(writer: &mut Writer, dag: &ResourceKeyDag) {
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

pub(super) fn read_resource_key_dag(reader: &mut Reader<'_>) -> Result<ResourceKeyDag, Error> {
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
