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
        let name = crate::presence::presence_name(self.display_name()?);
        crate::presence::seal_presence_message(
            self.store.connection(),
            self.workspace,
            resource,
            version,
            &key,
            &self.certificate_hash,
            (anchor, head),
            sent,
            name,
            generations,
        )
    }

    /// Opens an encoded `PresenceMessage` from another device or guest. A
    /// guest knows other guests by their display names; members' names are
    /// not shown to guests.
    pub fn open_presence(
        &self,
        resource: Id,
        bytes: &[u8],
    ) -> Result<crate::presence::Peer, Error> {
        let view = self.view.as_ref().ok_or(Error::NoWorkspace)?;
        let (device, state, anchor, head) = crate::presence::open_presence_message(
            self.store.connection(),
            view,
            self.workspace,
            resource,
            self.certificate_hash,
            bytes,
        )?;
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
