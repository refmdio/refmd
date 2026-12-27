//! Live presence sealing and opening for a share-link guest.

use refmd_protocol::federation::{
    PresenceContextV2, PresenceMessageV2, open_presence_v2, seal_presence_v2,
};

use super::*;

impl GuestEngine {
    /// Seals this guest's selection in a document, given as character
    /// offsets of its text, into an encoded `PresenceMessage` or
    /// `PresenceMessageV2` (sync, section 10).
    pub fn seal_presence(
        &self,
        resource: Id,
        anchor: usize,
        head: usize,
        sent: u64,
        generations: &mut crate::presence::Generations,
    ) -> Result<Vec<u8>, Error> {
        let view = self.view.as_ref().ok_or(Error::NoWorkspace)?;
        if !view.is_v2() {
            return Err(Error::Refused("workspace migration required"));
        }
        let _ = generations;
        let name = crate::presence::presence_name(self.display_name()?);
        let (rk_id, key) = self.current_key(resource)?;
        let connection = self.store.connection();
        let text = document::load(connection, self.workspace, resource, &self.certificate_hash)?;
        let state = crate::presence::PresenceState {
            sent,
            anchor: text.cursor_at(anchor).unwrap_or_default(),
            head: text.cursor_at(head).unwrap_or_default(),
            name,
        };
        let mut base = b"presence-v2:".to_vec();
        base.extend_from_slice(&self.workspace.0);
        base.extend_from_slice(&resource.0);
        base.extend_from_slice(&rk_id.0);
        let generation = counters::reserve(connection, &base, aead::PRESENCE_V2.as_str(), 1)?;
        let msg = seal_presence_v2(
            PresenceContextV2 {
                workspace: self.workspace,
                resource,
                resource_key_id: rk_id,
            },
            &encode(&state),
            &key,
            &self.certificate_hash,
            generation,
        )?;
        Ok(encode(&msg))
    }

    pub fn seal_view_presence(
        &self,
        resource: Id,
        plugin: &str,
        view_id: &str,
        state_json: Option<&str>,
        sent: u64,
        generations: &mut crate::presence::Generations,
    ) -> Result<Vec<u8>, Error> {
        let view = self.view.as_ref().ok_or(Error::NoWorkspace)?;
        if !view.is_v2() {
            return Err(Error::Refused("workspace migration required"));
        }
        let _ = generations;
        let name = crate::presence::presence_name(self.display_name()?);
        let (rk_id, key) = self.current_key(resource)?;
        let connection = self.store.connection();
        let anchor = crate::presence::encode_view_presence_anchor(plugin, view_id, state_json)?;
        let state = crate::presence::PresenceState {
            sent,
            anchor,
            head: Vec::new(),
            name,
        };
        let mut base = b"presence-v2:".to_vec();
        base.extend_from_slice(&self.workspace.0);
        base.extend_from_slice(&resource.0);
        base.extend_from_slice(&rk_id.0);
        let generation = counters::reserve(connection, &base, aead::PRESENCE_V2.as_str(), 1)?;
        let msg = seal_presence_v2(
            PresenceContextV2 {
                workspace: self.workspace,
                resource,
                resource_key_id: rk_id,
            },
            &encode(&state),
            &key,
            &self.certificate_hash,
            generation,
        )?;
        Ok(encode(&msg))
    }

    /// Opens an encoded `PresenceMessage` or `PresenceMessageV2` from another
    /// device or guest. A guest knows other guests by their display names;
    /// members' names are not shown to guests.
    pub fn open_presence(
        &self,
        resource: Id,
        bytes: &[u8],
    ) -> Result<crate::presence::Peer, Error> {
        let view = self.view.as_ref().ok_or(Error::NoWorkspace)?;
        let (device, state, anchor, head, raw_vp) = if view.is_v2() {
            let msg = decode::<PresenceMessageV2>(bytes).map_err(|_| Error::Refused("presence"))?;
            if msg.context.workspace != self.workspace
                || msg.context.resource != resource
                || !view
                    .active_resource_key_ids(&resource)
                    .contains(&msg.context.resource_key_id)
            {
                return Err(Error::Refused("presence"));
            }
            let key = crate::federation::load_resource_key_in(
                self.store.connection(),
                self.workspace,
                resource,
                msg.context.resource_key_id,
            )?
            .ok_or(Error::Refused("no key for the document"))?;
            let plaintext = open_presence_v2(&msg, &key)?;
            let device = msg.ciphertext.sender_certificate;
            if device == self.certificate_hash {
                return Err(Error::Refused("own presence"));
            }
            let state: crate::presence::PresenceState = decode(&plaintext)?;
            if let Some(vp) = crate::presence::decode_view_presence_anchor(&state.anchor)? {
                (device, state, 0, 0, Some(vp))
            } else {
                let text = document::load(
                    self.store.connection(),
                    self.workspace,
                    resource,
                    &self.certificate_hash,
                )?;
                let length = text.body().len_unicode();
                let anchor = text.cursor_offset(&state.anchor).unwrap_or(0).min(length);
                let head = text
                    .cursor_offset(&state.head)
                    .unwrap_or(anchor)
                    .min(length);
                (device, state, anchor, head, None)
            }
        } else {
            let legacy = view.frozen_legacy_v1().ok_or(Error::Refused("presence"))?;
            let (d, s, a, h) = crate::presence::open_presence_message(
                self.store.connection(),
                legacy,
                self.workspace,
                resource,
                self.certificate_hash,
                bytes,
            )?;
            let vp = crate::presence::decode_view_presence_anchor(&s.anchor)?;
            (d, s, a, h, vp)
        };
        let account = view.directory().accounts.iter().find_map(|(account, log)| {
            log.devices()
                .any(|known| known.certificate_hash == device)
                .then_some(*account)
        });
        // A guest knows members by the names they state in presence.
        let guest_display = if account.is_none() {
            self.guest_names()?.remove(&device)
        } else {
            None
        };
        let safe_peer_name = crate::presence::stated_name(&state).or_else(|| guest_display.clone());
        let sender = match account {
            Some(account) => match crate::presence::stated_name(&state) {
                Some(name) => crate::presence::Sender::StatedMember { account, name },
                None => crate::presence::Sender::Member {
                    account,
                    email: None,
                },
            },
            None => crate::presence::Sender::Guest {
                name: guest_display,
            },
        };
        let view_presence = raw_vp.map(|(plugin, view, vp_state)| crate::presence::ViewPresence {
            plugin,
            view,
            peer_name: safe_peer_name,
            state: vp_state,
        });
        Ok(crate::presence::Peer {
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
