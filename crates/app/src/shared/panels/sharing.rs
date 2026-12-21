//! Sharing a document or folder, on two pages: its links, and publishing.
//! Links are listed with what each allows, until when, and for how many
//! guests, to copy or revoke; a new one is made with a permission level, who
//! may join through it (anyone with it, up to a number of guests, or one
//! named guest), and an expiry. A document is published as a plaintext web
//! page, with its diagrams drawn as images, listed by search engines only if
//! the person publishing allows it (F-SHARE-2, F-SHARE-4; sync, sections 8.4
//! and 9).

use crate::shared::theme_parts::{
    SafeTone, Themed as _, alert_part, panel_chain, protected_alert, safe_text,
};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::backend::settle;
use crate::shared::manage::{LinkItem, LinkSettings, Manage, Publish, ShareLevel};
use crate::shared::model::ItemId;

const LEVELS: [(ShareLevel, &str); 3] = [
    (ShareLevel::View, "share.can_view"),
    (ShareLevel::Comment, "share.can_comment"),
    (ShareLevel::Edit, "share.can_edit"),
];

/// How long a new link opens: never ending, or a number of days.
const EXPIRIES: [(Option<u64>, &str); 4] = [
    (None, "share.expires_never"),
    (Some(1), "share.expires_day"),
    (Some(7), "share.expires_week"),
    (Some(30), "share.expires_month"),
];

/// The most guests a link may admit.
pub(super) const MAX_GUESTS: u32 = 10_000;

/// How to update an existing link's expiry while editing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EditExpiry {
    Keep,
    Never,
    Days(u64),
}

impl EditExpiry {
    pub(super) fn resolve(self, existing: Option<u64>) -> Option<u64> {
        match self {
            Self::Keep => existing,
            Self::Never => None,
            Self::Days(days) => {
                let now = super::super::text::now_millis();
                Some(now.saturating_add(days.saturating_mul(86_400_000)))
            }
        }
    }
}

/// Parses an edited guest-limit string into `Ok(Option<u32>)`, rejecting
/// values outside `1..=MAX_GUESTS`.
pub(super) fn parse_edit_guest_limit(
    existing: &LinkItem,
    input: &Option<Entity<InputState>>,
    cx: &App,
) -> Result<Option<u32>, SharedString> {
    if existing.invitee_name.is_some() {
        return Ok(Some(1));
    }
    let raw = input
        .as_ref()
        .map(|input| input.read(cx).value().trim().to_owned())
        .unwrap_or_default();
    if raw.is_empty() {
        return Ok(None);
    }
    match raw.parse::<u32>() {
        Ok(n) if (1..=MAX_GUESTS).contains(&n) => Ok(Some(n)),
        _ => Err(tr("share.invalid_guest_limit")),
    }
}

/// Callbacks wired to a [`LinkEditState`] inline editor form.
pub(super) struct LinkEditActions<V> {
    pub on_expiry: fn(&mut V, EditExpiry, &mut Context<V>),
    pub on_cancel: fn(&mut V, &mut Context<V>),
    pub on_save: fn(&mut V, ItemId, &mut Context<V>),
}

/// Shared inline state and form renderer for editing an existing share link's
/// expiry and guest limit (reused by both document and workspace sharing panels).
pub(super) struct LinkEditState {
    pub link: Option<ItemId>,
    pub expiry: EditExpiry,
    pub guest_limit: Option<Entity<InputState>>,
}

impl Default for LinkEditState {
    fn default() -> Self {
        Self {
            link: None,
            expiry: EditExpiry::Never,
            guest_limit: None,
        }
    }
}

impl LinkEditState {
    pub fn start(&mut self, link: &LinkItem, window: &mut Window, cx: &mut App) {
        let current_limit = link.guest_limit.map(|n| n.to_string()).unwrap_or_default();
        self.link = Some(link.link);
        self.expiry = if link.expires.is_some() {
            EditExpiry::Keep
        } else {
            EditExpiry::Never
        };
        let input = self
            .guest_limit
            .get_or_insert_with(|| {
                cx.new(|cx| InputState::new(window, cx).placeholder(tr("share.guest_limit_none")))
            })
            .clone();
        input.update(cx, |state, cx| state.set_value(current_limit, window, cx));
    }

    pub fn parse(
        &self,
        existing: &LinkItem,
        cx: &App,
    ) -> Result<(Option<u64>, Option<u32>), SharedString> {
        let guest_limit = parse_edit_guest_limit(existing, &self.guest_limit, cx)?;
        let expires = self.expiry.resolve(existing.expires);
        Ok((expires, guest_limit))
    }

