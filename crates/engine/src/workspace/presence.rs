//! Presence: the cursors and selections of the people who have a document
//! open, encrypted with the presence key of the document and relayed by the
//! server without being stored (sync, section 10; wire format, section 8.5).
//!
//! A position travels as a stable position in the collaborative document, so
//! it lands on the same text for the receiver even when the two copies have
//! not merged the same edits yet. Presence messages are not signed: the
//! sender they name is not authenticated (threat model, N14).

use refmd_protocol::acceptance::accept_presence;
use refmd_protocol::content::{PresenceMessage, open_presence};
use refmd_protocol::federation::{
    PresenceContextV2, PresenceMessageV2, open_presence_v2, seal_presence_v2,
};
use refmd_protocol::wire::label::aead;
use refmd_protocol::wire::{Decode, Encode, Hash, Id, Reader, Writer, decode, encode};

use crate::{Engine, Error, counters, document};

/// `PresenceState`: what a presence message carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresenceState {
    /// When the sender sent it, in milliseconds since the Unix epoch.
    pub sent: u64,
    /// The stable position where the selection starts, which is the caret
    /// when nothing is selected.
    pub anchor: Vec<u8>,
    /// The stable position of the caret.
    pub head: Vec<u8>,
    /// The name the sender calls itself, which nothing verifies: a member's
    /// published name or a guest's display name; empty if it has none.
    pub name: Vec<u8>,
}

/// The longest name a presence state carries, in bytes.
pub(crate) const PRESENCE_NAME: u64 = 128;

/// A name for a presence state, cut to 128 bytes at a character boundary.
pub(crate) fn presence_name(name: Option<String>) -> Vec<u8> {
    let name = name.unwrap_or_default();
    let mut end = name.len().min(PRESENCE_NAME as usize);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    name.as_bytes()[..end].to_vec()
}

/// The name a presence state carries, if any.
pub(crate) fn stated_name(state: &PresenceState) -> Option<String> {
    String::from_utf8(state.name.clone())
        .ok()
        .filter(|name| !name.trim().is_empty())
}

impl Encode for PresenceState {
    fn encode(&self, writer: &mut Writer) {
        writer.u64(self.sent);
        writer.opaque(u16::MAX.into(), &self.anchor);
        writer.opaque(u16::MAX.into(), &self.head);
        writer.opaque(PRESENCE_NAME, &self.name);
    }
}

impl Decode for PresenceState {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, refmd_protocol::wire::Error> {
        Ok(Self {
            sent: reader.u64()?,
            anchor: reader.opaque(0, u16::MAX.into())?.to_vec(),
            head: reader.opaque(0, u16::MAX.into())?.to_vec(),
            name: reader.opaque(0, PRESENCE_NAME)?.to_vec(),
        })
    }
}

/// Magic sentinel prefix inside `PresenceState::anchor` distinguishing an
/// ephemeral plugin `view.presence` frame from an editor Loro cursor.
pub const VIEW_PRESENCE_MAGIC: &[u8] = b"\x00refmd-vp1\x00";

/// Maximum serialized JSON byte size for a plugin's `view.presence` state (4 KiB).
pub const MAX_VIEW_PRESENCE_STATE_BYTES: usize = 4 * 1024;

/// Decoded ephemeral plugin `view.presence` carried inside `PresenceState`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewPresence {
    pub plugin: String,
    pub view: String,
    /// Voluntary display name only (never raw email addresses).
    pub peer_name: Option<String>,
    /// Serialized JSON state (`None` on departure).
    pub state: Option<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct EncodedViewPresence<'a> {
    plugin: &'a str,
    view: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<&'a str>,
}

#[derive(serde::Deserialize)]
struct DecodedViewPresence {
    plugin: String,
    view: String,
    #[serde(default)]
    state: Option<String>,
}

