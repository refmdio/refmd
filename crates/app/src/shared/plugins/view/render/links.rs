//! Link activation and markdown link routing for [`PluginView`].

use gpui_kit::*;

use super::super::PluginView;
use super::super::helpers::{WIKILINK_LINK, unmark};

impl PluginView {
    /// A link or a clickable span was clicked.
    pub(in super::super) fn activate_link_with_modifiers(
        &mut self,
        target: &str,
        modifiers: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target.strip_prefix("href:") {
            Some(href) => self.follow(href, window, cx),
            None => self.press_with_modifiers(target, modifiers, cx),
        }
    }

    /// Follows a link inside `<refmd-markdown>` (section 5.7, uniform for
    /// preinstalled and third-party plugins):
    /// - `[[wikilink]]`s resolve when [`Self::can_resolve_wikilinks`] holds
    ///   (document-bound views or plugins granted `documents:read`).
    /// - `refmd:` document links open inside RefMD.
    /// - `./attachments/...` links resolve when
    ///   [`Self::can_render_document_attachments`] holds, strictly scoped to
    ///   `self.document`.
    /// - External `http`/`https`/`mailto` links follow the standard full-URL
    ///   confirmation dialog in document-bound views
    ///   ([`Self::can_open_markdown_external_links`]); non-document views
    ///   (dialogs, headers, status bars) remain strictly confined to granted
    ///   `Capability::Network(origin)` origins via [`Self::follow`] (C11).
    pub(in super::super) fn follow_markdown(
        &mut self,
        href: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.can_resolve_wikilinks()
            && let Some(encoded) = href.strip_prefix(WIKILINK_LINK)
        {
            let target = unmark(encoded);
            crate::shared::links::activate_wikilink(&target, window, cx);
            return;
        }
        if let Some(document) = href.strip_prefix("refmd:")
            && let Some((workspace, item)) = crate::shared::plugins::parse_document_id(document)
        {
            crate::shared::links::activate(
                &crate::shared::links::document_link(workspace, item),
                window,
                cx,
            );
            return;
        }
        if self.can_render_document_attachments()
            && let crate::shared::links::LinkTarget::Attachment(key) =
                crate::shared::links::classify(href)
        {
            if let Some((workspace, resource)) = self
                .document
                .as_deref()
                .and_then(crate::shared::plugins::parse_document_id)
            {
                crate::shared::attachments::activate_by_key_in(
                    workspace,
                    resource,
                    key,
                    crate::shared::attachments::Request::Choose,
                    window,
                    cx,
                );
            }
            return;
        }
        if self.can_open_markdown_external_links() {
            crate::shared::links::activate(href, window, cx);
        } else {
            self.follow(href, window, cx);
        }
    }

    /// Follows a link's address (section 5.8): a document, or an address of
    /// an origin the plugin was granted, after the user confirms it.
    pub(in super::super) fn follow(
        &mut self,
        href: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(document) = href.strip_prefix("refmd:")
            && let Some((workspace, item)) = crate::shared::plugins::parse_document_id(document)
        {
            crate::shared::links::activate(
                &crate::shared::links::document_link(workspace, item),
                window,
                cx,
            );
            return;
        }
        let granted: Vec<url::Origin> = self
            .host
            .installed()
            .into_iter()
            .find(|installed| installed.id == self.plugin)
            .map(|installed| {
                installed
                    .grants
                    .0
                    .iter()
                    .filter_map(|grant| match grant {
                        refmd_plugins::capability::Capability::Network(origin) => {
                            url::Url::parse(origin)
                                .ok()
                                .map(|parsed| parsed.origin())
                                .filter(|o| o.is_tuple())
                        }
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        crate::shared::links::activate_with(
            href,
            move |raw| {
                url::Url::parse(raw)
                    .ok()
                    .map(|parsed| parsed.origin())
                    .filter(|o| o.is_tuple())
                    .is_some_and(|origin| granted.contains(&origin))
            },
            window,
            cx,
        );
    }
}