    pub fn render_form<V: 'static>(
        &self,
        prefix: &'static str,
        index: usize,
        link: &LinkItem,
        actions: LinkEditActions<V>,
        cx: &mut Context<V>,
    ) -> AnyElement {
        let LinkEditActions {
            on_expiry,
            on_cancel,
            on_save,
        } = actions;
        let theme = cx.theme().clone();
        let link_id = link.link;
        let is_named = link.invitee_name.is_some();
        let mut expiry_choices: Vec<(EditExpiry, SharedString)> = Vec::new();
        if link.expires.is_some() {
            expiry_choices.push((EditExpiry::Keep, tr("share.keep_expiry")));
        }
        expiry_choices.push((EditExpiry::Never, tr("share.expires_never")));
        expiry_choices.push((EditExpiry::Days(1), tr("share.expires_day")));
        expiry_choices.push((EditExpiry::Days(7), tr("share.expires_week")));
        expiry_choices.push((EditExpiry::Days(30), tr("share.expires_month")));
        let selected = self.expiry;
        let form_id = SharedString::from(format!("{prefix}edit-share-link-form"));
        let expiry_id = SharedString::from(format!("{prefix}edit-link-expiry"));
        let limit_id = SharedString::from(format!("{prefix}edit-link-guest-limit"));
        let cancel_id = SharedString::from(format!("{prefix}cancel-edit-link"));
        let save_id = SharedString::from(format!("{prefix}save-edit-link"));

        v_flex()
            .id((form_id, index))
            .gap_2()
            .p_3()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary.opacity(0.2))
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        Label::new(tr("share.expiry"))
                            .text_xs()
                            .text_color(theme.muted_foreground),
                    )
                    .child(
                        h_flex().gap_1().flex_wrap().children(
                            expiry_choices.into_iter().enumerate().map(
                                |(opt_idx, (choice, label))| {
                                    let button = Button::new((expiry_id.clone(), opt_idx))
                                        .small()
                                        .label(label)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            on_expiry(this, choice, cx);
                                        }));
                                    if selected == choice {
                                        button.primary()
                                    } else {
                                        button.outline()
                                    }
                                },
                            ),
                        ),
                    ),
            )
            .when(!is_named, |this| {
                this.when_some(self.guest_limit.clone(), |this, input| {
                    this.child(
                        v_flex()
                            .gap_1()
                            .child(
                                Label::new(tr("share.guest_limit"))
                                    .text_xs()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(
                                Input::new(&input)
                                    .id(limit_id)
                                    .aria_label(tr("share.guest_limit")),
                            ),
                    )
                })
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new(cancel_id)
                            .small()
                            .ghost()
                            .label(tr("common.cancel"))
                            .on_click(cx.listener(move |this, _, _, cx| on_cancel(this, cx))),
                    )
                    .child(
                        Button::new(save_id)
                            .small()
                            .primary()
                            .label(tr("common.save"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                on_save(this, link_id, cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}

/// The pages of the panel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SharePage {
    #[default]
    Links,
    Publish,
}

/// Who may join through a new link.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Audience {
    /// Anyone who has it, up to a number of guests if one is given.
    #[default]
    Anyone,
    /// One guest, named by the person making it: an invitation.
    Named,
}

pub struct SharingPanel<B: Manage> {
    backend: Rc<B>,
    workspace: ItemId,
    resource: ItemId,
    links: Vec<LinkItem>,
    can_share: bool,
    page: SharePage,
    level: usize,
    audience: Audience,
    expiry: usize,
    /// The guest limit, invited guest's name, and optional password of a new
    /// link, made when the panel is first drawn.
    guest_limit: Option<Entity<InputState>>,
    invitee: Option<Entity<InputState>>,
    password: Option<Entity<InputState>>,
    edit: LinkEditState,
    /// The outcome of the last change on each page, and whether it failed.
    link_message: Option<(SharedString, bool)>,
    publish_message: Option<(SharedString, bool)>,
    /// Whether this account may publish the document.
    can_publish: bool,
    /// The address of the document's publication, if it is published.
    published: Option<String>,
    /// Whether search engines may list the publication: as the server
    /// reports it, or as chosen for the next publication.
    listed: bool,
    publishing: bool,
    /// The renderer of the client's plugins, which draws diagrams and
    /// formulas as images for the publication.
    renderer: Option<Arc<dyn crate::shared::preview::BlockRenderer>>,
}

impl<B: Manage> SharingPanel<B> {
    pub fn new(
        backend: Rc<B>,
        workspace: ItemId,
        resource: ItemId,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut panel = Self {
            backend,
            workspace,
            resource,
            links: Vec::new(),
            can_share: false,
            page: SharePage::Links,
            level: 0,
            audience: Audience::Anyone,
            expiry: 0,
            guest_limit: None,
            invitee: None,
            password: None,
            edit: LinkEditState::default(),
            link_message: None,
            publish_message: None,
            can_publish: false,
            published: None,
            listed: false,
            publishing: false,
            renderer: None,
        };
        panel.refresh(cx);
        panel
    }

    /// Draws diagrams and formulas with `renderer` when publishing.
    pub fn with_renderer(
        mut self,
        renderer: Option<Arc<dyn crate::shared::preview::BlockRenderer>>,
    ) -> Self {
        self.renderer = renderer;
        self
    }

    /// Whether the next publication allows search engines to list it.
    #[cfg(test)]
    pub fn listed(&self) -> bool {
        self.listed
    }

    /// Allows or forbids search engines to list the next publication.
    pub fn set_listed(&mut self, listed: bool, cx: &mut Context<Self>) {
        self.listed = listed;
        cx.notify();
    }

    #[cfg(test)]
    pub fn links(&self) -> &[LinkItem] {
        &self.links
    }

    /// The outcome of the last change on the page shown.
    #[cfg(test)]
    pub fn message(&self) -> Option<&str> {
        let message = match self.page {
            SharePage::Links => &self.link_message,
            SharePage::Publish => &self.publish_message,
        };
        message.as_ref().map(|(message, _)| message.as_ref())
    }

    /// Shows a page of the panel; publishing only where the account may.
    pub fn show_page(&mut self, page: SharePage, cx: &mut Context<Self>) {
        self.page = page;
        cx.notify();
    }

    #[cfg(test)]
    pub fn page(&self) -> SharePage {
        self.page
    }

    /// Chooses who may join through a new link.
    pub fn set_audience(&mut self, audience: Audience, cx: &mut Context<Self>) {
        self.audience = audience;
        cx.notify();
    }

    #[cfg(test)]
    pub fn published(&self) -> Option<&str> {
        self.published.as_deref()
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let resource = self.resource;
        let reply = self.backend.share_links(self.workspace);
        settle(self, cx, reply, move |this, result, cx| {
            if let Ok(links) = result {
                this.links = links
                    .links
                    .into_iter()
                    .filter(|link| link.resource == resource)
                    .collect();
                this.can_share = links.can_share;
            }
            cx.notify();
        });
        let reply = self.backend.can_publish(self.workspace, self.resource);
        settle(self, cx, reply, |this, result, cx| {
            this.can_publish = result.unwrap_or(false);
            cx.notify();
        });
        let reply = self.backend.publication(self.workspace, self.resource);
        settle(self, cx, reply, |this, result, cx| {
            if let Ok(state) = result
                && !this.publishing
            {
                this.listed = state.as_ref().is_some_and(|state| state.listed);
                this.published = state.map(|state| state.url);
            }
            cx.notify();
        });
    }

    /// Publishes the document as a plaintext web page, or withdraws it.
    fn publish(&mut self, withdraw: bool, cx: &mut Context<Self>) {
        self.publishing = true;
        cx.notify();
        let (workspace, resource) = (self.workspace, self.resource);
        if withdraw {
            let reply = self.backend.withdraw_publication(workspace, resource);
            settle(self, cx, reply, |this, result, cx| {
                this.publishing = false;
                match result {
                    Ok(()) => {
                        this.publish_message = Some((tr("share.withdrawn"), false));
                        this.published = None;
                    }
                    Err(error) => this.publish_message = Some((error.into(), true)),
                }
                cx.notify();
            });
        } else {
            // The draft is finished first, with diagrams drawn as images,
            // and the finished text is what the request signs.
            let draft = self.backend.publication_draft(workspace, resource);
            let backend = self.backend.clone();
            let renderer = self.renderer.clone();
            let listed = self.listed;
            let language = crate::i18n::current().tag().to_owned();
            let theme = crate::shared::appearance::Appearance::publication_theme_snapshot(cx);
            cx.spawn(async move |this, cx| {
                let draft = match draft.await {
                    Ok(draft) => draft,
                    Err(error) => {
                        this.update(cx, |this, cx| this.published_with(Err(error), &[], cx))
                            .ok();
                        return;
                    }
                };
                let finished = crate::shared::publish::prepare_with_theme(
                    draft.markdown,
                    renderer,
                    theme.plugin_theme,
                    theme.diagram_bg,
                    cx,
                )
                .await;
                let result = backend
                    .publish(
                        workspace,
                        resource,
                        Publish {
                            title: draft.title,
                            markdown: finished.markdown,
                            listed,
                            language,
                            theme: Some(theme.json),
                        },
                    )
                    .await;
                this.update(cx, |this, cx| {
                    this.published_with(result, &finished.kept, cx)
                })
                .ok();
            })
            .detach();
        }
    }

    /// Shows the outcome of a publication, naming the blocks that stayed as
    /// code.
    fn published_with(
        &mut self,
        result: Result<String, String>,
        kept: &[crate::shared::publish::KeptBlock],
        cx: &mut Context<Self>,
    ) {
        self.publishing = false;
        match result {
            Ok(url) => {
                cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                let mut message = tr("share.published").to_string();
                if !kept.is_empty() {
                    let blocks = kept
                        .iter()
                        .map(|block| {
                            tr_with(
                                "share.block_on_line",
                                &[
                                    ("language", &block.language),
                                    ("line", &block.line.to_string()),
                                ],
                            )
                            .to_string()
                        })
                        .collect::<Vec<_>>()
                        .join(&tr("share.list_separator"));
                    message.push(' ');
                    message.push_str(&tr_with("share.kept_as_code", &[("blocks", &blocks)]));
                }
                self.publish_message = Some((message.into(), false));
                self.published = Some(url);
            }
            Err(error) => self.publish_message = Some((error.into(), true)),
        }
        cx.notify();
    }

    /// Chooses how long a new link opens, by its index in the choices.
    pub fn set_expiry(&mut self, index: usize, cx: &mut Context<Self>) {
        self.expiry = index.min(EXPIRIES.len() - 1);
        cx.notify();
    }

    /// The settings of a new link from the fields, or the message saying
    /// what to correct.
    fn settings(&self, cx: &App) -> Result<LinkSettings, SharedString> {
        let text = |input: &Option<Entity<InputState>>| {
            input
                .as_ref()
                .map(|input| input.read(cx).value().trim().to_owned())
                .unwrap_or_default()
        };
        let invitee_name = match self.audience {
            Audience::Anyone => None,
            Audience::Named => match text(&self.invitee) {
                name if name.is_empty() => return Err(tr("share.invitee_required")),
                name => Some(name),
            },
        };
        let limit = text(&self.guest_limit);
        let guest_limit = if invitee_name.is_some() || limit.is_empty() {
            None
        } else {
            match limit.parse::<u32>() {
                Ok(limit) if (1..=MAX_GUESTS).contains(&limit) => Some(limit),
                _ => {
                    return Err(tr_with(
                        "share.guest_limit_invalid",
                        &[("max", &MAX_GUESTS.to_string())],
                    ));
                }
            }
        };
        let expires = EXPIRIES[self.expiry]
            .0
            .map(|days| super::super::text::now_millis() + days * 86_400_000);
        Ok(LinkSettings {
            expires,
            guest_limit,
            invitee_name,
            password: None,
        })
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.create_link(false, window, cx);
    }

    fn create_for_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.create_link(true, window, cx);
    }

    fn create_link(&mut self, for_agent: bool, window: &mut Window, cx: &mut Context<Self>) {
        let level = LEVELS[self.level].0;
        let mut settings = match self.settings(cx) {
            Ok(settings) => settings,
            Err(message) => {
                self.link_message = Some((message, true));
                cx.notify();
                return;
            }
        };
        if for_agent && settings.invitee_name.is_none() && settings.guest_limit.is_none() {
            settings.guest_limit = Some(1);
        }
        let password = self
            .password
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let password_protected = !password.is_empty();
        if password_protected {
            settings.password = Some(password);
        }
        for input in [&self.guest_limit, &self.invitee, &self.password]
            .into_iter()
            .flatten()
        {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        let reply =
            self.backend
                .create_share_link_with(self.workspace, self.resource, level, settings);
        settle(self, cx, reply, move |this, result, cx| {
            this.link_message = Some(match result {
                Ok((_, url)) => {
                    if let Some(url) = url {
                        let clipboard = if for_agent {
                            agent_share_prompt(&url, level, password_protected)
                        } else {
                            url
                        };
                        cx.write_to_clipboard(ClipboardItem::new_string(clipboard));
                        let key = if for_agent {
                            "share.agent_prompt_created"
                        } else {
                            "share.link_created"
                        };
                        (tr(key), false)
                    } else {
                        (tr("share.link_created"), false)
                    }
                }
                Err(error) => (error.into(), true),
            });
            this.refresh(cx);
        });
    }

    fn copy(&mut self, link: ItemId, cx: &mut Context<Self>) {
        let reply = self.backend.share_link_url(self.workspace, link);
        settle(self, cx, reply, |this, result, cx| {
            if let Ok(Some(url)) = result {
                cx.write_to_clipboard(ClipboardItem::new_string(url));
                this.link_message = Some((tr("share.link_copied"), false));
            }
            cx.notify();
        });
    }

    fn copy_agent_prompt(&mut self, link: ItemId, level: ShareLevel, cx: &mut Context<Self>) {
        let reply = self.backend.share_link_url(self.workspace, link);
        settle(self, cx, reply, move |this, result, cx| {
            if let Ok(Some(url)) = result {
                let prompt = agent_share_prompt(&url, level, false);
                cx.write_to_clipboard(ClipboardItem::new_string(prompt));
                this.link_message = Some((tr("share.agent_prompt_copied"), false));
            }
            cx.notify();
        });
    }

    fn confirm_publish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            protected_alert(false, move |alert, _, cx| {
                let this = this.clone();
                alert
                    .title(tr("share.publish_title"))
                    .description(safe_text(tr("share.publish_hint"), SafeTone::Muted, cx))
                    .confirm()
                    .ok_text(tr("share.publish"))
                    .on_ok(move |_, _, cx| {
                        this.update(cx, |this, cx| this.publish(false, cx)).ok();
                        true
                    })
            }),
        );
    }

    /// Asks before revoking a link: whoever has it loses access, and the
    /// link cannot be restored.
    fn confirm_revoke(&mut self, link: ItemId, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            alert_part(move |alert, _, _| {
                let this = this.clone();
                alert
                    .title(tr("share.revoke_title"))
                    .description(tr("share.revoke_hint"))
                    .confirm()
                    .ok_text(tr("share.revoke_link"))
                    .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                    .on_ok(move |_, _, cx| {
                        this.update(cx, |this, cx| this.revoke(link, cx)).ok();
                        true
                    })
            }),
        );
    }

    fn revoke(&mut self, link: ItemId, cx: &mut Context<Self>) {
        let reply = self.backend.revoke_share_link(self.workspace, link);
        settle(self, cx, reply, |this, result, cx| {
            this.link_message = Some(match result {
                Ok(()) => (tr("share.revoked"), false),
                Err(error) => (error.into(), true),
            });
            this.refresh(cx);
        });
    }

    fn start_edit_link(&mut self, link: &LinkItem, window: &mut Window, cx: &mut Context<Self>) {
        self.edit.start(link, window, cx);
        self.link_message = None;
        cx.notify();
    }

    fn save_edit_link(&mut self, link_id: ItemId, cx: &mut Context<Self>) {
        let Some(existing) = self.links.iter().find(|item| item.link == link_id).cloned() else {
            self.edit.link = None;
            cx.notify();
            return;
        };
        let (expires, guest_limit) = match self.edit.parse(&existing, cx) {
            Ok(values) => values,
            Err(message) => {
                self.link_message = Some((message, true));
                cx.notify();
                return;
            }
        };
        let reply = self
            .backend
            .change_share_link(self.workspace, link_id, expires, guest_limit);
        settle(self, cx, reply, |this, result, cx| match result {
            Ok(()) => {
                this.edit.link = None;
                this.link_message = Some((tr("share.link_updated"), false));
                this.refresh(cx);
            }
            Err(error) => {
                this.link_message = Some((error.into(), true));
                cx.notify();
            }
        });
    }
}

