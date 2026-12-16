//! Share links: creating and revoking them, and wrapping the keys of the
//! resources they cover under their link wrapping keys (key hierarchy,
//! section 7; wire format, section 7.3).
//!
//! The link secret never leaves the creating device except in the link's
//! URL fragment. The device keeps it, so that it can show the link again and
//! wrap the keys of resources created in or moved into the shared folder.

use refmd_protocol::authorization::{CreateShareLink, Permission, ShareLevel};
use refmd_protocol::keys::{LinkId, LinkKeyInput, LinkSecrets, ShareLinkUrl, wrap_link_keys};
use refmd_protocol::sync::{AnyObject, Object, Submission};
use refmd_protocol::wire::label::aead;
use refmd_protocol::wire::{Id, SignaturePublicKey, Signer, Timestamp};
use rusqlite::{OptionalExtension, params};
use zeroize::Zeroizing;

use crate::members::{Intent, KeyedVersion};
use crate::{Engine, Error, Scope, counters, outbox, secrets};

/// An active share link of a workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkSummary {
    pub link: Id,
    pub resource: Id,
    pub level: ShareLevel,
    pub expires: Option<Timestamp>,
    /// How many guests may join through it, if limited.
    pub guest_limit: Option<u32>,
    /// For a guest invitation, the name its creator gave the guest.
    pub invitee_name: Option<String>,
    /// The account that created it.
    pub creator: Id,
    /// Whether this device holds its secret, and so can show its URL.
    pub has_secret: bool,
}

/// What a share link allows besides its level (F-SHARE-2).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinkOptions {
    pub expires: Option<Timestamp>,
    /// How many guests may join through it.
    pub guest_limit: Option<u32>,
    /// A guest invitation: a link for one guest, with the name its creator
    /// gives the guest, which members read. It implies a limit of one.
    pub invitee_name: Option<String>,
}

/// The longest name of an invited guest, in bytes.
pub const MAX_INVITEE_NAME: usize = 256;

/// Wraps a share link URL with an optional password using Argon2id, or returns
/// `url` unchanged when `password` is `None` or empty.
pub fn wrap_share_link_password(url: &str, password: Option<&str>) -> Result<String, Error> {
    match password.filter(|p| !p.is_empty()) {
        Some(pw) => {
            let wrapped = ShareLinkUrl::parse(url)
                .and_then(|parsed| parsed.to_password_url(pw))
                .map_err(|_| Error::Internal("password wrap failed"))?;
            Ok((*wrapped).clone())
        }
        None => Ok(url.to_owned()),
    }
}

type KeyMaterialV2 = Zeroizing<[u8; 32]>;
type ResourceKeyV2 = (refmd_protocol::wire::Hash, KeyMaterialV2);

/// The settings of a link this device created, kept with its secret.
pub(crate) struct StoredLink {
    pub(crate) secret: Zeroizing<[u8; 32]>,
    pub(crate) resource: Id,
    pub(crate) level: ShareLevel,
    pub(crate) expires: Option<Timestamp>,
    pub(crate) guest_limit: Option<u32>,
    pub(crate) invitee_name: Option<String>,
}

fn secret_name(link: Id) -> String {
    let hex: String = link.0.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("link.{hex}")
}

fn level_byte(level: ShareLevel) -> u8 {
    match level {
        ShareLevel::View => 0,
        ShareLevel::Comment => 1,
        ShareLevel::Edit => 2,
    }
}

impl Engine {
    /// Creates a share link to `resource` and everything beneath it, and
    /// returns its identifier. Its URL is [`Engine::share_link_url`].
    pub fn create_share_link(
        &mut self,
        workspace: Id,
        resource: Id,
        level: ShareLevel,
        expires: Option<Timestamp>,
        created: Timestamp,
    ) -> Result<Id, Error> {
        let options = LinkOptions {
            expires,
            ..LinkOptions::default()
        };
        self.create_share_link_with(workspace, resource, level, options, created)
    }

