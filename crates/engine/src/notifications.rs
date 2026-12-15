//! Notifications (requirement F-SHARE-5; key hierarchy, section 6.7): about
//! mentions, replies, and shares, encrypted to the recipient's account
//! encryption key and signed by the sender's device; and about security
//! events, which this device derives from the account logs it has verified.

use std::collections::{BTreeMap, BTreeSet};

use refmd_protocol::acceptance::{Context, OpenedComment, Principal, Verified};
use refmd_protocol::account::AccountRecordBody;
use refmd_protocol::content::{
    CommentBody, CommentEvent, CommentEventType, NotificationBody, NotificationContext,
    NotificationType, notification_excerpt, notification_hash, open_comment_event,
    open_notification, seal_notification,
};
use refmd_protocol::federation::{
    FederatedWorkspaceView, NotificationV2, notification_hash_v2, open_comment_event_v2,
    open_notification_v2,
};
use refmd_protocol::suite::{KemSuite, kem};
use refmd_protocol::sync::{AnyObject, Object, Submission};
use refmd_protocol::wire::{Hash, Id, Timestamp, decode, encode};
use rusqlite::{OptionalExtension, params};

use crate::federation::load_resource_key_v2_in;
use crate::secrets::{self, name};
use crate::{Engine, Error, Scope, outbox};

/// The device setting that records the members to tell they were added.
const SHARES: &str = "notifications.shares";
/// The device setting that records which notifications were read.
const READ: &str = "notifications.read";
/// How much later than the server stored it a sender may say it created a
/// notification, for clocks that differ.
const CLOCK_SKEW: u64 = 5 * 60 * 1000;

/// How many notifications of one sender in one workspace are shown, newest
/// first, so that a member or guest cannot bury the others under a flood.
pub const MAX_PER_SENDER: usize = 100;

/// How many opened notifications a device keeps per workspace; older ones
/// are deleted with their objects.
pub const MAX_KEPT_PER_WORKSPACE: usize = 500;

/// How long the server keeps a notification (sync, section 3.2): a time
/// given more than this before the server stored it is shown as this long
/// before.
const NOTIFICATION_RETENTION: u64 = 30 * 24 * 60 * 60 * 1000;

/// What a notification is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NotificationKind {
    /// Someone mentioned this account in a comment.
    Mention,
    /// Someone replied in a thread this account took part in.
    Reply,
    /// Someone added this account to a workspace.
    Share,
    /// A device was added to this account.
    DeviceAdded,
    /// A device was removed from this account.
    DeviceRemoved,
    /// An account's keys were replaced, by removing a full device: this
    /// account's, or another member's.
    KeysReplaced,
    /// This device lost a workspace: its account left it or was removed,
    /// and the device deleted its data (storage, section 7). The excerpt is
    /// the workspace's name as the device last knew it.
    RemovedFromWorkspace,
    /// A workspace this account belonged to was deleted by an owner, and this
    /// device deleted its local data. The excerpt is the workspace's last known
    /// name.
    WorkspaceDeleted,
}

/// A notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationItem {
    /// Stable on this device, for marking it read.
    pub id: String,
    pub kind: NotificationKind,
    pub workspace: Option<Id>,
    pub resource: Option<Id>,
    pub comment: Option<Id>,
    pub excerpt: String,
    /// The account it is from, or about.
    pub account: Option<Id>,
    pub at: Timestamp,
    pub read: bool,
}

/// An excerpt of at most 1024 bytes, cut at a character boundary.
/// The notifications sent to this account, with repeats collapsed and each
/// sender bounded. A sender can encrypt the same notification again, which
/// gives it another hash: a notification about the same comment, or the
/// same share of a workspace, from the same sender is shown once, as its
/// newest copy, and read if any copy was. Each sender in each workspace
/// shows at most its [`MAX_PER_SENDER`] newest notifications.
fn collapse_received(items: Vec<NotificationItem>) -> Vec<NotificationItem> {
    let mut newest: BTreeMap<_, NotificationItem> = BTreeMap::new();
    for item in items {
        let key = (
            item.account,
            item.workspace,
            item.kind,
            item.resource,
            item.comment,
        );
        match newest.get_mut(&key) {
            Some(kept) => {
                let read = kept.read || item.read;
                if (item.at, &item.id) > (kept.at, &kept.id) {
                    *kept = item;
                }
                kept.read = read;
            }
            None => {
                newest.insert(key, item);
            }
        }
    }
    let mut by_sender: BTreeMap<_, Vec<NotificationItem>> = BTreeMap::new();
    for item in newest.into_values() {
        by_sender
            .entry((item.account, item.workspace))
            .or_default()
            .push(item);
    }
    by_sender
        .into_values()
        .flat_map(|mut items| {
            items.sort_by(|a, b| b.at.cmp(&a.at).then(a.id.cmp(&b.id)));
            items.truncate(MAX_PER_SENDER);
            items
        })
        .collect()
}