pub(crate) fn encode_view_presence_anchor(
    plugin: &str,
    view: &str,
    state: Option<&str>,
) -> Result<Vec<u8>, Error> {
    if plugin.is_empty() || plugin.len() > 128 || view.is_empty() || view.len() > 128 {
        return Err(Error::Refused("invalid view presence target"));
    }
    if let Some(raw) = state {
        if raw.len() > MAX_VIEW_PRESENCE_STATE_BYTES {
            return Err(Error::Refused("too_large"));
        }
        serde_json::from_str::<serde_json::Value>(raw)
            .map_err(|_| Error::Refused("invalid view presence state"))?;
    }
    let json_bytes = serde_json::to_vec(&EncodedViewPresence {
        plugin,
        view,
        state,
    })
    .map_err(|_| Error::Refused("invalid view presence state"))?;
    let mut out = Vec::with_capacity(VIEW_PRESENCE_MAGIC.len() + json_bytes.len());
    out.extend_from_slice(VIEW_PRESENCE_MAGIC);
    out.extend_from_slice(&json_bytes);
    Ok(out)
}

pub(crate) fn decode_view_presence_anchor(
    anchor: &[u8],
) -> Result<Option<(String, String, Option<String>)>, Error> {
    let Some(rest) = anchor.strip_prefix(VIEW_PRESENCE_MAGIC) else {
        return Ok(None);
    };
    let parsed: DecodedViewPresence =
        serde_json::from_slice(rest).map_err(|_| Error::Refused("presence"))?;
    if parsed.plugin.is_empty()
        || parsed.plugin.len() > 128
        || parsed.view.is_empty()
        || parsed.view.len() > 128
    {
        return Err(Error::Refused("presence"));
    }
    if let Some(raw) = &parsed.state {
        if raw.len() > MAX_VIEW_PRESENCE_STATE_BYTES {
            return Err(Error::Refused("presence"));
        }
        serde_json::from_str::<serde_json::Value>(raw).map_err(|_| Error::Refused("presence"))?;
    }
    Ok(Some((parsed.plugin, parsed.view, parsed.state)))
}

/// Another device's cursor and selection in a document (or ephemeral plugin
/// `view.presence`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Peer {
    /// The device certificate hash the message names.
    pub device: Hash,
    /// The member the device belongs to, if it is a member's device.
    pub account: Option<Id>,
    /// Who sent it, for the client to name in its language.
    pub sender: Sender,
    /// Character offsets in the document's text, now.
    pub anchor: usize,
    pub head: usize,
    pub sent: u64,
    /// Present when this frame carries ephemeral plugin `view.presence` rather
    /// than an editor text cursor.
    pub view_presence: Option<ViewPresence>,
}

/// Who sent a presence message. The clients name the person in the
/// interface's language from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sender {
    /// Another device of this device's own account.
    OwnDevice,
    /// A device of another member, with the email address this device knows
    /// for the member, if any.
    /// `email` is how the member is named: the name it published, or its
    /// address.
    Member { account: Id, email: Option<String> },
    /// A device of a member, as a guest sees it: with the name the member
    /// calls itself in its presence messages.
    StatedMember { account: Id, name: String },
    /// A guest's device, with the display name the guest published, if any.
    Guest { name: Option<String> },
}

/// Per-session presence counter state (kept as a lightweight handle for callers
/// of [`Engine::seal_presence`]).
#[derive(Default)]
pub struct Generations {}

impl Engine {
    /// Seals this device's selection in a document, given as character
    /// offsets of its text, into an encoded `PresenceMessage`.
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn seal_presence(
        &self,
        workspace: Id,
        resource: Id,
        anchor: usize,
        head: usize,
        sent: u64,
        generations: &mut Generations,
    ) -> Result<Vec<u8>, Error> {
        self.seal_presence_with_name(workspace, resource, (anchor, head), sent, None, generations)
    }

