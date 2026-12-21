use std::rc::Rc;

use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::shared::appearance::{Appearance, ThemeChoice};
use crate::shared::theme_parts::dialog_part;

#[derive(Clone, Copy)]
struct PreviewPalette {
    bg: Hsla,
    sidebar: Hsla,
    border: Hsla,
    fg: Hsla,
    muted: Hsla,
    primary: Hsla,
    tab_bar: Hsla,
}

impl PreviewPalette {
    fn from_config(config: &gpui_kit::component::ThemeConfig) -> Self {
        let mut theme = gpui_kit::component::Theme::default();
        theme.apply_config(&Rc::new(config.clone()));
        Self {
            bg: theme.colors.background,
            sidebar: theme.colors.sidebar,
            border: theme.colors.border,
            fg: theme.colors.foreground,
            muted: theme.colors.muted_foreground,
            primary: theme.colors.primary,
            tab_bar: theme.colors.tab_bar,
        }
    }

    fn default_palette(dark: bool) -> Self {
        let colors = if dark {
            gpui_kit::component::ThemeColor::dark()
        } else {
            gpui_kit::component::ThemeColor::light()
        };
        Self {
            bg: colors.background,
            sidebar: colors.sidebar,
            border: colors.border,
            fg: colors.foreground,
            muted: colors.muted_foreground,
            primary: colors.primary,
            tab_bar: colors.tab_bar,
        }
    }
}

#[derive(Clone)]
struct ThemeCardEntry {
    choice: ThemeChoice,
    name: SharedString,
    author: SharedString,
    installed: bool,
    palette: PreviewPalette,
}

fn build_theme_cards(dark: bool, cx: &App) -> Vec<ThemeCardEntry> {
    let mut cards = Vec::new();
    let built_in = tr("theme.built_in");
    cards.push(ThemeCardEntry {
        choice: ThemeChoice::Default,
        name: tr("theme.default"),
        author: built_in.clone(),
        installed: false,
        palette: PreviewPalette::default_palette(dark),
    });
    let hc = crate::shared::theme_builtin::high_contrast();
    let hc_cfg = hc
        .themes
        .iter()
        .find(|t| t.mode.is_dark() == dark)
        .or_else(|| hc.themes.first());
    if let Some(cfg) = hc_cfg {
        cards.push(ThemeCardEntry {
            choice: ThemeChoice::HighContrast,
            name: tr("theme.high_contrast"),
            author: built_in.clone(),
            installed: false,
            palette: PreviewPalette::from_config(cfg),
        });
    }
    let fallback = PreviewPalette::default_palette(dark);
    for item in Appearance::installed(cx) {
        let palette = if Appearance::theme(cx) == ThemeChoice::Installed(item.id.clone()) {
            let colors = &cx.theme().colors;
            PreviewPalette {
                bg: colors.background,
                sidebar: colors.sidebar,
                border: colors.border,
                fg: colors.foreground,
                muted: colors.muted_foreground,
                primary: colors.primary,
                tab_bar: colors.tab_bar,
            }
        } else {
            fallback
        };
        cards.push(ThemeCardEntry {
            choice: ThemeChoice::Installed(item.id),
            name: item.name.into(),
            author: item
                .author
                .map(SharedString::from)
                .unwrap_or_else(|| item.version.into()),
            installed: true,
            palette,
        });
    }
    for published in crate::shared::theme_builtin::published() {
        let cfg = if dark {
            &published.dark
        } else {
            &published.light
        };
        cards.push(ThemeCardEntry {
            choice: ThemeChoice::Published(published.slug.clone()),
            name: published.name.clone().into(),
            author: published
                .author
                .clone()
                .map(SharedString::from)
                .unwrap_or_else(|| built_in.clone()),
            installed: false,
            palette: PreviewPalette::from_config(cfg),
        });
    }
    cards
}

/// Renders a live miniature editor preview using a theme's resolved palette.
fn render_mini_preview(p: PreviewPalette) -> impl IntoElement {
    h_flex()
        .w_full()
        .h(px(108.))
        .overflow_hidden()
        .bg(p.bg)
        .border_b_1()
        .border_color(p.border)
        .child(
            v_flex()
                .w(px(52.))
                .h_full()
                .flex_none()
                .bg(p.sidebar)
                .border_r_1()
                .border_color(p.border)
                .p_2()
                .gap_1p5()
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .child(div().size(px(5.)).rounded_full().bg(p.muted.opacity(0.5)))
                        .child(
                            div()
                                .w(px(22.))
                                .h(px(4.))
                                .rounded_xs()
                                .bg(p.muted.opacity(0.4)),
                        ),
                )
                .child(
                    h_flex()
                        .mt_1()
                        .px_1()
                        .py_0p5()
                        .rounded_xs()
                        .bg(p.primary.opacity(0.22))
                        .child(div().w(px(26.)).h(px(4.)).rounded_xs().bg(p.primary)),
                )
                .child(
                    div()
                        .w(px(30.))
                        .h(px(3.5))
                        .rounded_xs()
                        .bg(p.muted.opacity(0.35)),
                )
                .child(
                    div()
                        .w(px(24.))
                        .h(px(3.5))
                        .rounded_xs()
                        .bg(p.muted.opacity(0.35)),
                )
                .child(
                    div()
                        .w(px(28.))
                        .h(px(3.5))
                        .rounded_xs()
                        .bg(p.muted.opacity(0.35)),
                ),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(
                    h_flex()
                        .w_full()
                        .h(px(18.))
                        .px_1p5()
                        .gap_1()
                        .items_center()
                        .bg(p.tab_bar)
                        .border_b_1()
                        .border_color(p.border)
                        .child(
                            div().px_1p5().py_0p5().rounded_xs().bg(p.bg).child(
                                div()
                                    .w(px(22.))
                                    .h(px(3.5))
                                    .rounded_xs()
                                    .bg(p.fg.opacity(0.75)),
                            ),
                        )
                        .child(
                            div()
                                .w(px(18.))
                                .h(px(3.5))
                                .rounded_xs()
                                .bg(p.muted.opacity(0.4)),
                        ),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .p_2p5()
                        .gap_1p5()
                        .child(
                            div()
                                .w(px(58.))
                                .h(px(6.))
                                .rounded_xs()
                                .bg(p.fg.opacity(0.85)),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(3.5))
                                .rounded_xs()
                                .bg(p.muted.opacity(0.45)),
                        )
                        .child(
                            div()
                                .w(px(82.))
                                .h(px(3.5))
                                .rounded_xs()
                                .bg(p.muted.opacity(0.45)),
                        )
                        .child(
                            div()
                                .w(px(66.))
                                .h(px(3.5))
                                .rounded_xs()
                                .bg(p.muted.opacity(0.35)),
                        )
                        .child(
                            h_flex()
                                .mt_1()
                                .gap_1p5()
                                .child(div().w(px(26.)).h(px(7.)).rounded_full().bg(p.primary))
                                .child(div().w(px(20.)).h(px(7.)).rounded_full().bg(p.border)),
                        ),
                ),
        )
}