/// A line saying what a change did, or why it failed, beside its action.
fn status_line(
    id: &'static str,
    message: Option<(SharedString, bool)>,
    cx: &App,
) -> Option<AnyElement> {
    let (message, error) = message?;
    Some(crate::shared::install_ui::status_line(
        id, message, error, cx,
    ))
}

/// A label above the control it names.
fn field(label: SharedString, control: impl IntoElement) -> Div {
    v_flex()
        .gap_1()
        .child(Label::new(label).text_sm())
        .child(control)
}

impl<B: Manage> SharingPanel<B> {
    /// The links, each with what it allows, until when, and for how many
    /// guests, and its commands.
    fn render_links(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let now = super::super::text::now_millis();
        v_flex()
            .gap_2()
            .child(crate::shared::workbench::section_heading(
                "heading-share-links",
                tr("share.links"),
            ))
            .when(self.links.is_empty(), |this| {
                this.child(
                    Label::new(tr("share.no_links"))
                        .text_sm()
                        .text_color(theme.muted_foreground),
                )
            })
            .children(self.links.iter().enumerate().map(|(index, link)| {
                let id = link.link;
                let level = LEVELS
                    .iter()
                    .find(|(level, _)| *level == link.level)
                    .map_or_else(|| tr("share.shared"), |(_, label)| tr(label));
                let (title, details) = describe_link(link, level, now);
                let link_level = link.level;
                let copy = Button::new(("copy-link", index))
                    .small()
                    .outline()
                    .label(tr("share.copy_link"))
                    .disabled(!link.has_secret)
                    .when(!link.has_secret, |this| {
                        this.tooltip(tr("share.copy_unavailable"))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.copy(id, cx)));
                let copy_ai = Button::new(("copy-agent-prompt", index))
                    .small()
                    .outline()
                    .label(tr("share.copy_agent_prompt"))
                    .disabled(!link.has_secret)
                    .when(!link.has_secret, |this| {
                        this.tooltip(tr("share.copy_unavailable"))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.copy_agent_prompt(id, link_level, cx)
                    }));
                let is_editing = self.edit.link == Some(id);
                let link_for_edit = link.clone();
                let row = v_flex()
                    .id(("share-link", index))
                    .gap_1p5()
                    .py_1p5()
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .child(Label::new(title).text_sm().font_weight(FontWeight::MEDIUM))
                            .child(
                                Label::new(details)
                                    .text_xs()
                                    .text_color(theme.muted_foreground),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1p5()
                            .child(copy)
                            .child(copy_ai)
                            .when(self.can_share && !is_editing, |this| {
                                this.child(
                                    Button::new(("edit-link", index))
                                        .small()
                                        .ghost()
                                        .label(tr("common.edit"))
                                        .disabled(!self.backend.connected())
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.start_edit_link(&link_for_edit, window, cx)
                                        })),
                                )
                            })
                            .when(self.can_share, |this| {
                                this.child(
                                    Button::new(("revoke-link", index))
                                        .small()
                                        .ghost()
                                        .label(tr("share.revoke"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.confirm_revoke(id, window, cx)
                                        })),
                                )
                            }),
                    );
                v_flex().gap_1().child(row).when(is_editing, |this| {
                    this.child(self.edit.render_form(
                        "",
                        index,
                        link,
                        LinkEditActions {
                            on_expiry: |this: &mut Self, choice, cx| {
                                this.edit.expiry = choice;
                                cx.notify();
                            },
                            on_cancel: |this: &mut Self, cx| {
                                this.edit.link = None;
                                cx.notify();
                            },
                            on_save: Self::save_edit_link,
                        },
                        cx,
                    ))
                })
            }))
            .into_any_element()
    }

    /// A new link: what it allows, who may join through it, and until when.
    fn render_new_link(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let guest_limit = self
            .guest_limit
            .get_or_insert_with(|| {
                cx.new(|cx| InputState::new(window, cx).placeholder(tr("share.guest_limit_none")))
            })
            .clone();
        let invitee = self
            .invitee
            .get_or_insert_with(|| cx.new(|cx| InputState::new(window, cx)))
            .clone();
        let password = self
            .password
            .get_or_insert_with(|| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .masked(true)
                        .placeholder(tr("share.password_optional"))
                })
            })
            .clone();
        let inviting = self.audience == Audience::Named;
        let choices = |id: &'static str,
                       label: SharedString,
                       options: Vec<(SharedString, bool)>,
                       pick: fn(&mut Self, usize, &mut Context<Self>),
                       cx: &mut Context<Self>| {
            h_flex().child(
                crate::shared::workbench::segmented(id, label, cx).children(
                    options
                        .into_iter()
                        .enumerate()
                        .map(|(index, (option, selected))| {
                            crate::shared::workbench::segment(
                                (SharedString::from(format!("{id}-option")), index),
                                option,
                                selected,
                                cx,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| pick(this, index, cx)))
                        }),
                ),
            )
        };
        let levels = LEVELS
            .iter()
            .enumerate()
            .map(|(index, (_, label))| (tr(label), self.level == index))
            .collect();
        let audiences = [
            (tr("share.audience_anyone"), !inviting),
            (tr("share.audience_named"), inviting),
        ]
        .into();
        let expiries = EXPIRIES
            .iter()
            .enumerate()
            .map(|(index, (_, label))| (tr(label), self.expiry == index))
            .collect();
        v_flex()
            .gap_3()
            .child(crate::shared::workbench::section_heading(
                "heading-share-new-link",
                tr("share.new_link"),
            ))
            .child(field(
                tr("share.access"),
                choices(
                    "share-level",
                    tr("share.access"),
                    levels,
                    |this, index, cx| {
                        this.level = index;
                        cx.notify();
                    },
                    cx,
                ),
            ))
            .child(
                field(
                    tr("share.audience"),
                    choices(
                        "share-audience",
                        tr("share.audience"),
                        audiences,
                        |this, index, cx| {
                            let audience = if index == 1 {
                                Audience::Named
                            } else {
                                Audience::Anyone
                            };
                            this.set_audience(audience, cx)
                        },
                        cx,
                    ),
                )
                .map(|this| {
                    // The choice's own field, labelled, under it.
                    let detail = if inviting {
                        field(
                            tr("share.invitee"),
                            Input::new(&invitee)
                                .id("share-invitee")
                                .aria_label(tr("share.invitee")),
                        )
                        .child(
                            Label::new(tr("share.invitee_hint"))
                                .text_xs()
                                .text_color(muted),
                        )
                    } else {
                        field(
                            tr("share.guest_limit"),
                            Input::new(&guest_limit)
                                .id("share-guest-limit")
                                .aria_label(tr("share.guest_limit")),
                        )
                    };
                    this.child(div().pt_1().child(detail))
                }),
            )
            .child(field(
                tr("share.expires"),
                choices(
                    "share-expiry",
                    tr("share.expires"),
                    expiries,
                    |this, index, cx| this.set_expiry(index, cx),
                    cx,
                ),
            ))
            .child(
                field(
                    tr("share.password"),
                    Input::new(&password)
                        .id("share-password")
                        .aria_label(tr("share.password")),
                )
                .child(
                    Label::new(tr("share.password_hint"))
                        .text_xs()
                        .text_color(muted),
                ),
            )
            // What creating, copying, or revoking a link did, above the
            // action, on a line of its own.
            .children(status_line("share-message", self.link_message.clone(), cx))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("create-agent-link")
                            .outline()
                            .label(tr("share.create_for_agent"))
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.create_for_agent(window, cx)
                                }),
                            ),
                    )
                    .child(
                        Button::new("create-link")
                            .primary()
                            .label(if inviting {
                                tr("share.create_invitation")
                            } else {
                                tr("share.create_link")
                            })
                            .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
                    ),
            )
            .into_any_element()
    }

    /// Publishing the document: whether and where it is published, whether
    /// search engines may list it, and publishing or withdrawing it.
    fn render_publish(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let published = self.published.clone();
        v_flex()
            .gap_3()
            .child(
                Label::new(tr("share.publish_section_hint"))
                    .text_sm()
                    .text_color(muted),
            )
            .child(
                v_flex()
                    .id("publication-state")
                    .test_support()
                    .gap_1()
                    .child(
                        Label::new(if published.is_some() {
                            tr("share.is_published")
                        } else {
                            tr("share.not_published")
                        })
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD),
                    )
                    .when_some(published.clone(), |this, url| {
                        let copied = url.clone();
                        this.child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div().flex_1().min_w_0().text_sm().truncate().child(
                                        gpui_kit::component::link::Link::new("publication-url")
                                            .href(url.clone())
                                            .child(url),
                                    ),
                                )
                                .child(
                                    Button::new("copy-publication")
                                        .small()
                                        .outline()
                                        .label(tr("share.copy_address"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copied.clone(),
                                            ));
                                            this.publish_message =
                                                Some((tr("share.address_copied"), false));
                                            cx.notify();
                                        })),
                                ),
                        )
                    }),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        Checkbox::new("publish-listed")
                            .label(tr("share.allow_search_engines"))
                            .checked(self.listed)
                            .disabled(self.publishing)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.set_listed(*checked, cx)
                            })),
                    )
                    .child(
                        Label::new(tr("share.search_engines_hint"))
                            .text_xs()
                            .text_color(muted),
                    ),
            )
            .child(
                Label::new(tr_with(
                    "share.publish_theme",
                    &[(
                        "theme",
                        &crate::shared::appearance::Appearance::theme(cx).name(cx),
                    )],
                ))
                .text_xs()
                .text_color(muted),
            )
            .children(status_line(
                "publish-message",
                self.publish_message.clone(),
                cx,
            ))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .when(published.is_some(), |this| {
                        this.child(
                            Button::new("withdraw-publication")
                                .ghost()
                                .label(tr("share.withdraw"))
                                .disabled(self.publishing)
                                .on_click(cx.listener(|this, _, _, cx| this.publish(true, cx))),
                        )
                    })
                    .child(
                        Button::new("publish-document")
                            .primary()
                            .label(if published.is_some() {
                                tr("share.republish_ellipsis")
                            } else {
                                tr("share.publish_ellipsis")
                            })
                            .loading(self.publishing)
                            .disabled(self.publishing)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.confirm_publish(window, cx)),
                            ),
                    ),
            )
            .into_any_element()
    }
}