    /// Seals this device's selection in a document like [`Engine::seal_presence`],
    /// optionally overriding the display name shown on other devices' cursors
    /// without changing the account's own display name.
    pub fn seal_presence_with_name(
        &self,
        workspace: Id,
        resource: Id,
        selection: (usize, usize),
        sent: u64,
        display_name: Option<&str>,
        generations: &mut Generations,
    ) -> Result<Vec<u8>, Error> {
        let (anchor, head) = selection;
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        if !view.is_v2() {
            return Err(Error::Refused("workspace migration required"));
        }
        let _ = generations;
        let (_, certificate, _, _) = self.identity()?;
        let name = match display_name.map(str::trim).filter(|n| !n.is_empty()) {
            Some(override_name) => presence_name(Some(override_name.to_owned())),
            None => presence_name(self.own_display_name()?),
        };
        let connection = self.store().connection();
        let rk_id = view
            .active_resource_key_ids(&resource)
            .into_iter()
            .next()
            .ok_or(Error::Refused("no key for the document"))?;
        let rk = self
            .load_resource_key(workspace, resource, rk_id)?
            .ok_or(Error::Refused("no key for the document"))?;
        let (anchor_cursor, head_cursor) =
            self.with_hot_document(workspace, resource, &certificate, |text| {
                Ok((
                    text.cursor_at(anchor).unwrap_or_default(),
                    text.cursor_at(head).unwrap_or_default(),
                ))
            })?;
        let state = PresenceState {
            sent,
            anchor: anchor_cursor,
            head: head_cursor,
            name,
        };
        const PRESENCE_COUNTER_BATCH: u32 = 64;
        const PRESENCE_LEASE_CAP: usize = 256;
        let mut base = b"presence-v2:".to_vec();
        base.extend_from_slice(&workspace.0);
        base.extend_from_slice(&resource.0);
        base.extend_from_slice(&rk_id.0);
        let generation = if connection.is_autocommit() {
            let mut leases = self.presence_leases.borrow_mut();
            if let Some((generation, remaining)) = leases.get_mut(&base)
                && *remaining > 0
            {
                *remaining -= 1;
                *generation
            } else {
                let generation = counters::reserve(
                    connection,
                    &base,
                    aead::PRESENCE_V2.as_str(),
                    PRESENCE_COUNTER_BATCH,
                )?;
                if leases.len() >= PRESENCE_LEASE_CAP && !leases.contains_key(&base) {
                    leases.clear();
                }
                leases.insert(base.clone(), (generation, PRESENCE_COUNTER_BATCH - 1));
                generation
            }
        } else {
            counters::reserve(connection, &base, aead::PRESENCE_V2.as_str(), 1)?
        };
        let msg = seal_presence_v2(
            PresenceContextV2 {
                workspace,
                resource,
                resource_key_id: rk_id,
            },
            &encode(&state),
            &rk,
            &certificate,
            generation,
        )?;
        Ok(encode(&msg))
    }

    /// Seals an ephemeral plugin `view.presence` state (`<= 4 KiB` JSON, or
    /// `None` on departure) using the document's `PresenceV2` AEAD key so the
    /// server relays it without storing or inspecting plaintext.
    #[allow(clippy::too_many_arguments)]
    pub fn seal_view_presence(
        &self,
        workspace: Id,
        resource: Id,
        plugin: &str,
        view_id: &str,
        state_json: Option<&str>,
        sent: u64,
        generations: &mut Generations,
    ) -> Result<Vec<u8>, Error> {
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        if !view.is_v2() {
            return Err(Error::Refused("workspace migration required"));
        }
        let _ = generations;
        let (_, certificate, _, _) = self.identity()?;
        let name = presence_name(self.own_display_name()?);
        let connection = self.store().connection();
        let rk_id = view
            .active_resource_key_ids(&resource)
            .into_iter()
            .next()
            .ok_or(Error::Refused("no key for the document"))?;
        let rk = self
            .load_resource_key(workspace, resource, rk_id)?
            .ok_or(Error::Refused("no key for the document"))?;
        let anchor = encode_view_presence_anchor(plugin, view_id, state_json)?;
        let state = PresenceState {
            sent,
            anchor,
            head: Vec::new(),
            name,
        };
        const PRESENCE_COUNTER_BATCH: u32 = 64;
        const PRESENCE_LEASE_CAP: usize = 256;
        let mut base = b"presence-v2:".to_vec();
        base.extend_from_slice(&workspace.0);
        base.extend_from_slice(&resource.0);
        base.extend_from_slice(&rk_id.0);
        let generation = if connection.is_autocommit() {
            let mut leases = self.presence_leases.borrow_mut();
            if let Some((generation, remaining)) = leases.get_mut(&base)
                && *remaining > 0
            {
                *remaining -= 1;
                *generation
            } else {
                let generation = counters::reserve(
                    connection,
                    &base,
                    aead::PRESENCE_V2.as_str(),
                    PRESENCE_COUNTER_BATCH,
                )?;
                if leases.len() >= PRESENCE_LEASE_CAP && !leases.contains_key(&base) {
                    leases.clear();
                }
                leases.insert(base.clone(), (generation, PRESENCE_COUNTER_BATCH - 1));
                generation
            }
        } else {
            counters::reserve(connection, &base, aead::PRESENCE_V2.as_str(), 1)?
        };
        let msg = seal_presence_v2(
            PresenceContextV2 {
                workspace,
                resource,
                resource_key_id: rk_id,
            },
            &encode(&state),
            &rk,
            &certificate,
            generation,
        )?;
        Ok(encode(&msg))
    }

