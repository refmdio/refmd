//! Detecting forks (threat model, C4): the server showing this device a
//! history of a workspace or an account that cannot be the one it showed
//! before, or that other principals saw.
//!
//! A server stores the objects of a scope in one order, and the core accepts
//! at most one authorization entry and one account record at each sequence
//! number. So this device has evidence of a fork when the server serves:
//!
//! - an authorization entry at a sequence number already accepted, other than
//!   the accepted one, or one at the next sequence number that does not
//!   follow the accepted entries;
//! - a workspace object that the core refuses as conflicting: one whose
//!   signer refers to a state of the workspace other than the accepted one,
//!   or a resource key version already accepted with other keys;
//! - an account record at a sequence number already accepted, other than the
//!   accepted one.
//!
//! The device then records the fork, reports it, and until the user dismisses
//! it delivers no keys in the workspace and adds no members to it, since the
//! membership it sees may not be the one others see; a fork of an account
//! stops deliveries to that account, and a fork of this device's own account
//! stops all of them. Changes already queued for a forked workspace, and
//! everything this device would send while its own account is forked, wait
//! until the fork is dismissed.

use refmd_protocol::account::AccountRecord;
use refmd_protocol::authorization::{AuthorizationEntry, authorization_entry_hash};
use refmd_protocol::policy::{
    AuthEntryFork, classify_auth_entry_fork, should_hold_outbox, should_refuse_forked,
};
use refmd_protocol::sync::{AnyObject, Object};
use refmd_protocol::wire::{AuthorizationRef, Id, encode};
use rusqlite::{OptionalExtension, params};

use crate::{Engine, Error, Scope};

/// A fork this device detected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fork {
    pub scope: Scope,
    /// What the server served.
    pub evidence: Evidence,
}

/// What the server served that shows a fork.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Evidence {
    /// A second authorization entry at an accepted sequence number.
    SecondEntry { sequence: u64 },
    /// An entry at the next sequence number that follows another history.
    OtherHistory { sequence: u64 },
    /// An object whose signer names another state of the workspace, or that
    /// gives an accepted resource key version other keys.
    ConflictingObject,
    /// A second account record at an accepted sequence number.
    SecondRecord { sequence: u64 },
}

impl Evidence {
    /// The stored form.
    fn to_text(self) -> String {
        match self {
            Self::SecondEntry { sequence } => format!("second-entry:{sequence}"),
            Self::OtherHistory { sequence } => format!("other-history:{sequence}"),
            Self::ConflictingObject => "conflicting-object".to_owned(),
            Self::SecondRecord { sequence } => format!("second-record:{sequence}"),
        }
    }

    fn from_text(text: &str) -> Self {
        let (kind, sequence) = text.split_once(':').unwrap_or((text, ""));
        let sequence = sequence.parse().unwrap_or(0);
        match kind {
            "second-entry" => Self::SecondEntry { sequence },
            "other-history" => Self::OtherHistory { sequence },
            "second-record" => Self::SecondRecord { sequence },
            _ => Self::ConflictingObject,
        }
    }

    /// The evidence in an English sentence, for logs and warnings.
    pub fn describe(self) -> String {
        match self {
            Self::SecondEntry { sequence } => {
                format!("a second authorization entry at sequence number {sequence}")
            }
            Self::OtherHistory { sequence } => format!(
                "an authorization entry at sequence number {sequence} that follows another history"
            ),
            Self::ConflictingObject => {
                "an object that conflicts with the workspace's accepted history".to_owned()
            }
            Self::SecondRecord { sequence } => {
                format!("a second account record at sequence number {sequence}")
            }
        }
    }
}

fn setting_name(scope: Scope) -> String {
    let (kind, id) = match scope {
        Scope::Account(id) => ("account", id),
        Scope::Workspace(id) => ("workspace", id),
    };
    let hex: String = id.0.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("fork.{kind}.{hex}")
}