impl<B: Manage> Render for SharingPanel<B> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        // Publishing is a page of its own where the account may publish.
        let page = if self.can_publish {
            self.page
        } else {
            SharePage::Links
        };
        let tabs = self.can_publish.then(|| {
            let this = cx.entity().downgrade();
            TabBar::new("share-pages")
                .segmented()
                .w_full()
                .selected_index(match page {
                    SharePage::Links => 0,
                    SharePage::Publish => 1,
                })
                .on_click(move |index: &usize, _, cx| {
                    let page = if *index == 1 {
                        SharePage::Publish
                    } else {
                        SharePage::Links
                    };
                    this.update(cx, |this, cx| this.show_page(page, cx)).ok();
                })
                .child(Tab::new().flex_1().label(tr("share.tab_links")))
                .child(Tab::new().flex_1().label(tr("share.publish_section")))
        });
        let body = match page {
            SharePage::Links => v_flex()
                .gap_3()
                .child(
                    Label::new(tr("share.links_hint"))
                        .text_xs()
                        .text_color(muted),
                )
                .child(self.render_links(cx))
                // Without the right to share, the outcome of copying shows
                // under the links.
                .when(!self.can_share, |this| {
                    this.children(status_line("share-message", self.link_message.clone(), cx))
                })
                .when(self.can_share, |this| {
                    this.child(div().h_px().bg(cx.theme().border))
                        .child(self.render_new_link(window, cx))
                })
                .into_any_element(),
            SharePage::Publish => self.render_publish(cx),
        };
        v_flex()
            .id("share-panel")
            .themed(&panel_chain(false), cx)
            .test_support()
            .children(super::offline_notice(self.backend.connected(), cx))
            .w_full()
            .min_w_0()
            .gap_3()
            .children(tabs)
            .child(body)
    }
}

