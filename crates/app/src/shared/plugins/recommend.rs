//! The plugins a workspace recommends to its members (F-EXT-6): changed in
//! the workspace's settings by members holding manage_workspace, from an
//! installed plugin or from an address, each pinned to its module's hash.

use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::manager::{hash_hex, module_url};
use super::panel::PluginAdmin;
use crate::i18n::{tr, tr_with};
use crate::shared::ItemId;
use crate::shared::backend::settle;
use crate::shared::manage::Manage;

/// A plugin a workspace recommends: its identifier, the address of its
/// module, and the module's SHA-384 hash in hexadecimal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recommendation {
    pub id: String,
    pub url: String,
    pub hash: String,
}

/// A module hash in its canonical form: 96 lowercase hexadecimal digits.
pub fn parse_hash(text: &str) -> Option<String> {
    let text = text.trim().to_ascii_lowercase();
    (text.len() == 96 && text.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(text)
}

pub struct RecommendationsPanel<B: Manage> {
    backend: Rc<B>,
    /// The client's plugins, which can be recommended as installed and
    /// download modules from addresses.
    admin: Option<Rc<dyn PluginAdmin>>,
    workspace: ItemId,
    recommended: Vec<Recommendation>,
    address: Entity<InputState>,
    hash: Entity<InputState>,
    message: Option<(SharedString, bool)>,
    downloading: bool,
    _subscriptions: Vec<Subscription>,
}

impl<B: Manage> RecommendationsPanel<B> {
    pub fn new(
        backend: Rc<B>,
        admin: Option<Rc<dyn PluginAdmin>>,
        workspace: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let address =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://example.com/plugin.wasm"));
        let hash =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("recommend.hash_placeholder")));
        // Enter in either field recommends, as the button does.
        let subscriptions = [&address, &hash]
            .into_iter()
            .map(|input| {
                cx.subscribe_in(input, window, |this, _, event, _, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        this.add_from_address(cx);
                    }
                })
            })
            .collect();
        let mut panel = Self {
            backend,
            admin,
            workspace,
            recommended: Vec::new(),
            address,
            hash,
            message: None,
            downloading: false,
            _subscriptions: subscriptions,
        };
        panel.refresh(cx);
        panel
    }

    pub fn recommended(&self) -> &[Recommendation] {
        &self.recommended
    }

    pub fn message(&self) -> Option<&str> {
        self.message.as_ref().map(|(message, _)| message.as_ref())
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.recommended_plugins(self.workspace);
        settle(self, cx, reply, |this, result, cx| {
            this.recommended = result.unwrap_or_default();
            cx.notify();
        });
    }

    fn save(&mut self, recommended: Vec<Recommendation>, cx: &mut Context<Self>) {
        let reply = self
            .backend
            .set_recommended_plugins(self.workspace, recommended);
        settle(self, cx, reply, |this, result, cx| {
            this.message = Some(match result {
                Ok(()) => (tr("recommend.saved"), false),
                Err(error) => (error.into(), true),
            });
            this.refresh(cx);
        });
    }

    fn add(&mut self, plugin: Recommendation, cx: &mut Context<Self>) {
        let mut recommended = self.recommended.clone();
        recommended.retain(|existing| existing.id != plugin.id);
        recommended.push(plugin);
        self.save(recommended, cx);
    }

    /// Recommends the module at an address: downloads it, checks it against
    /// the hash if one is given, and takes its identifier from its manifest.
    pub fn add_from_address(&mut self, cx: &mut Context<Self>) {
        let address = self.address.read(cx).value().trim().to_owned();
        let Some(admin) = self.admin.clone() else {
            return;
        };
        let Some(url) = module_url(&address) else {
            self.message = Some((tr("plugins.enter_address"), true));
            cx.notify();
            return;
        };
        let hash_text = self.hash.read(cx).value().trim().to_owned();
        let expected = if hash_text.is_empty() {
            None
        } else {
            match parse_hash(&hash_text) {
                Some(hash) => Some(hash),
                None => {
                    self.message = Some((tr("recommend.bad_hash"), true));
                    cx.notify();
                    return;
                }
            }
        };
        self.downloading = true;
        cx.notify();
        let task = admin.download(url.clone(), cx);
        cx.spawn(async move |this, cx| {
            let module = task.await;
            this.update(cx, |this, cx| {
                this.downloading = false;
                let checked = module.and_then(|module| {
                    let manifest = refmd_plugins::manifest::Manifest::from_module(&module)
                        .map_err(|error| error.message)?;
                    let hash = hash_hex(&module);
                    if expected.is_some_and(|expected| expected != hash) {
                        return Err(tr("recommend.hash_differs").to_string());
                    }
                    Ok(Recommendation {
                        id: manifest.id,
                        url: url.to_string(),
                        hash,
                    })
                });
                match checked {
                    Ok(plugin) => this.add(plugin, cx),
                    Err(error) => {
                        this.message = Some((error.into(), true));
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }
}

impl<B: Manage> Render for RecommendationsPanel<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        // Installed plugins with an address, which can be recommended as
        // they are.
        let installable: Vec<Recommendation> = self
            .admin
            .as_ref()
            .map(|admin| admin.registry().plugins())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|plugin| {
                let url = plugin.record.source.clone()?;
                let hash = parse_hash(&plugin.hash)?;
                let id = plugin.manifest.id.clone();
                (!self.recommended.iter().any(|existing| existing.id == id))
                    .then_some(Recommendation { id, url, hash })
            })
            .collect();
        v_flex()
            .id("recommended-plugins")
            .test_support()
            .gap_2()
            .child(
                crate::shared::workbench::section_heading(
                    "heading-recommend-title",
                    tr("recommend.title"),
                )
                .text_sm(),
            )
            .child(Label::new(tr("recommend.hint")).text_xs().text_color(muted))
            .children(
                self.recommended
                    .clone()
                    .into_iter()
                    .enumerate()
                    .map(|(index, plugin)| {
                        let id = plugin.id.clone();
                        h_flex()
                            .gap_2()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Label::new(plugin.id.clone()).text_sm())
                                    .child(
                                        Label::new(plugin.url.clone()).text_xs().text_color(muted),
                                    ),
                            )
                            .child(
                                Button::new(("remove-recommended", index))
                                    .ghost()
                                    .small()
                                    .label(tr("common.remove"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let mut recommended = this.recommended.clone();
                                        recommended.retain(|existing| existing.id != id);
                                        this.save(recommended, cx);
                                    })),
                            )
                    }),
            )
            .children(installable.into_iter().enumerate().map(|(index, plugin)| {
                let name = plugin.id.clone();
                Button::new(("recommend-installed", index))
                    .ghost()
                    .small()
                    .label(tr_with("recommend.recommend_named", &[("name", &name)]))
                    .on_click(cx.listener(move |this, _, _, cx| this.add(plugin.clone(), cx)))
            }))
            // The address and the hash are long: each field takes the
            // sheet's width, labelled, so that neither is cut off.
            .child(
                v_flex()
                    .gap_1()
                    .child(Label::new(tr("plugins.address")).text_sm())
                    .child(
                        Input::new(&self.address)
                            .id("recommend-address")
                            .aria_label(tr("plugins.address")),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(Label::new(tr("recommend.hash")).text_sm())
                    .child(
                        Input::new(&self.hash)
                            .id("recommend-hash")
                            .aria_label(tr("recommend.hash")),
                    ),
            )
            .child(
                h_flex().justify_end().child(
                    Button::new("add-recommended")
                        .small()
                        .label(tr("recommend.recommend"))
                        .loading(self.downloading)
                        .disabled(self.downloading)
                        .on_click(cx.listener(|this, _, _, cx| this.add_from_address(cx))),
                ),
            )
            .when_some(self.message.clone(), |this, (message, error)| {
                this.child(
                    Label::new(message)
                        .text_sm()
                        .when(error, |label| label.text_color(cx.theme().danger)),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::parse_hash;

    #[test]
    fn hashes_are_96_hexadecimal_digits() {
        let hash = "AB".repeat(48);
        assert_eq!(parse_hash(&hash), Some("ab".repeat(48)));
        assert_eq!(parse_hash("abc"), None);
        assert_eq!(parse_hash(&"zz".repeat(48)), None);
    }
}