impl Engine {
    /// The forks detected and not dismissed.
    pub fn forks(&self) -> Result<Vec<Fork>, Error> {
        let mut statement = self
            .store()
            .connection()
            .prepare("SELECT name, value FROM settings WHERE name LIKE 'fork.%' ORDER BY name")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        let mut forks = Vec::new();
        for row in rows {
            let (name, value) = row?;
            let mut parts = name.splitn(3, '.');
            let (Some(_), Some(kind), Some(hex)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let Some(id) = parse_hex_id(hex) else {
                continue;
            };
            let scope = match kind {
                "account" => Scope::Account(id),
                "workspace" => Scope::Workspace(id),
                _ => continue,
            };
            forks.push(Fork {
                scope,
                evidence: Evidence::from_text(&String::from_utf8_lossy(&value)),
            });
        }
        Ok(forks)
    }

    /// Whether a fork of `scope` was detected and not dismissed.
    pub fn is_forked(&self, scope: Scope) -> Result<bool, Error> {
        Ok(self
            .store()
            .connection()
            .query_row(
                "SELECT 1 FROM settings WHERE name = ?1",
                [setting_name(scope)],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Forgets a detected fork, after the user resolved it, for example by
    /// confirming with the other members which history is theirs.
    pub fn dismiss_fork(&mut self, scope: Scope) -> Result<(), Error> {
        self.store().connection().execute(
            "DELETE FROM settings WHERE name = ?1",
            [setting_name(scope)],
        )?;
        Ok(())
    }

    /// Refuses to deliver keys in `workspace` or to change its members while
    /// a fork of it, or of this device's account, is not dismissed; and to
    /// add `account` while its log is forked.
    pub(crate) fn refuse_if_forked(
        &self,
        workspace: Option<Id>,
        account: Option<Id>,
    ) -> Result<(), Error> {
        let own_forked = match self.account()? {
            Some(own) => self.is_forked(Scope::Account(own))?,
            None => false,
        };
        let workspace_forked = match workspace {
            Some(ws) => self.is_forked(Scope::Workspace(ws))?,
            None => false,
        };
        let account_forked = match account {
            Some(acct) => self.is_forked(Scope::Account(acct))?,
            None => false,
        };
        if should_refuse_forked(own_forked, workspace_forked, account_forked) {
            return Err(Error::Refused(
                "the server showed this device a history that others may not see",
            ));
        }
        Ok(())
    }

    /// The warning shown when a fork of `scope` is detected.
    pub(crate) fn fork_warning(&self, scope: Scope) -> String {
        let what = match scope {
            Scope::Workspace(workspace) => match self.workspace_name(workspace) {
                Some(name) => format!("the workspace “{name}”"),
                None => "a workspace".to_owned(),
            },
            Scope::Account(account) if self.account().ok().flatten() == Some(account) => {
                "your account".to_owned()
            }
            Scope::Account(account) => match self.person_name(account) {
                Some(email) => format!("the account of {email}"),
                None => "another account".to_owned(),
            },
        };
        format!(
            "The server showed this device a history of {what} that differs from the one it \
             showed before, which may mean that others see another one. Until you dismiss this \
             warning after checking with the other members, this device shares no keys and adds \
             no members there."
        )
    }

    /// The queued submissions of `scope` that may be sent now: none while
    /// the scope, or this device's own account, is forked.
    pub(crate) fn sendable(&self, scope: Scope) -> Result<Vec<crate::outbox::Queued>, Error> {
        if self.holds(scope)? {
            return Ok(Vec::new());
        }
        let mut queued = crate::outbox::pending(self.store().connection(), scope)?;
        // Within a workspace outbox, deliver attachment manifests ahead of
        // document update batches so collaborators already hold the manifest
        // (and its uploaded chunks) before receiving the Markdown link that
        // references it, while keeping all control/key submissions strictly
        // ahead of both.
        if matches!(scope, Scope::Workspace(_)) && queued.len() > 1 {
            // Key-replacing `ResourceKeysV2` submissions supersede an existing
            // resource key at the current authorization frontier, so earlier
            // edits sealed under the superseded key must never be reordered
            // after the rotation, and post-rotation edits must never be
            // reordered ahead of it. Sort by `workspace_outbox_tier` within
            // each contiguous slice between rotation barriers.
            let mut start = 0;
            for idx in 0..queued.len() {
                if is_resource_key_replacement(&queued[idx]) {
                    if idx > start + 1 {
                        queued[start..idx].sort_by_key(workspace_outbox_tier);
                    }
                    start = idx + 1;
                }
            }
            if queued.len() > start + 1 {
                queued[start..].sort_by_key(workspace_outbox_tier);
            }
        }
        Ok(queued)
    }

    /// Whether what this device sends in `scope` waits for a fork to be
    /// dismissed.
    pub(crate) fn holds(&self, scope: Scope) -> Result<bool, Error> {
        let own = self.account()?.map(Scope::Account);
        let own_forked = own.is_some_and(|own| self.is_forked(own).unwrap_or(true));
        Ok(should_hold_outbox(self.is_forked(scope)?, own_forked))
    }

    /// Records a fork once; returns whether it is new.
    pub(crate) fn record_fork(&self, scope: Scope, evidence: &Evidence) -> Result<bool, Error> {
        let inserted = self.store().connection().execute(
            "INSERT OR IGNORE INTO settings (name, value) VALUES (?1, ?2)",
            params![setting_name(scope), evidence.to_text().as_bytes()],
        )?;
        Ok(inserted > 0)
    }

    /// The evidence of a fork that a workspace object the core refused as
    /// conflicting carries, if it is one.
    pub(crate) fn workspace_fork_evidence(
        &self,
        workspace: Id,
        object: &Object,
    ) -> Option<Evidence> {
        let log = self.workspace(&workspace)?.frozen_legacy_v1()?.log();
        let current = log.current().sequence();
        match object.parse() {
            Ok(AnyObject::AuthorizationEntry(entry)) => entry_fork(log, current, &entry),
            // The core refuses other objects as conflicting only when their
            // signer refers to another state of the workspace, or when they
            // give a resource key version already accepted.
            Ok(_) => Some(Evidence::ConflictingObject),
            Err(_) => None,
        }
    }

    /// The evidence of a fork that an account record carries: another record
    /// at a sequence number already accepted.
    pub(crate) fn account_fork_evidence(
        &self,
        account: Id,
        record: &AccountRecord,
    ) -> Result<Option<Evidence>, Error> {
        let stored: Option<Vec<u8>> = self
            .store()
            .connection()
            .query_row(
                "SELECT record FROM account_records WHERE account = ?1 AND sequence = ?2",
                params![account.0.to_vec(), record.tbs.sequence as i64],
                |row| row.get(0),
            )
            .optional()?;
        Ok(stored
            .filter(|stored| *stored != encode(record))
            .map(|_| Evidence::SecondRecord {
                sequence: record.tbs.sequence,
            }))
    }
}

fn is_resource_key_replacement(item: &crate::outbox::Queued) -> bool {
    use refmd_protocol::sync::{AnyObject, ObjectType};
    item.submission.objects.iter().any(|object| {
        object.object_type == ObjectType::ResourceKeysV2
            && matches!(
                object.parse(),
                Ok(AnyObject::ResourceKeysV2(batch))
                    if batch.items.iter().any(|rk| !rk.key_parents.is_empty())
            )
    })
}

fn workspace_outbox_tier(item: &crate::outbox::Queued) -> u8 {
    use refmd_protocol::sync::ObjectType;
    if item.submission.objects.is_empty() {
        return 0;
    }
    let mut has_manifest = false;
    let mut has_purge_tombstone = false;
    let mut all_content_or_lifecycle = true;
    for object in &item.submission.objects {
        match object.object_type {
            ObjectType::ResourcePurgeTombstone => {
                has_purge_tombstone = true;
            }
            ObjectType::AttachmentManifest | ObjectType::AttachmentManifestV2 => {
                has_manifest = true;
            }
            ObjectType::UpdateBatch
            | ObjectType::UpdateBatchV2
            | ObjectType::Snapshot
            | ObjectType::SnapshotV2
            | ObjectType::CommentEvent
            | ObjectType::CommentEventV2
            | ObjectType::ResourceTrashEvent => {}
            _ => {
                all_content_or_lifecycle = false;
                break;
            }
        }
    }
    if !all_content_or_lifecycle {
        0
    } else if has_purge_tombstone {
        3
    } else if has_manifest {
        1
    } else {
        2
    }
}

fn entry_fork(
    log: &refmd_protocol::authorization::AuthorizationLog,
    current: u64,
    entry: &AuthorizationEntry,
) -> Option<Evidence> {
    let sequence = entry.tbs.sequence;
    let matches_accepted = sequence <= current
        && log
            .state(&AuthorizationRef {
                sequence,
                entry: authorization_entry_hash(entry),
            })
            .is_ok();
    match classify_auth_entry_fork(sequence, current, matches_accepted) {
        AuthEntryFork::None => None,
        AuthEntryFork::SecondEntry => Some(Evidence::SecondEntry { sequence }),
        AuthEntryFork::OtherHistory => Some(Evidence::OtherHistory { sequence }),
    }
}

fn parse_hex_id(hex: &str) -> Option<Id> {
    if hex.len() != 32 {
        return None;
    }
    let mut id = [0u8; 16];
    for (index, byte) in id.iter_mut().enumerate() {
        *byte = u8::from_str_radix(hex.get(index * 2..index * 2 + 2)?, 16).ok()?;
    }
    Some(Id(id))
}