/// The excerpt a notification carries, as every client cuts it.
fn excerpt(text: &str) -> Vec<u8> {
    notification_excerpt(text.as_bytes())
}

/// The addresses a comment mentions: `@` followed by an email address.
pub fn mentioned_addresses(text: &str) -> Vec<String> {
    text.split_whitespace()
        .filter_map(|word| word.strip_prefix('@'))
        .map(|word| {
            word.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '"', '\''])
                .to_ascii_lowercase()
        })
        .filter(|address| address.contains('@'))
        .collect()
}

impl Engine {
    /// Sends a notification to a member of a workspace.
    pub fn send_notification(
        &mut self,
        recipient: Id,
        body: &NotificationBody,
        created: Timestamp,
    ) -> Result<(), Error> {
        let workspace = body.workspace;
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let is_v2 = view.is_v2();
        let key = view
            .directory()
            .accounts
            .get(&recipient)
            .and_then(|log| log.usable_encryption_key())
            .cloned()
            .ok_or(Error::Refused("unknown recipient"))?;
        let object = if is_v2 {
            let (keys, signer) = self.content_signer_v2(workspace)?;
            let notification = refmd_protocol::federation::seal_notification_v2(
                refmd_protocol::federation::NotificationContextV2 {
                    workspace,
                    recipient_account: recipient,
                    encryption_generation: key.generation,
                    signer,
                },
                body,
                &key.key,
                &keys.signing,
            )?;
            AnyObject::NotificationV2(notification).to_object()
        } else {
            let (keys, signer) = self.content_signer_pub(workspace)?;
            let notification = seal_notification(
                NotificationContext {
                    workspace,
                    recipient_account: recipient,
                    encryption_generation: key.generation,
                    signer,
                },
                body,
                &key.key,
                &keys.signing,
            )?;
            AnyObject::Notification(notification).to_object()
        };
        outbox::queue(
            self.store().connection(),
            Scope::Workspace(workspace),
            &Submission {
                objects: vec![object],
            },
            created,
        )?;
        Ok(())
    }

    /// Notifies the members a comment mentions, and the others who wrote in
    /// its thread.
    pub(crate) fn notify_comment(
        &mut self,
        workspace: Id,
        resource: Id,
        thread: Id,
        comment: Id,
        text: &str,
        created: Timestamp,
    ) -> Result<(), Error> {
        let Some(own) = self.account()? else {
            return Ok(());
        };
        let members: Vec<Id> = self
            .workspace(&workspace)
            .map(|view| view.current_state().members.keys().copied().collect())
            .unwrap_or_default();
        let addresses = mentioned_addresses(text);
        let mut notified = BTreeSet::from([own]);
        for member in &members {
            let Some(email) = self.member_email(*member) else {
                continue;
            };
            if addresses.contains(&email.to_ascii_lowercase()) && notified.insert(*member) {
                self.send_notification(
                    *member,
                    &NotificationBody {
                        kind: NotificationType::Mention,
                        workspace,
                        resource,
                        comment: Some(comment),
                        excerpt: excerpt(text),
                        created,
                    },
                    created,
                )?;
            }
        }
        let participants: Vec<Id> = self
            .comments(workspace, resource)?
            .into_iter()
            .find(|candidate| candidate.thread == thread)
            .map(|candidate| {
                candidate
                    .comments
                    .iter()
                    .filter_map(|entry| entry.author)
                    .collect()
            })
            .unwrap_or_default();
        for participant in participants {
            if members.contains(&participant) && notified.insert(participant) {
                self.send_notification(
                    participant,
                    &NotificationBody {
                        kind: NotificationType::Reply,
                        workspace,
                        resource,
                        comment: Some(comment),
                        excerpt: excerpt(text),
                        created,
                    },
                    created,
                )?;
            }
        }
        Ok(())
    }