struct ThemeBrowserDialog {
    search: Entity<InputState>,
    only_installed: bool,
    dark: bool,
    cards: Vec<ThemeCardEntry>,
    _sub: Subscription,
}

impl ThemeBrowserDialog {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("theme.search_placeholder")));
        let _sub = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let dark = cx.theme().is_dark();
        let cards = build_theme_cards(dark, cx);
        Self {
            search,
            only_installed: false,
            dark,
            cards,
            _sub,
        }
    }
}

impl Render for ThemeBrowserDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dark = cx.theme().is_dark();
        if dark != self.dark {
            self.dark = dark;
            self.cards = build_theme_cards(dark, cx);
        }
        let active = Appearance::theme(cx);
        let query = self.search.read(cx).value().trim().to_lowercase();
        let filtered: Vec<ThemeCardEntry> = self
            .cards
            .iter()
            .filter(|card| !self.only_installed || card.installed)
            .filter(|card| {
                query.is_empty()
                    || card.name.to_lowercase().contains(&query)
                    || card.author.to_lowercase().contains(&query)
            })
            .cloned()
            .collect();

        let border = cx.theme().border;
        let primary = cx.theme().primary;
        let muted = cx.theme().muted_foreground;
        let radius = cx.theme().radius;

        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.search)
                                .small()
                                .aria_label(tr("theme.search_placeholder")),
                        ),
                    )
                    .child(
                        Button::new("theme-filter-all")
                            .small()
                            .selected(!self.only_installed)
                            .aria_selected(!self.only_installed)
                            .label(tr("theme.filter_all"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.only_installed = false;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("theme-filter-installed")
                            .small()
                            .selected(self.only_installed)
                            .aria_selected(self.only_installed)
                            .label(tr("theme.filter_installed"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.only_installed = true;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .id("theme-browser-grid")
                    .max_h(px(440.))
                    .overflow_y_scroll()
                    .pr_1()
                    .when(filtered.is_empty(), |this| {
                        this.child(
                            div()
                                .py_8()
                                .text_center()
                                .text_sm()
                                .text_color(muted)
                                .child(tr("theme.no_matches")),
                        )
                    })
                    .when(!filtered.is_empty(), |this| {
                        this.child(div().grid().grid_cols(3).gap_3().children(
                            filtered.into_iter().enumerate().map(|(i, card)| {
                                let is_active = card.choice == active;
                                let choice = card.choice.clone();
                                v_flex()
                                    .id(ElementId::NamedInteger("theme-card".into(), i as u64))
                                    .rounded(radius)
                                    .overflow_hidden()
                                    .border_1()
                                    .border_color(if is_active { primary } else { border })
                                    .bg(cx.theme().background)
                                    .cursor_pointer()
                                    .on_click(move |_, window, cx| {
                                        Appearance::choose_theme(choice.clone(), Some(window), cx);
                                    })
                                    .child(render_mini_preview(card.palette))
                                    .child(
                                        v_flex()
                                            .p_2p5()
                                            .gap_1()
                                            .child(
                                                h_flex()
                                                    .gap_1p5()
                                                    .items_center()
                                                    .justify_between()
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .text_sm()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .truncate()
                                                            .child(card.name),
                                                    )
                                                    .when(is_active, |row| {
                                                        row.child(
                                                            div()
                                                                .flex_none()
                                                                .px_1p5()
                                                                .py_0p5()
                                                                .rounded_full()
                                                                .bg(primary.opacity(0.15))
                                                                .text_color(primary)
                                                                .text_xs()
                                                                .child(tr("theme.in_use")),
                                                        )
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .truncate()
                                                    .child(card.author),
                                            ),
                                    )
                            }),
                        ))
                    }),
            )
            .child(
                h_flex().pt_1().justify_end().child(
                    Button::new("theme-browser-close")
                        .small()
                        .label(tr("common.close"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
    }
}

pub(super) fn open_theme_browser_dialog(window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| ThemeBrowserDialog::new(window, cx));
    let width = cx.theme().font_size * 52.;
    window.open_dialog(
        cx,
        dialog_part(move |dialog, window, _| {
            let width = width.min(window.viewport_size().width - px(48.));
            dialog
                .title(tr("theme.browser_title"))
                .w(width)
                .centered()
                .on_ok(|_, _, _| false)
                .child(view.clone())
        }),
    );
}