/// A link as the list shows it: what it allows, and for an invitation whom;
/// then until when it opens and for how many guests.
fn describe_link(link: &LinkItem, level: SharedString, now: u64) -> (SharedString, SharedString) {
    let title = match &link.invitee_name {
        Some(name) => format!(
            "{level} · {}",
            tr_with("share.invitation_for", &[("name", name)])
        ),
        None => level.to_string(),
    };
    let mut details: Vec<String> = Vec::new();
    details.push(match link.expires {
        Some(expires) if expires <= now => tr("share.expired").to_string(),
        Some(expires) => tr_with(
            "share.expires_at",
            &[("time", &super::super::text::format_time(expires))],
        )
        .to_string(),
        None => tr("share.no_expiry").to_string(),
    });
    if link.invitee_name.is_none() {
        details.push(match link.guest_limit {
            Some(limit) => crate::i18n::count("share.up_to_guests", limit as usize),
            None => tr("share.any_guests").to_string(),
        });
    }
    (title.into(), details.join(" · ").into())
}

/// Formats a ready-to-paste prompt carrying an E2EE share link and local
/// `refmd share` CLI instructions for an AI agent.
pub(crate) fn agent_share_prompt(url: &str, level: ShareLevel, password_protected: bool) -> String {
    let permission = match level {
        ShareLevel::View => "view (read-only)",
        ShareLevel::Comment => "comment (read + comment)",
        ShareLevel::Edit => "edit (read + comment + edit)",
    };
    let mut commands = format!("export REFMD_SHARE_LINK=\"{url}\"\n");
    if password_protected {
        commands.push_str("export REFMD_SHARE_PASSWORD=\"<password provided separately>\"\n");
    }
    commands.push_str(
        "refmd share info\n\
         refmd share read\n\
         refmd share comments\n",
    );
    if matches!(level, ShareLevel::Comment | ShareLevel::Edit) {
        commands.push_str("refmd share comment \"Your feedback\"\n");
    }
    if level == ShareLevel::Edit {
        commands.push_str(
            "refmd share edit --old \"exact text to replace\" --new \"replacement text\"\n",
        );
    }
    commands.push_str("# Or run a scoped MCP server over stdio:\nrefmd share mcp\n");

    format!(
        "You have temporary access to RefMD content via an end-to-end encrypted share link.\n\n\
         - Permission: {permission}\n\
         - Share link: {url}\n\n\
         Use the local `refmd` CLI to inspect and work with it (all encryption/decryption happens locally).\n\
         If `refmd` is not installed, obtain the signed `refmd-cli` archive for your platform from the official releases (https://github.com/refmdio/refmd/releases) and verify it against `SHA256SUMS` before running.\n\n\
         ```sh\n\
         {commands}\
         ```\n"
    )
}

#[cfg(test)]
mod prompt_tests {
    use super::agent_share_prompt;
    use crate::shared::manage::ShareLevel;

    #[test]
    fn agent_prompt_matches_link_permission_level() {
        let view = agent_share_prompt("https://refmd.example/s/ws/ln#sec", ShareLevel::View, false);
        assert!(view.contains("https://github.com/refmdio/refmd/releases"));
        assert!(view.contains("refmd share read"));
        assert!(view.contains("refmd share comments"));
        assert!(!view.contains("refmd share comment "));
        assert!(!view.contains("refmd share edit"));

        let edit = agent_share_prompt(
            "https://refmd.example/s/ws/ln#p.wrapped",
            ShareLevel::Edit,
            true,
        );
        assert!(edit.contains("REFMD_SHARE_PASSWORD"));
        assert!(edit.contains("refmd share comment"));
        assert!(edit.contains("refmd share edit --old"));
        assert!(edit.contains("refmd share mcp"));
    }
}
