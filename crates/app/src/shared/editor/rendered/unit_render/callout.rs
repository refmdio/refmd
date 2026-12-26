//! Callout block unit renderer (`> [!type]` with optional fold state and
//! embedded lists / fenced code blocks).

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::UnitRenderCtx;
use crate::shared::rendered::RenderedEditor;
use crate::shared::rendered_markdown::{ActiveBlockStyle, callout_body_lines, unit_typography};
use crate::shared::workbench::Hooks;

fn callout_appearance(kind: &str, cx: &App) -> (Hsla, Lucide, Pixels, Hsla) {
    let theme = cx.theme();
    let (accent, icon) = match kind {
        "tip" | "hint" | "important" => (theme.success, Lucide::Lightbulb),
        "warning" | "caution" | "attention" => (theme.warning, Lucide::TriangleAlert),
        "danger" | "error" | "bug" | "failure" | "fail" | "missing" => {
            (theme.danger, Lucide::CircleX)
        }
        "example" => (theme.accent_foreground, Lucide::List),
        "quote" | "cite" => (theme.muted_foreground, Lucide::Quote),
        "success" | "check" | "done" => (theme.success, Lucide::Check),
        "question" | "help" | "faq" => (theme.warning, Lucide::CircleQuestionMark),
        _ => (theme.primary, Lucide::Info),
    };
    (accent, icon, theme.radius, theme.foreground)
}

fn render_callout_code_box(
    copy_id: ElementId,
    code_text: String,
    mono: SharedString,
    code_bg: Hsla,
    fg: Hsla,
) -> Div {
    let copy_val = code_text.clone();
    div()
        .relative()
        .w_full()
        .pl_2p5()
        .pr_8()
        .py_1p5()
        .rounded(px(4.))
        .bg(code_bg)
        .child(
            div()
                .w_full()
                .font_family(mono)
                .text_xs()
                .line_height(rems(1.4))
                .text_color(fg)
                .child(code_text),
        )
        .child(
            div()
                .absolute()
                .top(px(4.))
                .right(px(4.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    gpui_kit::component::clipboard::Clipboard::new(copy_id)
                        .value(copy_val)
                        .accessibility_label(crate::i18n::tr("common.copy")),
                ),
        )
}

impl<B: Hooks> RenderedEditor<B> {
    pub(super) fn render_callout_unit(
        &self,
        kind: &str,
        title: &str,
        foldable: Option<bool>,
        ctx: &UnitRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (accent, icon, radius, fg) = callout_appearance(kind, cx);
        let default_collapsed = foldable == Some(false);
        let collapsed = self
            .callout_collapsed
            .get(&ctx.unit.range.start)
            .copied()
            .unwrap_or(default_collapsed);
        let start_offset = ctx.unit.range.start;
        let (fs, lh, _) = unit_typography(ActiveBlockStyle::Body);

        let header = h_flex()
            .w_full()
            .gap_2()
            .items_center()
            .text_size(fs)
            .line_height(lh)
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(accent)
            .child(gpui_kit::component::Icon::new(icon).size(px(15.)))
            .child(div().flex_1().min_w_0().child(title.to_owned()))
            .when(foldable.is_some(), |this| {
                this.child(
                    div()
                        .id(ElementId::NamedInteger(
                            "callout-fold".into(),
                            ctx.index as u64,
                        ))
                        .test_support()
                        .px_1()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .text_xs()
                        .hover(|s| s.bg(accent.opacity(0.15)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_callout_fold(start_offset, default_collapsed, cx);
                        }))
                        .child(
                            gpui_kit::component::Icon::new(if collapsed {
                                Lucide::ChevronRight
                            } else {
                                Lucide::ChevronDown
                            })
                            .size(px(13.)),
                        ),
                )
            });

        let mut card = v_flex()
            .id(ElementId::NamedInteger(
                "rendered-callout".into(),
                ctx.index as u64,
            ))
            .test_support()
            .w_full()
            .px_3()
            .py_2()
            .gap_1()
            .rounded(radius)
            .bg(accent.opacity(0.08))
            .border_l_4()
            .border_color(accent)
            .child(header);

        if !collapsed {
            card = self.append_callout_body(card, ctx, fs, lh, fg, cx);
        }

        div().w_full().py_1().child(card).into_any_element()
    }

    fn append_callout_body<E: ParentElement>(
        &self,
        mut card: E,
        ctx: &UnitRenderCtx<'_>,
        fs: Rems,
        lh: Rems,
        fg: Hsla,
        cx: &mut Context<Self>,
    ) -> E {
        let body_lines = callout_body_lines(ctx.source);
        let mono = cx.theme().mono_font_family.clone();
        let code_bg = cx.theme().muted.opacity(0.55);
        let mut in_fence = false;
        let mut code_buf: Vec<&str> = Vec::new();

        for (line_idx, body_line) in body_lines.into_iter().enumerate() {
            let trimmed = body_line.trim_start();
            if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
                if in_fence {
                    let code_text = code_buf.join("\n");
                    code_buf.clear();
                    in_fence = false;
                    card = card.child(render_callout_code_box(
                        ElementId::NamedInteger(
                            "callout-code-copy".into(),
                            ((ctx.index as u64) << 16) | (line_idx as u64),
                        ),
                        code_text,
                        mono.clone(),
                        code_bg,
                        fg,
                    ));
                } else {
                    in_fence = true;
                }
                continue;
            }
            if in_fence {
                code_buf.push(body_line);
                continue;
            }

            let line_id = ElementId::NamedInteger(
                "rendered-callout-line".into(),
                ((ctx.index as u64) << 16) | (line_idx as u64),
            );
            if let Some(rest) = trimmed
                .strip_prefix("- [ ] ")
                .or_else(|| trimmed.strip_prefix("- [x] "))
                .or_else(|| trimmed.strip_prefix("- [X] "))
            {
                let checked = !trimmed.starts_with("- [ ] ");
                card = card.child(
                    h_flex()
                        .w_full()
                        .pl_2()
                        .gap_1p5()
                        .items_start()
                        .text_size(fs)
                        .line_height(lh)
                        .text_color(fg)
                        .child(if checked { "☑" } else { "☐" })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(self.render_inline_for_unit(line_id, rest, checked, cx)),
                        ),
                );
            } else if let Some(rest) = trimmed
                .strip_prefix("- ")
                .or_else(|| trimmed.strip_prefix("* "))
                .or_else(|| trimmed.strip_prefix("+ "))
            {
                card = card.child(
                    h_flex()
                        .w_full()
                        .pl_2()
                        .gap_1p5()
                        .items_start()
                        .text_size(fs)
                        .line_height(lh)
                        .text_color(fg)
                        .child("•")
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(self.render_inline_for_unit(line_id, rest, false, cx)),
                        ),
                );
            } else {
                card = card.child(
                    div()
                        .w_full()
                        .min_h(lh)
                        .text_size(fs)
                        .line_height(lh)
                        .text_color(fg)
                        .when(!body_line.is_empty(), |this| {
                            this.child(self.render_inline_for_unit(line_id, body_line, false, cx))
                        }),
                );
            }
        }

        if in_fence && !code_buf.is_empty() {
            let code_text = code_buf.join("\n");
            card = card.child(render_callout_code_box(
                ElementId::NamedInteger("callout-code-copy-tail".into(), ctx.index as u64),
                code_text,
                mono,
                code_bg,
                fg,
            ));
        }

        card
    }
}
