//! Zero-dependency binary checkpoint serialization and deserialization for
//! [`AccountView`] and [`FederatedWorkspaceView`].
//!
//! Server scope processes persist their verified in-memory views as binary
//! checkpoints in `scope_checkpoints` so cold wakes restore in `O(1)` without
//! re-verifying historical ML-DSA-87 signatures, while overlaying fresh
//! [`AccountLog`]s to enforce any device revocations, key rotations, or
//! `home_server` updates that occurred while a workspace scope was idle.

mod account;
mod codec;
mod v1;
mod v2;

use crate::account::AccountLog;
use crate::federation::FederatedWorkspaceView;
use crate::wire::{Decode, Encode, Error, Hash, Id, Writer};

use codec::{
    open_reader, read_bool, read_btreemap, read_btreeset, read_opt, write_bool, write_btreemap,
    write_btreeset, write_header, write_opt,
};
use v1::{
    read_legacy_v1_view, read_sequences_map, read_verified_directory, write_legacy_v1_view,
    write_sequences_map, write_verified_directory,
};
use v2::{
    read_authorization_dag, read_resolved_state, read_resource_key_dag, write_authorization_dag,
    write_resolved_state, write_resource_key_dag,
};

/// 8-byte magic header identifying an [`AccountView`](crate::sync::AccountView) checkpoint.
pub const ACCOUNT_CHECKPOINT_MAGIC: [u8; 8] = *b"RFMDACP\0";

/// 8-byte magic header identifying a [`FederatedWorkspaceView`] checkpoint.
pub const WORKSPACE_CHECKPOINT_MAGIC: [u8; 8] = *b"RFMDWCP\0";

/// Binary format version for view checkpoints. Bump whenever any field layout
/// in this module changes so servers transparently fall back to full replay.
pub const CHECKPOINT_FORMAT_VERSION: u32 = 1;

/// Maximum serialized checkpoint size accepted on decode (256 MiB).
pub const MAX_CHECKPOINT_BYTES: usize = 256 * 1024 * 1024;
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
mod tests;