    /// Opens an encoded presence message from another device about a document.
    pub fn open_presence(&self, workspace: Id, resource: Id, bytes: &[u8]) -> Result<Peer, Error> {
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let (_, own, _, _) = self.identity()?;
        let (device, state, anchor, head, raw_vp) = if view.is_v2() {
            let msg: PresenceMessageV2 = decode(bytes).map_err(|_| Error::Refused("presence"))?;
            if msg.context.workspace != workspace
                || msg.context.resource != resource
                || !view
                    .active_resource_key_ids(&resource)
                    .contains(&msg.context.resource_key_id)
            {
                return Err(Error::Refused("presence"));
            }
            let rk = self
                .load_resource_key(workspace, resource, msg.context.resource_key_id)?
                .ok_or(Error::Refused("presence"))?;
            let plaintext = open_presence_v2(&msg, &rk)?;
            let device = msg.ciphertext.sender_certificate;
            if device == own {
                return Err(Error::Refused("own presence"));
            }
            let state: PresenceState = decode(&plaintext)?;
            if let Some(vp) = decode_view_presence_anchor(&state.anchor)? {
                (device, state, 0, 0, Some(vp))
            } else {
                let (anchor, head) = self.with_hot_document(workspace, resource, &own, |text| {
                    let length = text.body().len_unicode();
                    let anchor = text.cursor_offset(&state.anchor).unwrap_or(0).min(length);
                    let head = text
                        .cursor_offset(&state.head)
                        .unwrap_or(anchor)
                        .min(length);
                    Ok((anchor, head))
                })?;
                (device, state, anchor, head, None)
            }
        } else {
            let legacy = view.frozen_legacy_v1().ok_or(Error::Refused("presence"))?;
            let (d, s, a, h) = open_presence_message(
                self.store().connection(),
                legacy,
                workspace,
                resource,
                own,
                bytes,
            )?;
            let vp = decode_view_presence_anchor(&s.anchor)?;
            (d, s, a, h, vp)
        };
        let account = self.members(workspace)?.into_iter().find_map(|member| {
            self.account_log(&member.account)?
                .devices()
                .any(|known| known.certificate_hash == device)
                .then_some(member.account)
        });
        let own_account = self.account()?;
        let sender = match account {
            Some(account) if Some(account) == own_account => Sender::OwnDevice,
            Some(account) => Sender::Member {
                account,
                email: self.person_name(account).or_else(|| stated_name(&state)),
            },
            None => Sender::Guest {
                name: self.guest_name(workspace, &device),
            },
        };
        let safe_peer_name = match account {
            Some(acc) => self
                .member_display_name(acc)
                .filter(|n| !n.trim().is_empty())
                .or_else(|| stated_name(&state)),
            None => self
                .guest_name(workspace, &device)
                .or_else(|| stated_name(&state)),
        };
        let view_presence = raw_vp.map(|(plugin, view, vp_state)| ViewPresence {
            plugin,
            view,
            peer_name: safe_peer_name,
            state: vp_state,
        });
        Ok(Peer {
            device,
            account,
            sender,
            anchor,
            head,
            sent: state.sent,
            view_presence,
        })
    }
}

