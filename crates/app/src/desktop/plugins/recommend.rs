//! The plugins a workspace recommends to its members (F-EXT-6): changed in
//! the workspace's settings by members holding manage_workspace, from an
//! installed plugin or from an address, each pinned to its module's hash.

use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_engine::Id;
use refmd_protocol::authorization::RecommendedPlugin;
use refmd_protocol::wire::Hash;

use super::super::backend::{Backend, describe, now};
use crate::i18n::{tr, tr_with};

/// A module hash in hexadecimal.
pub fn hash_text(hash: &Hash) -> String {
    hash.0.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A module hash from its hexadecimal form.
pub fn parse_hash(text: &str) -> Option<Hash> {
    let text = text.trim();
    if text.len() != 96 {
        return None;
    }
    let mut bytes = [0u8; 48];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(index * 2..index * 2 + 2)?, 16).ok()?;
    }
    Some(Hash(bytes))
}

pub struct RecommendationsPanel {
    backend: Rc<Backend>,
    workspace: Id,
    recommended: Vec<RecommendedPlugin>,
    address: Entity<InputState>,
    hash: Entity<InputState>,
    message: Option<(SharedString, bool)>,
    downloading: bool,
}

impl RecommendationsPanel {
    pub fn new(
        backend: Rc<Backend>,
        workspace: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let address =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://example.com/plugin.wasm"));
        let hash =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("recommend.hash_placeholder")));
        let mut panel = Self {
            backend,
            workspace,
            recommended: Vec::new(),
            address,
            hash,
            message: None,
            downloading: false,
        };
        panel.refresh(cx);
        panel
    }

    pub fn recommended(&self) -> &[RecommendedPlugin] {
        &self.recommended
    }

    pub fn message(&self) -> Option<&str> {
        self.message.as_ref().map(|(message, _)| message.as_ref())
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.recommended = self.backend.engine().recommended_plugins(self.workspace);
        cx.notify();
    }

    fn save(&mut self, recommended: Vec<RecommendedPlugin>, cx: &mut Context<Self>) {
        let result =
            self.backend
                .engine()
                .set_recommended_plugins(self.workspace, recommended, now());
        self.message = Some(match result {
            Ok(()) => {
                self.backend.changed();
                (tr("recommend.saved"), false)
            }
            Err(error) => (describe(&error).into(), true),
        });
        self.refresh(cx);
    }

    fn add(&mut self, plugin: RecommendedPlugin, cx: &mut Context<Self>) {
        let mut recommended = self.recommended.clone();
        recommended.retain(|existing| existing.id != plugin.id);
        recommended.push(plugin);
        self.save(recommended, cx);
    }

    /// Recommends the module at an address: downloads it, checks it against
    /// the hash if one is given, and takes its identifier from its manifest.
    pub fn add_from_address(&mut self, cx: &mut Context<Self>) {
        let address = self.address.read(cx).value().trim().to_owned();
        let Some(url) = super::module_url(&address) else {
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
        let task = cx.background_spawn({
            let url = url.clone();
            async move { super::download(&url) }
        });
        cx.spawn(async move |this, cx| {
            let module = task.await;
            this.update(cx, |this, cx| {
                this.downloading = false;
                let checked = module.and_then(|module| {
                    let manifest = refmd_plugins::manifest::Manifest::from_module(&module)
                        .map_err(|error| error.message)?;
                    let hash = Hash(refmd_protocol::suite::hash::sha384(&[&module]));
                    if expected.is_some_and(|expected| expected != hash) {
                        return Err(tr("recommend.hash_differs").to_string());
                    }
                    Ok(RecommendedPlugin {
                        id: manifest.id.into_bytes(),
                        url: url.to_string().into_bytes(),
                        module: hash,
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

impl Render for RecommendationsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        // Installed plugins with an address, which can be recommended as
        // they are.
        let installable: Vec<RecommendedPlugin> = self
            .backend
            .plugins()
            .plugins()
            .into_iter()
            .filter_map(|plugin| {
                let source = plugin.record.source.clone()?;
                let hash = parse_hash(&plugin.hash)?;
                let id = plugin.manifest.id.clone().into_bytes();
                (!self.recommended.iter().any(|existing| existing.id == id)).then_some(
                    RecommendedPlugin {
                        id,
                        url: source.into_bytes(),
                        module: hash,
                    },
                )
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
                                    .child(
                                        Label::new(
                                            String::from_utf8_lossy(&plugin.id).into_owned(),
                                        )
                                        .text_sm(),
                                    )
                                    .child(
                                        Label::new(
                                            String::from_utf8_lossy(&plugin.url).into_owned(),
                                        )
                                        .text_xs()
                                        .text_color(muted),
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
                let name = String::from_utf8_lossy(&plugin.id).into_owned();
                Button::new(("recommend-installed", index))
                    .ghost()
                    .small()
                    .label(tr_with("recommend.recommend_named", &[("name", &name)]))
                    .on_click(cx.listener(move |this, _, _, cx| this.add(plugin.clone(), cx)))
            }))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div().flex_1().child(
                            Input::new(&self.address)
                                .id("recommend-address")
                                .aria_label(tr("plugins.address")),
                        ),
                    )
                    .child(
                        div().w(px(140.)).child(
                            Input::new(&self.hash)
                                .id("recommend-hash")
                                .aria_label(tr("recommend.hash")),
                        ),
                    )
                    .child(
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
    use super::{hash_text, parse_hash};
    use refmd_protocol::wire::Hash;

    #[test]
    fn hashes_round_trip() {
        let hash = Hash([0xab; 48]);
        assert_eq!(parse_hash(&hash_text(&hash)), Some(hash));
        assert_eq!(parse_hash("abc"), None);
    }
}
