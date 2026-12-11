//! Live presence sealing and opening for a share-link guest.

use super::*;

impl GuestEngine {
    /// Seals this guest's selection in a document, given as character
    /// offsets of its text, into an encoded `PresenceMessage` (sync, section
    /// 10).
    pub fn seal_presence(
        &self,
        resource: Id,
        anchor: usize,
        head: usize,
        sent: u64,
        generations: &mut crate::presence::Generations,
    ) -> Result<Vec<u8>, Error> {
        let sequence = self
            .view
            .as_ref()
            .ok_or(Error::NoWorkspace)?
            .log()
            .current()
            .sequence();
        let (version, key) = self.current_key(resource, sequence)?;
        let connection = self.store.connection();
        let text = document::load(connection, self.workspace, resource, &self.certificate_hash)?;
        let state = crate::presence::PresenceState {
            sent,
            anchor: text.cursor_at(anchor).unwrap_or_default(),
            head: text.cursor_at(head).unwrap_or_default(),
            name: crate::presence::presence_name(self.display_name()?),
        };
        let mut base = b"presence".to_vec();
        base.extend_from_slice(&self.workspace.0);
        base.extend_from_slice(&resource.0);
        base.extend_from_slice(&version.to_be_bytes());
        let generation = generations.next(connection, base)?;
        let context = refmd_protocol::content::PresenceContext {
            workspace: self.workspace,
            resource,
            key_version: version,
        };
        let message = refmd_protocol::content::seal_presence(
            context,
            &key,
            &encode(&state),
            &self.certificate_hash,
            generation,
        )?;
        Ok(encode(&message))
    }

    /// Opens an encoded `PresenceMessage` from another device or guest. A
    /// guest knows other guests by their display names; members' names are
    /// not shown to guests.
    pub fn open_presence(
        &self,
        resource: Id,
        bytes: &[u8],
    ) -> Result<crate::presence::Peer, Error> {
        let message: refmd_protocol::content::PresenceMessage = decode(bytes)?;
        if message.context.workspace != self.workspace || message.context.resource != resource {
            return Err(Error::Refused("presence for another document"));
        }
        let view = self.view.as_ref().ok_or(Error::NoWorkspace)?;
        let keys = view
            .resource_keys(&resource)
            .ok_or(Error::Refused("no key for the document"))?;
        refmd_protocol::acceptance::accept_presence(&message, keys, view.log().current())
            .map_err(|_| Error::Refused("presence"))?;
        let connection = self.store.connection();
        let key = document::resource_key(
            connection,
            self.workspace,
            resource,
            message.context.key_version,
        )?
        .ok_or(Error::Refused("no key for the document"))?;
        let plaintext = refmd_protocol::content::open_presence(&message, &key)?;
        let state: crate::presence::PresenceState = decode(&plaintext)?;
        let device = message.ciphertext.sender_certificate;
        if device == self.certificate_hash {
            return Err(Error::Refused("own presence"));
        }
        let text = document::load(connection, self.workspace, resource, &self.certificate_hash)?;
        let length = text.body().len_unicode();
        let anchor = text.cursor_offset(&state.anchor).unwrap_or(0).min(length);
        let head = text
            .cursor_offset(&state.head)
            .unwrap_or(anchor)
            .min(length);
        let account = view.directory().accounts.iter().find_map(|(account, log)| {
            log.devices()
                .any(|known| known.certificate_hash == device)
                .then_some(*account)
        });
        // A guest knows members by the names they state in presence.
        let sender = match account {
            Some(account) => match crate::presence::stated_name(&state) {
                Some(name) => crate::presence::Sender::StatedMember { account, name },
                None => crate::presence::Sender::Member {
                    account,
                    email: None,
                },
            },
            None => crate::presence::Sender::Guest {
                name: self.guest_names()?.remove(&device),
            },
        };
        Ok(crate::presence::Peer {
            device,
            account,
            sender,
            anchor,
            head,
            sent: state.sent,
        })
    }
}