pub(crate) fn open_presence_message(
    connection: &rusqlite::Connection,
    view: &refmd_protocol::sync::WorkspaceView,
    workspace: Id,
    resource: Id,
    own_certificate: Hash,
    bytes: &[u8],
) -> Result<(Hash, PresenceState, usize, usize), Error> {
    let message: PresenceMessage = decode(bytes)?;
    if message.context.workspace != workspace || message.context.resource != resource {
        return Err(Error::Refused("presence for another document"));
    }
    let keys = view
        .resource_keys(&resource)
        .ok_or(Error::Refused("no key for the document"))?;
    accept_presence(&message, keys, view.log().current())
        .map_err(|_| Error::Refused("presence"))?;
    let key = document::resource_key(connection, workspace, resource, message.context.key_version)?
        .ok_or(Error::Refused("no key for the document"))?;
    let plaintext = open_presence(&message, &key)?;
    let state: PresenceState = decode(&plaintext)?;
    let device = message.ciphertext.sender_certificate;
    if device == own_certificate {
        return Err(Error::Refused("own presence"));
    }
    let text = document::load(connection, workspace, resource, &own_certificate)?;
    let length = text.body().len_unicode();
    let anchor = text.cursor_offset(&state.anchor).unwrap_or(0).min(length);
    let head = text
        .cursor_offset(&state.head)
        .unwrap_or(anchor)
        .min(length);
    Ok((device, state, anchor, head))
}

impl Engine {
    /// The display name the guest with `certificate` published last, in a
    /// guest profile encrypted with the metadata key of its link's shared
    /// resource (key hierarchy, section 7).
    pub fn guest_name(&self, workspace: Id, certificate: &Hash) -> Option<String> {
        use refmd_protocol::federation::open_guest_profile_v2;
        use refmd_protocol::keys::{DerivedKey, derived_key, open_guest_profile};
        use refmd_protocol::sync::{AnyObject, Object, ObjectType};
        let view = self.workspace(&workspace)?;
        let guest = view.directory().guests.get(certificate)?;
        let resource = view.current_state().links.get(&guest.tbs.link)?.resource;
        let connection = self.store().connection();
        let mut statement = connection
            .prepare_cached(
                "SELECT position, part, object FROM objects
                 WHERE scope_kind = 1 AND scope_id = ?1 AND object_type IN (?2, ?3) AND status = 1",
            )
            .ok()?;
        let rows = statement
            .query_map(
                rusqlite::params![
                    workspace.0.as_slice(),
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
            )
            .ok()?;
        let mut raw_rows: Vec<(i64, i64, Vec<u8>)> = rows.flatten().collect();
        raw_rows.sort_by_key(|a| std::cmp::Reverse((a.0, a.1)));
        for (_, _, bytes) in raw_rows {
            match decode::<Object>(&bytes).and_then(|object| object.parse()) {
                Ok(AnyObject::GuestProfile(profile)) => {
                    if profile.tbs.guest_certificate != *certificate {
                        continue;
                    }
                    let version = document::version(workspace, resource, profile.tbs.key_version);
                    let Ok(Some(key)) = document::resource_key(
                        connection,
                        workspace,
                        resource,
                        profile.tbs.key_version,
                    ) else {
                        continue;
                    };
                    let Ok(metadata) = derived_key(&key, DerivedKey::Metadata, &version) else {
                        continue;
                    };
                    if let Ok(name) = open_guest_profile(&profile, guest, resource, &metadata) {
                        return Some(name);
                    }
                }
                Ok(AnyObject::GuestProfileV2(profile)) => {
                    if profile.tbs.signer.certificate != *certificate {
                        continue;
                    }
                    let Ok(Some(key)) = crate::federation::load_resource_key_in(
                        connection,
                        workspace,
                        profile.tbs.resource,
                        profile.tbs.resource_key_id,
                    ) else {
                        continue;
                    };
                    if let Ok(name) = open_guest_profile_v2(&profile, &guest.tbs.signing_key, &key)
                    {
                        return Some(name);
                    }
                }
                _ => {}
            }
        }
        None
    }
}

/// A cursor or selection of another device arrived.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresenceEvent {
    pub workspace: Id,
    pub resource: Id,
    pub peer: Peer,
}

