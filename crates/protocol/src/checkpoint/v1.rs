//! Binary checkpoint codec for legacy v1 workspace views and verified directories.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::acceptance::{KeyVersion, ResourceKeyVersions, Verified};
use crate::authorization::{
    AuthorizationLog, EncryptedMetadata, Member, Permissions, Role, ShareLevel, ShareLink,
    WorkspaceSettings, WorkspaceState,
};
use crate::keys::{GuestCertificate, ResourceKeyBatch, ResourceKeyItem};
use crate::sync::{ResourceEntry, WorkspaceView as LegacyV1View};
use crate::wire::{
    Decode, Encode, Error, Hash, Id, KemPublicKey, Reader, SignaturePublicKey, Writer,
};

use super::account::{read_account_log, write_account_log};
use super::codec::{
    read_bool, read_btreemap, read_btreeset, read_len, read_vec, write_bool, write_btreemap,
    write_btreeset, write_slice,
};

pub(super) fn write_verified_directory(
    writer: &mut Writer,
    dir: &Verified,
    expected_workspace: Id,
) {
    let _ = expected_workspace;
    write_btreemap(writer, &dir.accounts, |w, k| k.encode(w), write_account_log);
    write_btreemap(writer, &dir.guests, |w, k| k.encode(w), |w, g| g.encode(w));
}

pub(super) fn read_verified_directory(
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

pub(super) fn write_sequences_map(
    writer: &mut Writer,
    sequences: &BTreeMap<(Id, Hash, u64), Hash>,
) {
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

pub(super) fn read_sequences_map(
    reader: &mut Reader<'_>,
) -> Result<BTreeMap<(Id, Hash, u64), Hash>, Error> {
    read_btreemap(
        reader,
        16 + 48 + 8 + 48,
        |r| Ok((Id::decode(r)?, Hash::decode(r)?, r.u64()?)),
        Hash::decode,
    )
}

pub(super) fn write_legacy_v1_view(
    writer: &mut Writer,
    legacy: &LegacyV1View,
    expected_workspace: Id,
) {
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

pub(super) fn read_legacy_v1_view(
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