    /// The notifications of this account, newest first: those sent to it,
    /// and the security events of the logs this device verified since it
    /// joined the account.
    pub fn notifications(&self) -> Result<Vec<NotificationItem>, Error> {
        let Some(account) = self.account()? else {
            return Ok(Vec::new());
        };
        let read = self.read_notifications()?;
        let mut items = Vec::new();

        // Sent to this account, which only full devices can open.
        let connection = self.store().connection();
        let account_key = match (
            secrets::get_u32(connection, name::ENCRYPTION_GENERATION)?,
            secrets::get(connection, name::ENCRYPTION_SEED)?,
        ) {
            (Some(generation), Some(seed)) => Some((
                generation,
                kem::DecapsulationKey::from_seed(KemSuite::MlKem1024HkdfSha384Aes256Gcm, &seed)?,
            )),
            _ => None,
        };
        if let Some((generation, key)) = &account_key {
            self.open_new_notifications(account, *generation, key)?;
        }
        self.prune_opened_notifications()?;
        let mut statement = connection
            .prepare("SELECT hash, workspace, body, sender, stored_at FROM opened_notifications")?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, Vec<u8>>(1)?,
                row.get::<_, Vec<u8>>(2)?,
                row.get::<_, Option<Vec<u8>>>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?;
        let mut created_floor = BTreeMap::new();
        for row in rows {
            let (hash, workspace, body, sender, stored) = row?;
            let (Ok(workspace), Ok(body)) = (
                <[u8; 16]>::try_from(workspace.as_slice()).map(Id),
                decode::<NotificationBody>(&body),
            ) else {
                continue;
            };
            let id = format!(
                "n.{}",
                hash.iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>()
            );
            items.push(NotificationItem {
                read: read.contains(&id),
                id,
                kind: match body.kind {
                    NotificationType::Mention => NotificationKind::Mention,
                    NotificationType::Reply => NotificationKind::Reply,
                    NotificationType::Share => NotificationKind::Share,
                },
                workspace: Some(workspace),
                resource: Some(body.resource),
                comment: body.comment,
                excerpt: String::from_utf8_lossy(&body.excerpt).into_owned(),
                account: sender
                    .and_then(|sender| <[u8; 16]>::try_from(sender.as_slice()).ok())
                    .map(Id),
                // A sender may date a notification back, to bury it among
                // old ones: it is shown no earlier than the workspace's
                // creation and the server's retention before it was stored.
                at: body
                    .created
                    .max(
                        *created_floor
                            .entry(workspace)
                            .or_insert_with(|| self.workspace_created(workspace)),
                    )
                    .max((stored as u64).saturating_sub(NOTIFICATION_RETENTION)),
            });
        }
        drop(statement);
        let mut items = collapse_received(items);

        // Security events, from when this device joined the account.
        let keys = self.device_keys_only()?;
        let own_records = self.account_records(account)?;
        let joined = own_records
            .iter()
            .find_map(|record| match &record.tbs.body {
                AccountRecordBody::DeviceCertificate(certificate)
                    if certificate.device == keys.device =>
                {
                    Some(record.tbs.created)
                }
                _ => None,
            })
            .unwrap_or(0);
        let mut accounts: BTreeSet<Id> = BTreeSet::from([account]);
        for workspace in self.workspace_ids() {
            if let Some(view) = self.workspace(&workspace) {
                accounts.extend(view.current_state().members.keys().copied());
            }
        }
        for subject in accounts {
            let records = if subject == account {
                own_records.clone()
            } else {
                self.account_records(subject)?
            };
            for record in records {
                let content = &record.tbs;
                if content.created <= joined {
                    continue;
                }
                let kind = match &content.body {
                    AccountRecordBody::DeviceCertificate(certificate)
                        if subject == account && certificate.device != keys.device =>
                    {
                        // Devices certified again after a key replacement are
                        // not new.
                        let known = self.account_log(&account).is_some_and(|log| {
                            log.device(&certificate.device)
                                .is_some_and(|device| device.certified_at < content.sequence)
                        });
                        if known {
                            continue;
                        }
                        NotificationKind::DeviceAdded
                    }
                    AccountRecordBody::DeviceRevocation(_) if subject == account => {
                        NotificationKind::DeviceRemoved
                    }
                    AccountRecordBody::Authority(authority) if authority.generation > 0 => {
                        NotificationKind::KeysReplaced
                    }
                    _ => continue,
                };
                let id = format!(
                    "s.{}.{}",
                    subject
                        .0
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<String>(),
                    content.sequence
                );
                items.push(NotificationItem {
                    read: read.contains(&id),
                    id,
                    kind,
                    workspace: None,
                    resource: None,
                    comment: None,
                    excerpt: String::new(),
                    account: Some(subject),
                    at: content.created,
                });
            }
        }
        // Workspaces this device lost.
        for removed in self.removed_workspaces()? {
            let id = format!(
                "r.{}.{}",
                removed
                    .workspace
                    .0
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>(),
                removed.at
            );
            items.push(NotificationItem {
                read: read.contains(&id),
                id,
                kind: if removed.deleted {
                    NotificationKind::WorkspaceDeleted
                } else {
                    NotificationKind::RemovedFromWorkspace
                },
                workspace: Some(removed.workspace),
                resource: None,
                comment: None,
                excerpt: removed.name.unwrap_or_default(),
                account: None,
                at: removed.at,
            });
        }
        items.sort_by(|a, b| b.at.cmp(&a.at).then(a.id.cmp(&b.id)));
        // Read marks are kept only for notifications still listed.
        let listed: BTreeSet<&str> = items.iter().map(|item| item.id.as_str()).collect();
        if read.iter().any(|id| !listed.contains(id.as_str())) {
            let kept: Vec<&str> = read
                .iter()
                .map(String::as_str)
                .filter(|id| listed.contains(id))
                .collect();
            self.set_device_setting(READ, Some(kept.join("\n").as_bytes()))?;
        }
        Ok(items)
    }