    /// Creates a share link with an expiry, a guest limit, or as a guest
    /// invitation, and returns its identifier.
    pub fn create_share_link_with(
        &mut self,
        workspace: Id,
        resource: Id,
        level: ShareLevel,
        options: LinkOptions,
        created: Timestamp,
    ) -> Result<Id, Error> {
        let invitee_name = options
            .invitee_name
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty());
        if invitee_name
            .as_ref()
            .is_some_and(|name| name.len() > MAX_INVITEE_NAME)
        {
            return Err(Error::Refused("the guest's name is too long"));
        }
        if options.guest_limit == Some(0) {
            return Err(Error::Refused("a link admits at least one guest"));
        }
        // A guest invitation admits its one guest.
        let guest_limit = if invitee_name.is_some() {
            Some(1)
        } else {
            options.guest_limit
        };
        let link = Id::random()?;
        let mut secret = Zeroizing::new([0u8; 32]);
        getrandom::fill(secret.as_mut_slice()).map_err(|_| Error::Internal("random"))?;
        let mut stored = Zeroizing::new(Vec::with_capacity(61));
        stored.extend_from_slice(secret.as_slice());
        stored.extend_from_slice(&resource.0);
        stored.push(level_byte(level));
        stored.extend_from_slice(&options.expires.unwrap_or(0).to_be_bytes());
        stored.extend_from_slice(&guest_limit.unwrap_or(0).to_be_bytes());
        stored.extend_from_slice(invitee_name.unwrap_or_default().as_bytes());
        secrets::put(self.store().connection(), &secret_name(link), &stored)?;
        if let Err(error) =
            self.change_members(workspace, Intent::CreateShareLink { link }, created)
        {
            self.store()
                .connection()
                .execute("DELETE FROM secrets WHERE name = ?1", [secret_name(link)])?;
            return Err(error);
        }
        Ok(link)
    }

    /// Revokes a share link; the keys it covered are replaced.
    pub fn revoke_share_link(
        &mut self,
        workspace: Id,
        link: Id,
        created: Timestamp,
    ) -> Result<(), Error> {
        self.change_members(workspace, Intent::RevokeShareLink { link }, created)
    }

    /// Updates an existing active share link's expiry and guest limit.
    pub fn change_share_link(
        &mut self,
        workspace: Id,
        link: Id,
        expires: Option<Timestamp>,
        guest_limit: Option<u32>,
        created: Timestamp,
    ) -> Result<(), Error> {
        if guest_limit == Some(0) {
            return Err(Error::Refused("a link admits at least one guest"));
        }
        self.change_members(
            workspace,
            Intent::ChangeShareLink {
                link,
                expires,
                guest_limit,
            },
            created,
        )
    }

    /// The active share links of a workspace.
    pub fn share_links(&self, workspace: Id) -> Result<Vec<LinkSummary>, Error> {
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let mut links = Vec::new();
        for (link, state) in &view.current_state().links {
            if state.revoked_by.is_some() {
                continue;
            }
            let invitee_name = state.invitee_name.as_ref().and_then(|name| {
                self.decrypt_resolved_metadata(workspace, name)
                    .ok()
                    .and_then(|bytes| String::from_utf8(bytes).ok())
            });
            links.push(LinkSummary {
                link: *link,
                resource: state.resource,
                level: state.level,
                expires: state.expires,
                guest_limit: state.guest_limit,
                invitee_name,
                creator: state.creator,
                has_secret: self.stored_link(*link)?.is_some(),
            });
        }
        Ok(links)
    }

    /// The URL of a link this device created, for the server at `host`.
    pub fn share_link_url(
        &self,
        workspace: Id,
        link: Id,
        server: &str,
    ) -> Result<Option<Zeroizing<String>>, Error> {
        // `server` is the server's origin, such as `http://localhost:4000`
        // in development, or a bare host, which is reached over HTTPS.
        let (scheme, host) = match server.split_once("://") {
            Some((scheme, rest)) => (scheme, rest),
            None => ("https", server),
        };
        let host = host.split(['/', '?', '#']).next().unwrap_or_default();
        Ok(self.stored_link(link)?.map(|stored| {
            ShareLinkUrl {
                host: host.to_owned(),
                loopback_http: scheme.eq_ignore_ascii_case("http")
                    && refmd_protocol::keys::is_loopback(host),
                workspace,
                link,
                secret: stored.secret,
            }
            .to_url()
        }))
    }

    /// Whether this account may create share links in a workspace.
    pub fn can_share(&self, workspace: Id) -> bool {
        self.permissions(workspace)
            .is_some_and(|permissions| permissions.contains(Permission::Share))
    }

    pub(crate) fn stored_link(&self, link: Id) -> Result<Option<StoredLink>, Error> {
        let Some(bytes) = secrets::get(self.store().connection(), &secret_name(link))? else {
            return Ok(None);
        };
        // The secret, resource, level, expiry, guest limit, and the
        // invited guest's name, as `create_share_link` stores them.
        if bytes.len() < 61 {
            return Ok(None);
        }
        let expires = u64::from_be_bytes(bytes[49..57].try_into().expect("eight bytes"));
        let limit = u32::from_be_bytes(bytes[57..61].try_into().expect("four bytes"));
        let name = String::from_utf8(bytes[61..].to_vec()).unwrap_or_default();
        let guest_limit = (limit != 0).then_some(limit);
        let invitee_name = (!name.is_empty()).then_some(name);
        Ok(Some(StoredLink {
            secret: Zeroizing::new(bytes[..32].try_into().expect("32 bytes")),
            resource: Id(bytes[32..48].try_into().expect("16 bytes")),
            level: match bytes[48] {
                0 => ShareLevel::View,
                1 => ShareLevel::Comment,
                _ => ShareLevel::Edit,
            },
            expires: (expires != 0).then_some(expires),
            guest_limit,
            invitee_name,
        }))
    }

    /// The operation that creates a link this device stores.
    pub(crate) fn link_operation(&self, workspace: Id, link: Id) -> Result<CreateShareLink, Error> {
        let stored = self
            .stored_link(link)?
            .ok_or(Error::Refused("unknown link"))?;
        let secrets = LinkSecrets::derive(&stored.secret, &LinkId { workspace, link })?;
        Ok(CreateShareLink {
            link,
            resource: stored.resource,
            level: stored.level,
            expires: stored.expires,
            guest_limit: stored.guest_limit,
            grant_key: SignaturePublicKey(secrets.grant_key.verifying_key()),
            access_token: secrets.access_token_hash(),
            // The guest's name is for members only (key hierarchy, 7).
            invitee_name: stored
                .invitee_name
                .as_ref()
                .map(|name| self.encrypt_workspace_metadata(workspace, name.as_bytes()))
                .transpose()?,
        })
    }

    /// The link keys that wrap, under a link's wrapping key, the current keys
    /// of the linked resource and of everything beneath it.
    pub(crate) fn link_keys(
        &self,
        workspace: Id,
        link: Id,
        signer: Signer,
        device: &crate::account::DeviceKeys,
    ) -> Result<Object, Error> {
        let stored = self
            .stored_link(link)?
            .ok_or(Error::Refused("unknown link"))?;
        let subtree = self.subtree(workspace, stored.resource)?;
        let heads: Vec<KeyedVersion> = self
            .resource_key_heads(workspace)?
            .into_iter()
            .filter(|(resource, _, _)| subtree.contains(resource))
            .collect();
        self.wrap_for_link(workspace, link, &stored.secret, &heads, signer, device)
    }

    fn wrap_for_link(
        &self,
        workspace: Id,
        link: Id,
        secret: &[u8; 32],
        keys: &[KeyedVersion],
        signer: Signer,
        device: &crate::account::DeviceKeys,
    ) -> Result<Object, Error> {
        let secrets = LinkSecrets::derive(secret, &LinkId { workspace, link })?;
        let mut base = b"link".to_vec();
        base.extend_from_slice(&workspace.0);
        base.extend_from_slice(&link.0);
        let generation = counters::reserve(
            self.store().connection(),
            &base,
            aead::LINK_KEY.as_str(),
            keys.len().max(1) as u32,
        )?;
        let inputs: Vec<LinkKeyInput<'_>> = keys
            .iter()
            .map(|(resource, version, key)| LinkKeyInput {
                resource: *resource,
                version: *version,
                key,
            })
            .collect();
        let wrapped = wrap_link_keys(
            workspace,
            link,
            &inputs,
            &secrets.wrapping_key,
            signer,
            generation,
            &device.signing,
        )?;
        Ok(AnyObject::LinkKeys(wrapped).to_object())
    }

    pub(crate) fn wrap_for_link_v2(
        &self,
        workspace: Id,
        link: Id,
        secret: &[u8; 32],
        keys: &[(Id, refmd_protocol::wire::Hash, Zeroizing<[u8; 32]>)],
        signer: refmd_protocol::federation::SignerV2,
        device: &crate::account::DeviceKeys,
    ) -> Result<Object, Error> {
        let secrets = LinkSecrets::derive(secret, &LinkId { workspace, link })?;
        let mut base = b"link-v2:".to_vec();
        base.extend_from_slice(&workspace.0);
        base.extend_from_slice(&link.0);
        let generation = counters::reserve(
            self.store().connection(),
            &base,
            aead::LINK_KEY_V2.as_str(),
            keys.len().max(1) as u32,
        )?;
        let inputs: Vec<(Id, refmd_protocol::wire::Hash, &[u8; 32])> = keys
            .iter()
            .map(|(resource, key_id, key)| (*resource, *key_id, &**key))
            .collect();
        let wrapped = refmd_protocol::federation::wrap_link_keys_v2(
            workspace,
            link,
            &secrets.wrapping_key,
            &inputs,
            signer,
            &device.signing,
            generation,
        )?;
        Ok(AnyObject::LinkKeysV2(wrapped).to_object())
    }

    /// The newest v2 resource key held locally for `resource`: prefers any
    /// freshly queued `ResourceKeysV2` in the outbox (just created or rotated),
    /// otherwise falls back to an active key in the workspace view.
    fn latest_local_v2_resource_key(
        &self,
        workspace: Id,
        resource: Id,
    ) -> Result<Option<ResourceKeyV2>, Error> {
        for queued in outbox::pending(self.store().connection(), Scope::Workspace(workspace))?
            .into_iter()
            .rev()
        {
            for object in queued.submission.objects.iter().rev() {
                if let Ok(AnyObject::ResourceKeysV2(batch)) = object.parse()
                    && let Some(item) = batch.items.iter().rfind(|item| item.resource == resource)
                    && let Some(key) =
                        self.load_resource_key_v2(workspace, resource, item.key_id)?
                {
                    return Ok(Some((item.key_id, key)));
                }
            }
        }
        if let Some(view) = self.workspace(&workspace) {
            for rk_id in view.active_resource_key_ids(&resource) {
                if let Some(key) = self.load_resource_key_v2(workspace, resource, rk_id)? {
                    return Ok(Some((rk_id, key)));
                }
            }
        }
        Ok(None)
    }

    /// Wraps a resource's current key for every active link of this device
    /// that covers it, after the resource was created in or moved into a
    /// shared folder.
    pub(crate) fn wrap_for_covering_links(
        &mut self,
        workspace: Id,
        resource: Id,
        created: Timestamp,
    ) -> Result<(), Error> {
        let links: Vec<_> = self
            .share_links(workspace)?
            .into_iter()
            .filter(|link| link.has_secret)
            .collect();
        // Most workspaces have no link of this device to wrap for.
        if links.is_empty() {
            return Ok(());
        }
        let ancestors = self.ancestors(workspace, resource)?;
        if self.workspace(&workspace).is_some_and(|view| view.is_v2()) {
            let Some((rk_id, key)) = self.latest_local_v2_resource_key(workspace, resource)? else {
                return Ok(());
            };
            let heads = vec![(resource, rk_id, key)];
            let (keys, signer) = self.content_signer_v2(workspace)?;
            let mut objects = Vec::new();
            for link in links {
                if !link.has_secret || !ancestors.contains(&link.resource) {
                    continue;
                }
                let Some(stored) = self.stored_link(link.link)? else {
                    continue;
                };
                objects.push(self.wrap_for_link_v2(
                    workspace,
                    link.link,
                    &stored.secret,
                    &heads,
                    signer.clone(),
                    &keys,
                )?);
            }
            if !objects.is_empty() {
                outbox::queue(
                    self.store().connection(),
                    Scope::Workspace(workspace),
                    &Submission { objects },
                    created,
                )?;
            }
            return Ok(());
        }
        // The newest key held here, which may be one this device has just
        // created and the server has not returned yet.
        let Some(version) = self.latest_local_key_version(workspace, resource)? else {
            return Ok(());
        };
        let Some(key) =
            crate::document::resource_key(self.store().connection(), workspace, resource, version)?
        else {
            return Ok(());
        };
        let heads: Vec<KeyedVersion> = vec![(resource, version, Zeroizing::new(key))];
        let (keys, signer) = self.content_signer_pub(workspace)?;
        let mut objects = Vec::new();
        for link in links {
            if !link.has_secret || !ancestors.contains(&link.resource) {
                continue;
            }
            let Some(stored) = self.stored_link(link.link)? else {
                continue;
            };
            objects.push(self.wrap_for_link(
                workspace,
                link.link,
                &stored.secret,
                &heads,
                signer,
                &keys,
            )?);
        }
        if !objects.is_empty() {
            outbox::queue(
                self.store().connection(),
                Scope::Workspace(workspace),
                &Submission { objects },
                created,
            )?;
        }
        Ok(())
    }

    /// Wraps, for the links whose secret this device holds, the current keys
    /// of covered resources that their links do not receive yet, such as
    /// documents that other members created in a shared folder. Waits while
    /// this device has changes queued for the workspace. Returns whether it
    /// queued wrappings.
    pub fn wrap_uncovered(&mut self, workspace: Id, created: Timestamp) -> Result<bool, Error> {
        if !self.is_full_device()?
            || self.has_outbox(Scope::Workspace(workspace))?
            || self.refuse_if_forked(Some(workspace), None).is_err()
        {
            return Ok(false);
        }
        if self.workspace(&workspace).is_some_and(|view| view.is_v2()) {
            let Some(view) = self.workspace(&workspace).cloned() else {
                return Ok(false);
            };
            let state = view.current_state();
            let mut objects = Vec::new();
            let mut signing = None;
            for link in self.share_links(workspace)? {
                let Some(stored) = self.stored_link(link.link)? else {
                    continue;
                };
                let subtree = self.subtree(workspace, link.resource)?;
                let mut missing = Vec::new();
                for resource in subtree {
                    if view.is_resource_purged(&resource) {
                        continue;
                    }
                    let Some(dag) = view.resource_keys_v2(&resource) else {
                        continue;
                    };
                    if dag.needs_new_version(view.dag(), state, resource) {
                        continue;
                    }
                    for rk_id in view.active_resource_key_ids(&resource) {
                        if !dag.is_wrapped_for_link(&rk_id, &link.link)
                            && let Some(key) =
                                self.load_resource_key_v2(workspace, resource, rk_id)?
                        {
                            missing.push((resource, rk_id, key));
                        }
                    }
                }
                if missing.is_empty() {
                    continue;
                }
                if signing.is_none() {
                    signing = Some(self.content_signer_v2(workspace)?);
                }
                let (device, signer) = signing.as_ref().expect("signer");
                objects.push(self.wrap_for_link_v2(
                    workspace,
                    link.link,
                    &stored.secret,
                    &missing,
                    signer.clone(),
                    device,
                )?);
            }
            if objects.is_empty() {
                return Ok(false);
            }
            outbox::queue(
                self.store().connection(),
                Scope::Workspace(workspace),
                &Submission { objects },
                created,
            )?;
            return Ok(true);
        }
        let Some(legacy) = self
            .workspace(&workspace)
            .and_then(|view| view.legacy_v1_active())
        else {
            return Ok(false);
        };
        let state = legacy.log().current().clone();
        let mut objects = Vec::new();
        let mut signing = None;
        for link in self.share_links(workspace)? {
            let Some(stored) = self.stored_link(link.link)? else {
                continue;
            };
            let subtree = self.subtree(workspace, link.resource)?;
            let mut missing = Vec::new();
            for (resource, version, key) in self.resource_key_heads(workspace)? {
                let versions = self
                    .workspace(&workspace)
                    .and_then(|view| view.legacy_v1_active())
                    .and_then(|legacy| legacy.resource_keys(&resource).cloned());
                let Some(versions) = versions else { continue };
                if subtree.contains(&resource)
                    && !versions.is_wrapped_for(link.link, version)
                    && !versions.needs_new_version(&state)
                {
                    missing.push((resource, version, key));
                }
            }
            if missing.is_empty() {
                continue;
            }
            if signing.is_none() {
                signing = Some(self.content_signer_pub(workspace)?);
            }
            let (device, signer) = signing.as_ref().expect("signer");
            objects.push(self.wrap_for_link(
                workspace,
                link.link,
                &stored.secret,
                &missing,
                *signer,
                device,
            )?);
        }
        if objects.is_empty() {
            return Ok(false);
        }
        outbox::queue(
            self.store().connection(),
            Scope::Workspace(workspace),
            &Submission { objects },
            created,
        )?;
        Ok(true)
    }

    /// The active links that cover a resource: those of it or of a folder
    /// above it.
    pub(crate) fn covering_links(
        &self,
        workspace: Id,
        resource: Id,
    ) -> Result<std::collections::BTreeSet<Id>, Error> {
        let ancestors = self.ancestors(workspace, resource)?;
        Ok(self
            .share_links(workspace)?
            .into_iter()
            .filter(|link| ancestors.contains(&link.resource))
            .map(|link| link.link)
            .collect())
    }

    /// Queues a new version of the keys of `resources`, under the current
    /// workspace key, so that principals who could read them before cannot
    /// read what is written afterwards (key hierarchy, section 5.4).
    pub(crate) fn replace_resource_keys(
        &mut self,
        workspace: Id,
        resources: &[Id],
        created: Timestamp,
    ) -> Result<(), Error> {
        if self.workspace(&workspace).is_some_and(|view| view.is_v2()) {
            let (wk_id, wk) = self
                .active_workspace_key_v2(workspace)?
                .ok_or(Error::NoWorkspace)?;
            let (device, signer) = self.content_signer_v2(workspace)?;
            let view = self
                .workspace(&workspace)
                .ok_or(Error::NoWorkspace)?
                .clone();
            let mut targets: Vec<(Id, Vec<ResourceKeyV2>)> = Vec::new();
            for &resource in resources {
                if view.is_resource_purged(&resource) {
                    continue;
                }
                let mut parents = Vec::new();
                let active_ids = view.active_resource_key_ids(&resource);
                for &rk_id in &active_ids {
                    if view
                        .resource_keys_v2(&resource)
                        .and_then(|dag| dag.node(&rk_id))
                        .is_some_and(|node| node.is_legacy_v1)
                    {
                        continue;
                    }
                    let Some(rk) = self.load_resource_key_v2(workspace, resource, rk_id)? else {
                        return Err(Error::NoWorkspace);
                    };
                    parents.push((rk_id, rk));
                }
                if let Some((ver, check)) = view.latest_legacy_resource_key_check(&resource)
                    && active_ids.contains(&check)
                    && !parents.iter().any(|(h, _)| *h == check)
                {
                    let Some(old_k) = crate::document::resource_key(
                        self.store().connection(),
                        workspace,
                        resource,
                        ver,
                    )?
                    else {
                        return Err(Error::NoWorkspace);
                    };
                    parents.push((check, Zeroizing::new(old_k)));
                }
                if !parents.is_empty() {
                    targets.push((resource, parents));
                }
            }
            if targets.is_empty() {
                return Ok(());
            }
            let mut wrap_base = b"resource-key-wrap-v2:".to_vec();
            wrap_base.extend_from_slice(&workspace.0);
            wrap_base.extend_from_slice(&wk_id.0);
            return self
                .store_mut()
                .transaction(|transaction| -> Result<(), Error> {
                    let wrap_base_gen = counters::reserve(
                        transaction,
                        &wrap_base,
                        aead::RESOURCE_KEY_V2.as_str(),
                        targets.len() as u32,
                    )?;
                    let mut items = Vec::with_capacity(targets.len());
                    let mut fresh = Vec::with_capacity(targets.len());
                    for (resource, parents) in &targets {
                        let mut new_rk = Zeroizing::new([0u8; 32]);
                        getrandom::fill(new_rk.as_mut()).map_err(|_| Error::Internal("random"))?;
                        let parents_refs: Vec<(refmd_protocol::wire::Hash, &[u8; 32])> =
                            parents.iter().map(|(h, k)| (*h, &**k)).collect();
                        let item = refmd_protocol::federation::build_resource_key_item_v2(
                            workspace,
                            *resource,
                            wk_id,
                            &wk,
                            &new_rk,
                            &parents_refs,
                            &signer.certificate,
                            wrap_base_gen,
                            0,
                        )?;
                        fresh.push((*resource, item.key_id, new_rk));
                        items.push(item);
                    }
                    let batch = refmd_protocol::federation::ResourceKeysV2::sign(
                        workspace,
                        wk_id,
                        signer,
                        items,
                        &device.signing,
                    )?;
                    outbox::queue(
                        transaction,
                        Scope::Workspace(workspace),
                        &Submission {
                            objects: vec![AnyObject::ResourceKeysV2(batch).to_object()],
                        },
                        created,
                    )?;
                    for (resource, rk_id, key) in &fresh {
                        crate::federation::store_resource_key_v2_in(
                            transaction,
                            workspace,
                            *resource,
                            *rk_id,
                            key,
                        )?;
                    }
                    Ok(())
                });
        }
        let heads: Vec<KeyedVersion> = self
            .resource_key_heads(workspace)?
            .into_iter()
            .filter(|(resource, _, _)| resources.contains(resource))
            .collect();
        let (device, signer) = self.content_signer_pub(workspace)?;
        let epoch = self
            .workspace(&workspace)
            .ok_or(Error::NoWorkspace)?
            .legacy_v1_active()
            .ok_or(Error::Refused("legacy v1 only"))?
            .log()
            .current()
            .epoch();
        let key = self
            .workspace_key(workspace, epoch)?
            .ok_or(Error::NoWorkspace)?;
        let Some((batch, fresh)) =
            self.new_key_versions(workspace, &heads, epoch, &key, signer, &device)?
        else {
            return Ok(());
        };
        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
                outbox::queue(
                    transaction,
                    Scope::Workspace(workspace),
                    &Submission {
                        objects: vec![batch],
                    },
                    created,
                )?;
                for (resource, version, key) in &fresh {
                    crate::document::store_resource_key(
                        transaction,
                        workspace,
                        *resource,
                        *version,
                        key,
                    )?;
                }
                Ok(())
            })
    }

    /// The resource and every resource beneath it.
    pub(crate) fn subtree(&self, workspace: Id, root: Id) -> Result<Vec<Id>, Error> {
        let documents = self.all_documents(workspace)?;
        let mut found = vec![root];
        let mut index = 0;
        while index < found.len() && found.len() <= documents.len() + 1 {
            let parent = found[index];
            for document in &documents {
                if document.parent == Some(parent) && !found.contains(&document.resource) {
                    found.push(document.resource);
                }
            }
            index += 1;
        }
        Ok(found)
    }

    /// The resource and the folders above it.
    pub(crate) fn ancestors(&self, workspace: Id, resource: Id) -> Result<Vec<Id>, Error> {
        // The parent of each document on the path, read one at a time.
        let mut statement = self.store().connection().prepare_cached(
            "SELECT parent FROM documents WHERE workspace = ?1 AND resource = ?2",
        )?;
        let mut parent_of = |id: Id| -> Result<Option<Id>, Error> {
            let parent: Option<Option<Vec<u8>>> = statement
                .query_row(params![workspace.0.to_vec(), id.0.to_vec()], |row| {
                    row.get(0)
                })
                .optional()?;
            Ok(parent
                .flatten()
                .and_then(|parent| parent.try_into().ok())
                .map(Id))
        };
        let mut chain = vec![resource];
        let mut current = resource;
        while let Some(parent) = parent_of(current)? {
            if chain.contains(&parent) || chain.len() > 1024 {
                break;
            }
            chain.push(parent);
            current = parent;
        }
        Ok(chain)
    }
}

#[cfg(test)]
#[path = "links_tests.rs"]
mod tests;