#[cfg(not(target_arch = "wasm32"))]
pub use crate::session::presence::PresenceHub;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::document::KIND_MARKDOWN;
    use crate::testing::{LocalServer, engine};

    #[test]
    fn members_see_each_other_s_selection_after_their_edits() {
        let mut server = LocalServer::default();
        let mut alice = engine();
        alice.create_account(1).unwrap();
        server.sync(&mut alice).unwrap();
        let mut bob = engine();
        let b = bob.create_account(1).unwrap().account;
        server.sync(&mut bob).unwrap();
        for record in bob.account_records(b).unwrap() {
            alice.add_account_record(b, &record).unwrap();
        }
        let workspace = alice.create_workspace("Team", 2).unwrap();
        server.sync(&mut alice).unwrap();
        let editor = alice
            .roles(workspace)
            .unwrap()
            .into_iter()
            .find(|(_, name, _)| name == "Editor")
            .unwrap()
            .0;
        alice
            .add_member_by_address(workspace, b, "bob@example.com", editor, 3)
            .unwrap();
        let plan = alice
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        alice
            .set_document_text(workspace, plan, "Goals: ship the client", 3)
            .unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();

        // Alice selects "ship"; Bob has meanwhile typed before it.
        let mut generations = Generations::default();
        let sealed = alice
            .seal_presence(workspace, plan, 7, 11, 42, &mut generations)
            .unwrap();
        bob.set_document_text(workspace, plan, "Q3 goals: ship the client", 4)
            .unwrap();
        let peer = bob.open_presence(workspace, plan, &sealed).unwrap();
        assert_eq!((peer.anchor, peer.head, peer.sent), (10, 14, 42));
        assert_eq!(peer.account, alice.account().unwrap());
        // Bob knows no address for Alice; the client names her.
        assert_eq!(
            peer.sender,
            Sender::Member {
                account: alice.account().unwrap().unwrap(),
                email: None
            }
        );
        // Alice knows Bob's address, which she added him with.
        let back = bob
            .seal_presence(workspace, plan, 0, 0, 44, &mut Generations::default())
            .unwrap();
        assert_eq!(
            alice.open_presence(workspace, plan, &back).unwrap().sender,
            Sender::Member {
                account: b,
                email: Some("bob@example.com".into())
            }
        );

        // A device ignores its own messages and messages about another
        // document.
        assert!(alice.open_presence(workspace, plan, &sealed).is_err());
        assert!(bob.open_presence(workspace, workspace, &sealed).is_err());
        // Later messages reuse the reserved generation.
        let again = alice
            .seal_presence(workspace, plan, 0, 0, 43, &mut generations)
            .unwrap();
        assert_eq!(bob.open_presence(workspace, plan, &again).unwrap().sent, 43);
    }

    /// A device of one's own account is told apart from other members.
    #[test]
    fn the_account_s_other_devices_are_named_as_its_own() {
        let mut server = LocalServer::default();
        let mut desktop = engine();
        let created = desktop.create_account(1).unwrap();
        server.sync(&mut desktop).unwrap();
        let workspace = desktop.create_workspace("Notes", 2).unwrap();
        server.sync(&mut desktop).unwrap();
        let plan = desktop
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        desktop
            .set_document_text(workspace, plan, "Plan", 3)
            .unwrap();
        server.sync(&mut desktop).unwrap();

        let mut laptop = engine();
        laptop.prepare_device(created.account).unwrap();
        server.sync(&mut laptop).unwrap();
        laptop
            .restore_with_recovery_key(&created.recovery_key, 4)
            .unwrap();
        server.sync(&mut laptop).unwrap();
        server.sync(&mut laptop).unwrap();
        server.sync(&mut desktop).unwrap();
        assert_eq!(laptop.document_text(workspace, plan).unwrap(), "Plan");

        let sealed = laptop
            .seal_presence(workspace, plan, 0, 4, 5, &mut Generations::default())
            .unwrap();
        let peer = desktop.open_presence(workspace, plan, &sealed).unwrap();
        assert_eq!(peer.sender, Sender::OwnDevice);
        assert_eq!(peer.account, Some(created.account));
    }

    #[test]
    fn presence_states_round_trip() {
        let state = PresenceState {
            sent: 7,
            anchor: vec![1, 2, 3],
            head: Vec::new(),
            name: Vec::new(),
        };
        assert_eq!(decode::<PresenceState>(&encode(&state)).unwrap(), state);
    }

    #[test]
    fn presence_name_truncates_utf8_at_128_byte_boundary_and_filters_blanks() {
        // Exact 128 ASCII bytes kept verbatim; 129th byte truncated.
        let exact = "a".repeat(PRESENCE_NAME as usize);
        assert_eq!(presence_name(Some(exact.clone())).len(), 128);
        let over = "a".repeat(PRESENCE_NAME as usize + 5);
        assert_eq!(presence_name(Some(over)).len(), 128);

        // Multi-byte UTF-8 ("あ" is 3 bytes): 43 * 3 = 129 -> truncated cleanly to 42 * 3 = 126 bytes.
        let jp = "あ".repeat(43);
        let cut = presence_name(Some(jp));
        assert_eq!(cut.len(), 126);
        assert!(std::str::from_utf8(&cut).is_ok());

        // Blank and invalid UTF-8 names return None from stated_name.
        assert_eq!(
            stated_name(&PresenceState {
                sent: 0,
                anchor: vec![],
                head: vec![],
                name: b"   ".to_vec(),
            }),
            None
        );
        assert_eq!(
            stated_name(&PresenceState {
                sent: 0,
                anchor: vec![],
                head: vec![],
                name: vec![0xFF, 0xFE],
            }),
            None
        );
        assert_eq!(
            stated_name(&PresenceState {
                sent: 0,
                anchor: vec![],
                head: vec![],
                name: b"Ada".to_vec(),
            })
            .as_deref(),
            Some("Ada")
        );
    }

    #[test]
    fn seal_presence_with_name_override_and_tamper_rejection() {
        let mut server = LocalServer::default();
        let (mut alice, _) = crate::testing::person(&mut server);
        let (mut bob, b) = crate::testing::person(&mut server);
        crate::testing::learn(&mut alice, &bob);
        let workspace = alice.create_workspace("Presence", 2).unwrap();
        server.sync(&mut alice).unwrap();
        let editor = crate::testing::role(&alice, workspace, "Editor");
        let bob_log = alice.account_log(&b).unwrap().clone();
        alice.add_member(workspace, &bob_log, editor, 3).unwrap();
        let doc = alice
            .create_document(workspace, "Doc", KIND_MARKDOWN, None, 4)
            .unwrap();
        alice.set_document_text(workspace, doc, "Hello", 5).unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();

        let mut gens = Generations::default();
        let sealed = alice
            .seal_presence_with_name(workspace, doc, (0, 5), 99, Some("CLI Bot"), &mut gens)
            .unwrap();
        let peer = bob.open_presence(workspace, doc, &sealed).unwrap();
        assert_eq!(
            peer.sender,
            Sender::Member {
                account: alice.account().unwrap().unwrap(),
                email: Some("CLI Bot".into()),
            }
        );

        // Tampered bytes and unknown workspace are rejected.
        let mut tampered = sealed.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xFF;
        assert!(bob.open_presence(workspace, doc, &tampered).is_err());
        assert!(bob.open_presence(Id([0xEE; 16]), doc, &sealed).is_err());

        // PresenceHub local state API: open, update, close, display_name, take_events (once).
        let hub = PresenceHub::default();
        hub.set_display_name(Some("  Bot  ".into()));
        hub.open(workspace, doc);
        hub.update(workspace, doc, 1, 3);
        hub.close(workspace, doc);
        assert!(hub.take_events().is_some());
        assert!(hub.take_events().is_none());

        // `view.presence` round-trips over `PresenceV2`, enforces 4 KiB cap,
        // and never leaks private member email addresses in `peer_name`.
        let vp_frame = bob
            .seal_view_presence(
                workspace,
                doc,
                "org.refmd.canvas",
                "canvas",
                Some(r#"{"cursor":[120,240]}"#),
                123,
                &mut gens,
            )
            .unwrap();
        assert!(
            vp_frame.len() < 16 * 1024,
            "PresenceV2 frame must stay within ResourceChannel 16 KiB limit"
        );
        let opened_vp = alice.open_presence(workspace, doc, &vp_frame).unwrap();
        let vp = opened_vp.view_presence.expect("expected view_presence");
        assert_eq!(vp.plugin, "org.refmd.canvas");
        assert_eq!(vp.view, "canvas");
        assert_eq!(vp.state.as_deref(), Some(r#"{"cursor":[120,240]}"#));
        assert_eq!(vp.peer_name, None);
        assert!(
            bob.seal_view_presence(
                workspace,
                doc,
                "org.refmd.canvas",
                "canvas",
                Some(&format!(r#"{{"pad":"{}"}}"#, "x".repeat(4096))),
                124,
                &mut gens,
            )
            .is_err()
        );
    }
}