    /// When the server stored a workspace's first object, its creation
    /// entry, less the clock difference allowed between devices; 0 if the
    /// device holds none.
    fn workspace_created(&self, workspace: Id) -> u64 {
        self.store()
            .connection()
            .query_row(
                "SELECT stored_at FROM objects WHERE scope_kind = 1 AND scope_id = ?1
                 ORDER BY position LIMIT 1",
                [workspace.0.to_vec()],
                |row| row.get::<_, i64>(0),
            )
            .map_or(0, |stored| (stored as u64).saturating_sub(CLOCK_SKEW))
    }

    /// Keeps the newest [`MAX_KEPT_PER_WORKSPACE`] opened notifications of
    /// each workspace, by when the server stored them, and deletes the
    /// older ones with their objects, so that they are not opened again.
    fn prune_opened_notifications(&self) -> Result<(), Error> {
        let connection = self.store().connection();
        let mut statement = connection.prepare(
            "SELECT workspace FROM opened_notifications GROUP BY workspace HAVING count(*) > ?1",
        )?;
        let full: Vec<Vec<u8>> = statement
            .query_map([MAX_KEPT_PER_WORKSPACE as i64], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        drop(statement);
        let mut cutoffs = Vec::new();
        for workspace in full {
            let cutoff: i64 = connection.query_row(
                "SELECT stored_at FROM opened_notifications WHERE workspace = ?1
                 ORDER BY stored_at DESC LIMIT 1 OFFSET ?2",
                params![workspace, MAX_KEPT_PER_WORKSPACE as i64 - 1],
                |row| row.get(0),
            )?;
            cutoffs.push((workspace, cutoff));
        }
        for (workspace, cutoff) in cutoffs {
            connection.execute(
                "DELETE FROM opened_notifications WHERE workspace = ?1 AND stored_at < ?2",
                params![workspace, cutoff],
            )?;
            connection.execute(
                "DELETE FROM objects WHERE scope_kind = 1 AND scope_id = ?1
                 AND object_type IN (?2, ?3) AND stored_at < ?4",
                params![
                    workspace,
                    refmd_protocol::sync::ObjectType::Notification.value() as i64,
                    refmd_protocol::sync::ObjectType::NotificationV2.value() as i64,
                    cutoff,
                ],
            )?;
        }
        Ok(())
    }

    fn pending_shares(&self) -> Result<BTreeSet<(Id, Id)>, Error> {
        Ok(self
            .device_setting(SHARES)?
            .map(|bytes| {
                bytes
                    .as_chunks::<32>()
                    .0
                    .iter()
                    .map(|chunk| {
                        let mut workspace = [0; 16];
                        let mut account = [0; 16];
                        workspace.copy_from_slice(&chunk[..16]);
                        account.copy_from_slice(&chunk[16..]);
                        (Id(workspace), Id(account))
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    fn save_shares(&self, shares: &BTreeSet<(Id, Id)>) -> Result<(), Error> {
        let bytes: Vec<u8> = shares
            .iter()
            .flat_map(|(workspace, account)| workspace.0.into_iter().chain(account.0))
            .collect();
        self.set_device_setting(SHARES, Some(&bytes))
    }

    pub(crate) fn remember_share(&self, workspace: Id, account: Id) -> Result<(), Error> {
        let mut shares = self.pending_shares()?;
        shares.insert((workspace, account));
        self.save_shares(&shares)
    }

    /// Tells the members this device added to a workspace, once their
    /// addition is stored. Returns whether it queued a notification.
    pub fn send_share_notifications(
        &mut self,
        workspace: Id,
        created: Timestamp,
    ) -> Result<bool, Error> {
        let mut shares = self.pending_shares()?;
        let due: Vec<Id> = shares
            .iter()
            .filter(|(in_workspace, _)| *in_workspace == workspace)
            .map(|(_, account)| *account)
            .filter(|account| {
                self.workspace(&workspace)
                    .is_some_and(|view| view.current_state().members.contains_key(account))
            })
            .collect();
        if due.is_empty() {
            return Ok(false);
        }
        let name = self.workspace_name(workspace).unwrap_or_default();
        for account in &due {
            self.send_notification(
                *account,
                &NotificationBody {
                    kind: NotificationType::Share,
                    workspace,
                    resource: workspace,
                    comment: None,
                    excerpt: excerpt(&name),
                    created,
                },
                created,
            )?;
            shares.remove(&(workspace, *account));
        }
        self.save_shares(&shares)?;
        Ok(true)
    }

    /// Opens and checks the notifications sent to this account that this
    /// device has not opened yet, and keeps those that pass: each once, by
    /// its hash (L9). A notification passes if its signer was valid, its
    /// body fits what its signer may send, and the sender did not claim to
    /// create it more than five minutes after the server stored it.
    fn open_new_notifications(
        &self,
        account: Id,
        generation: u32,
        key: &kem::DecapsulationKey,
    ) -> Result<(), Error> {
        let connection = self.store().connection();
        let mut statement = connection.prepare(
            "SELECT o.scope_id, o.stored_at, o.object FROM objects o
             WHERE o.scope_kind = 1 AND o.object_type IN (?1, ?2) AND o.status = ?3",
        )?;
        let rows = statement.query_map(
            params![
                refmd_protocol::sync::ObjectType::Notification.value() as i64,
                refmd_protocol::sync::ObjectType::NotificationV2.value() as i64,
                crate::engine::Status::Accepted as i64,
            ],
            |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            },
        )?;
        let mut opened: Vec<(Hash, Id, NotificationBody, Option<Id>, i64)> = Vec::new();
        let mut seen: BTreeSet<Hash> = BTreeSet::new();
        // Notifications whose comment has not arrived stay unopened and are
        // checked again later; each sender has at most MAX_PER_SENDER of them
        // looked up per pass.
        let mut waiting: BTreeMap<(Id, Hash), usize> = BTreeMap::new();
        for row in rows {
            let (scope, stored, bytes) = row?;
            let Ok(workspace) = <[u8; 16]>::try_from(scope.as_slice()).map(Id) else {
                continue;
            };
            let Ok(parsed) = decode::<Object>(&bytes).and_then(|object| object.parse()) else {
                continue;
            };
            match parsed {
                AnyObject::Notification(notification) => {
                    let context = &notification.tbs.context;
                    if context.recipient_account != account
                        || context.encryption_generation != generation
                        || context.workspace != workspace
                    {
                        continue;
                    }
                    let hash = notification_hash(&notification);
                    if !seen.insert(hash) || notification_known(connection, &hash)? {
                        continue;
                    }
                    let Some(legacy) = self
                        .workspace(&workspace)
                        .and_then(|view| view.frozen_legacy_v1())
                    else {
                        continue;
                    };
                    let checking = Context::new(legacy.log(), legacy.directory());
                    let Ok(signer) = checking.signer(&context.signer) else {
                        continue;
                    };
                    let sender = match signer.principal {
                        Principal::Account(account) => Some(account),
                        Principal::Guest { .. } => None,
                    };
                    let Ok(body) = open_notification(&notification, signer.signing_key, key) else {
                        continue;
                    };
                    let comment = match (body.kind, body.comment) {
                        (NotificationType::Mention | NotificationType::Reply, Some(comment)) => {
                            let count = waiting
                                .entry((workspace, context.signer.certificate))
                                .or_default();
                            if *count >= MAX_PER_SENDER {
                                continue;
                            }
                            let post =
                                self.comment_post(&checking, workspace, body.resource, comment)?;
                            if post.is_none() {
                                *count += 1;
                            }
                            post
                        }
                        _ => None,
                    };
                    let opened_comment = comment
                        .as_ref()
                        .map(|(event, body)| OpenedComment { event, body });
                    if checking
                        .accept_notification_body(
                            &notification,
                            &body,
                            legacy.resource_keys(&body.resource),
                            opened_comment,
                        )
                        .is_err()
                    {
                        continue;
                    }
                    if body.created > (stored as u64).saturating_add(CLOCK_SKEW) {
                        continue;
                    }
                    opened.push((hash, workspace, body, sender, stored));
                }
                AnyObject::NotificationV2(notification) => {
                    let context = &notification.tbs.context;
                    if context.recipient_account != account
                        || context.encryption_generation != generation
                        || context.workspace != workspace
                    {
                        continue;
                    }
                    let hash = notification_hash_v2(&notification);
                    if !seen.insert(hash) || notification_known(connection, &hash)? {
                        continue;
                    }
                    let Some(view) = self.workspace(&workspace) else {
                        continue;
                    };
                    let Some((signing_key, sender)) = view.signer_principal_v2(&context.signer)
                    else {
                        continue;
                    };
                    let Ok(body) = open_notification_v2(&notification, &signing_key, key) else {
                        continue;
                    };
                    if body.workspace != workspace
                        || body.created > (stored as u64).saturating_add(CLOCK_SKEW)
                    {
                        continue;
                    }
                    if !self.verify_notification_body_v2(
                        view,
                        &notification,
                        &body,
                        sender,
                        &mut waiting,
                    )? {
                        continue;
                    }
                    opened.push((hash, workspace, body, sender, stored));
                }
                _ => {}
            }
        }
        drop(statement);
        for (hash, workspace, body, sender, stored) in opened {
            connection.execute(
                "INSERT OR IGNORE INTO opened_notifications (hash, workspace, body, sender, stored_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    hash.0.to_vec(),
                    workspace.0.to_vec(),
                    encode(&body),
                    sender.map(|sender| sender.0.to_vec()),
                    stored
                ],
            )?;
        }
        Ok(())
    }

    /// The `post` event of `comment` in `resource`, opened, if this device has
    /// accepted it (key hierarchy, section 6.7).
    fn comment_post(
        &self,
        checking: &Context<'_, Verified>,
        workspace: Id,
        resource: Id,
        comment: Id,
    ) -> Result<Option<(CommentEvent, CommentBody)>, Error> {
        let connection = self.store().connection();
        let mut statement = connection.prepare(
            "SELECT object FROM objects WHERE scope_kind = 1 AND scope_id = ?1
             AND resource = ?2 AND object_type = ?3 AND status = ?4 ORDER BY position",
        )?;
        let rows = statement.query_map(
            params![
                workspace.0.to_vec(),
                resource.0.to_vec(),
                refmd_protocol::sync::ObjectType::CommentEvent.value() as i64,
                crate::engine::Status::Accepted as i64,
            ],
            |row| row.get::<_, Vec<u8>>(0),
        )?;
        for row in rows {
            let Ok(AnyObject::CommentEvent(event)) =
                decode::<Object>(&row?).and_then(|object| object.parse())
            else {
                continue;
            };
            if event.tbs.comment != comment || event.tbs.kind != CommentEventType::Post {
                continue;
            }
            let header = &event.tbs.header;
            let Some(key) =
                crate::document::resource_key(connection, workspace, resource, header.key_version)?
            else {
                continue;
            };
            let Ok(signer) = checking.signer(&header.signer) else {
                continue;
            };
            if let Ok(Some(body)) = open_comment_event(&event, signer.signing_key, &key) {
                return Ok(Some((event, body)));
            }
        }
        Ok(None)
    }

    fn verify_notification_body_v2(
        &self,
        view: &FederatedWorkspaceView,
        notification: &NotificationV2,
        body: &NotificationBody,
        sender: Option<Id>,
        waiting: &mut BTreeMap<(Id, Hash), usize>,
    ) -> Result<bool, Error> {
        use refmd_protocol::authorization::Permission;
        let context = &notification.tbs.context;
        let workspace = context.workspace;
        let sender_cert_kind = sender.and_then(|acct| {
            view.directory()
                .accounts
                .get(&acct)?
                .certificate_at(&context.signer.certificate, context.signer.account_sequence)
                .map(|c| c.kind.clone())
        });
        match body.kind {
            NotificationType::Share => {
                if body.resource != workspace || body.comment.is_some() {
                    return Ok(false);
                }
                let (Some(acct), Some(kind)) = (sender, sender_cert_kind) else {
                    return Ok(false);
                };
                let perms = view.current_state().effective_permissions(&acct, &kind);
                Ok(perms.is_some_and(|p| p.contains(Permission::ManageMembers)))
            }
            NotificationType::Mention | NotificationType::Reply => {
                let Some(comment) = body.comment else {
                    return Ok(false);
                };
                let (Some(acct), Some(kind)) = (sender, sender_cert_kind) else {
                    return Ok(false);
                };
                let perms = view.current_state().effective_permissions_for(
                    &acct,
                    &kind,
                    Some(body.resource),
                );
                if !perms.is_some_and(|p| p.contains(Permission::Comment)) {
                    return Ok(false);
                }
                let count = waiting
                    .entry((workspace, context.signer.certificate))
                    .or_default();
                if *count >= MAX_PER_SENDER {
                    return Ok(false);
                }
                let post = self.comment_post_v2(view, workspace, body.resource, comment)?;
                let Some((event_author, comment_body)) = post else {
                    *count += 1;
                    return Ok(false);
                };
                if event_author != sender {
                    return Ok(false);
                }
                Ok(body.excerpt == notification_excerpt(&comment_body.text))
            }
        }
    }

    fn comment_post_v2(
        &self,
        view: &FederatedWorkspaceView,
        workspace: Id,
        resource: Id,
        comment: Id,
    ) -> Result<Option<(Option<Id>, CommentBody)>, Error> {
        let connection = self.store().connection();
        let mut statement = connection.prepare(
            "SELECT object FROM objects WHERE scope_kind = 1 AND scope_id = ?1
             AND resource = ?2 AND object_type = ?3 AND status = ?4 ORDER BY position",
        )?;
        let rows = statement.query_map(
            params![
                workspace.0.to_vec(),
                resource.0.to_vec(),
                refmd_protocol::sync::ObjectType::CommentEventV2.value() as i64,
                crate::engine::Status::Accepted as i64,
            ],
            |row| row.get::<_, Vec<u8>>(0),
        )?;
        for row in rows {
            let Ok(AnyObject::CommentEventV2(event)) =
                decode::<Object>(&row?).and_then(|object| object.parse())
            else {
                continue;
            };
            if event.tbs.comment != comment || event.tbs.kind != CommentEventType::Post {
                continue;
            }
            let header = &event.tbs.header;
            let Some(key) =
                load_resource_key_v2_in(connection, workspace, resource, header.resource_key_id)?
            else {
                continue;
            };
            let Some((signing_key, author)) = view.signer_principal_v2(&header.signer) else {
                continue;
            };
            if let Ok(Some(body)) = open_comment_event_v2(&event, &signing_key, &key) {
                return Ok(Some((author, body)));
            }
        }
        Ok(None)
    }

    fn read_notifications(&self) -> Result<BTreeSet<String>, Error> {
        Ok(self
            .device_setting(READ)?
            .map(|bytes| {
                String::from_utf8_lossy(&bytes)
                    .lines()
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Marks notifications as read on this device.
    pub fn mark_notifications_read(&self, ids: &[String]) -> Result<(), Error> {
        let mut read = self.read_notifications()?;
        read.extend(ids.iter().cloned());
        let text = read.into_iter().collect::<Vec<_>>().join("\n");
        self.set_device_setting(READ, Some(text.as_bytes()))
    }
}

fn notification_known(connection: &rusqlite::Connection, hash: &Hash) -> Result<bool, Error> {
    Ok(connection
        .query_row(
            "SELECT 1 FROM opened_notifications WHERE hash = ?1",
            [hash.0.to_vec()],
            |_| Ok(true),
        )
        .optional()?
        .unwrap_or(false))
}

#[cfg(test)]
#[path = "notifications_tests.rs"]
mod tests;
