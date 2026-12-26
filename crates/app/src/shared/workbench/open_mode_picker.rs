//! Visual 3-card radio selector for choosing the default editing mode during
//! first-time account setup (shared by Desktop and Web).

use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::shared::layout::OpenMode;
use crate::shared::theme_parts::PINNED_MONO;

/// The three editing modes offered during onboarding (Reading/View mode stays
/// available in Settings and the tab switcher).
const CHOICES: [(OpenMode, &str, &str, &str); 3] = [
    (
        OpenMode::Rendered,
        "setup-mode-rendered",
        "tabs.mode_rendered",
        "sign_in.mode_rendered_desc",
    ),
    (
        OpenMode::Plain,
        "setup-mode-plain",
        "tabs.mode_source",
        "sign_in.mode_plain_desc",
    ),
    (
        OpenMode::Split,
        "setup-mode-split",
        "tabs.split_view",
        "sign_in.mode_split_desc",
    ),
];

/// Renders the horizontal 3-card default editing mode selector.
pub fn open_mode_picker<F>(selected: OpenMode, on_select: F, cx: &App) -> AnyElement
where
    F: Fn(OpenMode, &mut Window, &mut App) + Clone + 'static,
{
    let mut row = h_flex()
        .id("setup-open-mode-group")
        .test_support()
        .role(Role::RadioGroup)
        .aria_label(tr("sign_in.setup_mode_label"))
        .gap_2()
        .w_full()
        .items_stretch();

    for (mode, id, title_key, desc_key) in CHOICES {
        let is_selected = selected == mode;
        let title = tr(title_key);
        let desc = tr(desc_key);
        let on_select = on_select.clone();
        let primary = cx.theme().primary;
        let border = cx.theme().border;
        let muted_fg = cx.theme().muted_foreground;
        let bg = cx.theme().background;
        let hover_bg = cx.theme().muted.opacity(0.35);

        let card = v_flex()
            .id(id)
            .test_support()
            .role(Role::Button)
            .aria_selected(is_selected)
            .aria_label(title.clone())
            .flex_1()
            .min_w_0()
            .p_2p5()
            .gap_2()
            .rounded(cx.theme().radius)
            .cursor_pointer()
            .when(is_selected, |el| {
                el.border_2()
                    .border_color(primary)
                    .bg(primary.opacity(0.06))
            })
            .when(!is_selected, |el| {
                el.border_1()
                    .border_color(border)
                    .bg(bg)
                    .hover(move |s| s.border_color(muted_fg.opacity(0.5)).bg(hover_bg))
            })
            .on_click(move |_, window, cx| {
                on_select(mode, window, cx);
            })
            .child(mini_wireframe(mode, is_selected, cx))
            .child(
                v_flex()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_1()
                            .child(
                                Label::new(title)
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD),
                            )
                            .when(is_selected, |r| {
                                r.child(
                                    Icon::new(IconName::Check).size(px(12.)).text_color(primary),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .line_height(rems(1.05))
                            .text_color(muted_fg)
                            .child(desc),
                    ),
            );

        row = row.child(card);
    }

    row.into_any_element()
}

/// Compact theme-aware wireframe illustration of each editing mode.
fn mini_wireframe(mode: OpenMode, selected: bool, cx: &App) -> AnyElement {
    let canvas_bg = cx.theme().muted.opacity(0.45);
    let border = cx.theme().border;
    let fg = cx.theme().foreground;
    let muted = cx.theme().muted_foreground;
    let accent = if selected {
        cx.theme().primary
    } else {
        cx.theme().muted_foreground
    };

    let frame = div()
        .w_full()
        .h(px(46.))
        .p_1p5()
        .rounded(px(4.))
        .bg(canvas_bg)
        .border_1()
        .border_color(border.opacity(0.7))
        .overflow_hidden();

    match mode {
        OpenMode::Rendered => frame
            .child(
                v_flex()
                    .gap_1()
                    .child(div().h(px(5.)).w(px(44.)).rounded_sm().bg(fg.opacity(0.75)))
                    .child(
                        div()
                            .px_1()
                            .rounded(px(2.))
                            .bg(accent.opacity(0.14))
                            .font_family(PINNED_MONO)
                            .text_size(px(8.))
                            .line_height(px(11.))
                            .text_color(accent)
                            .child("**bold**"),
                    )
                    .child(
                        div()
                            .h(px(3.))
                            .w(px(56.))
                            .rounded_sm()
                            .bg(muted.opacity(0.5)),
                    ),
            )
            .into_any_element(),
        OpenMode::Plain | OpenMode::View => frame
            .child(
                v_flex()
                    .gap_0p5()
                    .font_family(PINNED_MONO)
                    .text_size(px(8.))
                    .line_height(px(10.))
                    .text_color(muted)
                    .child(div().text_color(accent).child("# Heading"))
                    .child("- item")
                    .child("**bold**"),
            )
            .into_any_element(),
        OpenMode::Split => frame
            .child(
                h_flex()
                    .size_full()
                    .gap_1()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .font_family(PINNED_MONO)
                            .text_size(px(7.5))
                            .line_height(px(10.))
                            .text_color(muted)
                            .child(div().text_color(accent).child("# H1"))
                            .child("- text"),
                    )
                    .child(div().w(px(1.)).h_full().bg(border))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .pt(px(2.))
                            .child(div().h(px(5.)).w(px(24.)).rounded_sm().bg(fg.opacity(0.75)))
                            .child(
                                div()
                                    .h(px(3.))
                                    .w(px(30.))
                                    .rounded_sm()
                                    .bg(muted.opacity(0.55)),
                            )
                            .child(
                                div()
                                    .h(px(3.))
                                    .w(px(22.))
                                    .rounded_sm()
                                    .bg(muted.opacity(0.4)),
                            ),
                    ),
            )
            .into_any_element(),
    }
}
