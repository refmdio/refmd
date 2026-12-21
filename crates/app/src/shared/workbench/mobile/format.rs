//! Mobile keyboard Markdown formatting toolbar and text editing helpers.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::input::{Redo, Undo};
use gpui_kit::component::{Icon, h_flex};

use super::super::*;
use super::mobile_icon_button;
use crate::shared::commands::Command;
use crate::shared::layout::Mode;
use crate::shared::text_input::TextInput;

/// Markdown formatting operations offered in the mobile keyboard toolbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::shared::workbench) enum MarkdownFormat {
    Undo,
    Redo,
    Bold,
    Italic,
    Strikethrough,
    InlineCode,
    Heading,
    WikiLink,
    Checklist,
    BulletList,
    NumberedList,
    Quote,
    Indent,
    Outdent,
    CommandPalette,
    HideKeyboard,
}

impl<B: Hooks> Workbench<B> {
    /// Whether the active tab is an editable Markdown document in an editing
    /// mode (Source or Rendered), so the mobile keyboard toolbar applies.
    pub(super) fn can_format_active(&self, cx: &App) -> bool {
        let Some(open) = self.active_tab() else {
            return false;
        };
        if open.kind.is_some() && !open.as_text {
            return false;
        }
        matches!(self.mode(), Some(Mode::Source | Mode::Rendered))
            && open.editor.read(cx).editable()
    }

    /// 52px mobile keyboard formatting toolbar with a scrollable raised pill of
    /// 44x44px touch buttons (22px icons) and a pinned keyboard-dismiss button.
    pub(super) fn render_mobile_editor_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let tool = |id: &'static str, icon: Lucide, label: SharedString, fmt: MarkdownFormat| {
            mobile_icon_button(id, Icon::new(icon), px(22.), px(44.))
                .flex_none()
                .tooltip(label.clone())
                .accessibility_label(label)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.apply_mobile_format(fmt, window, cx);
                }))
        };

        h_flex()
            .id("mobile-editor-toolbar")
            .role(Role::Toolbar)
            .aria_label(tr("mobile.editor_toolbar"))
            .test_support()
            .w_full()
            .h(px(52.))
            .px_2()
            .gap_2()
            .flex_none()
            .items_center()
            .bg(theme.background)
            .child(
                h_flex()
                    .id("mobile-editor-toolbar-list")
                    .flex_1()
                    .min_w_0()
                    .h(px(44.))
                    .px_1()
                    .rounded(px(22.))
                    .bg(theme.sidebar)
                    .border_1()
                    .border_color(theme.border)
                    .shadow_sm()
                    .overflow_x_scroll()
                    .items_center()
                    .child(tool(
                        "mobile-fmt-undo",
                        Lucide::Undo2,
                        tr("mobile.fmt_undo"),
                        MarkdownFormat::Undo,
                    ))
                    .child(tool(
                        "mobile-fmt-redo",
                        Lucide::Redo2,
                        tr("mobile.fmt_redo"),
                        MarkdownFormat::Redo,
                    ))
                    .child(tool(
                        "mobile-fmt-bold",
                        Lucide::Bold,
                        tr("mobile.fmt_bold"),
                        MarkdownFormat::Bold,
                    ))
                    .child(tool(
                        "mobile-fmt-italic",
                        Lucide::Italic,
                        tr("mobile.fmt_italic"),
                        MarkdownFormat::Italic,
                    ))
                    .child(tool(
                        "mobile-fmt-strike",
                        Lucide::Strikethrough,
                        tr("mobile.fmt_strike"),
                        MarkdownFormat::Strikethrough,
                    ))
                    .child(tool(
                        "mobile-fmt-code",
                        Lucide::Code,
                        tr("mobile.fmt_code"),
                        MarkdownFormat::InlineCode,
                    ))
                    .child(tool(
                        "mobile-fmt-heading",
                        Lucide::Heading,
                        tr("mobile.fmt_heading"),
                        MarkdownFormat::Heading,
                    ))
                    .child(tool(
                        "mobile-fmt-link",
                        Lucide::Link,
                        tr("mobile.fmt_link"),
                        MarkdownFormat::WikiLink,
                    ))
                    .child(tool(
                        "mobile-fmt-checklist",
                        Lucide::ListTodo,
                        tr("mobile.fmt_checklist"),
                        MarkdownFormat::Checklist,
                    ))
                    .child(tool(
                        "mobile-fmt-list",
                        Lucide::List,
                        tr("mobile.fmt_list"),
                        MarkdownFormat::BulletList,
                    ))
                    .child(tool(
                        "mobile-fmt-numbered",
                        Lucide::ListOrdered,
                        tr("mobile.fmt_numbered_list"),
                        MarkdownFormat::NumberedList,
                    ))
                    .child(tool(
                        "mobile-fmt-quote",
                        Lucide::Quote,
                        tr("mobile.fmt_quote"),
                        MarkdownFormat::Quote,
                    ))
                    .child(tool(
                        "mobile-fmt-indent",
                        Lucide::ListIndentIncrease,
                        tr("mobile.fmt_indent"),
                        MarkdownFormat::Indent,
                    ))
                    .child(tool(
                        "mobile-fmt-outdent",
                        Lucide::ListIndentDecrease,
                        tr("mobile.fmt_outdent"),
                        MarkdownFormat::Outdent,
                    ))
                    .child(tool(
                        "mobile-fmt-commands",
                        Lucide::SquareTerminal,
                        tr("mobile.fmt_commands"),
                        MarkdownFormat::CommandPalette,
                    )),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(44.))
                    .h(px(44.))
                    .rounded_full()
                    .bg(theme.sidebar)
                    .border_1()
                    .border_color(theme.border)
                    .shadow_sm()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(tool(
                        "mobile-fmt-hide-kb",
                        Lucide::KeyboardOff,
                        tr("mobile.fmt_hide_keyboard"),
                        MarkdownFormat::HideKeyboard,
                    )),
            )
            .into_any_element()
    }

    /// Applies a mobile formatting toolbar action to the active Source or
    /// Rendered Markdown editor as a single undoable edit.
    pub(in crate::shared::workbench) fn apply_mobile_format(
        &mut self,
        format: MarkdownFormat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match format {
            MarkdownFormat::CommandPalette => {
                self.run_command(Command::ShowCommands, window, cx);
                return;
            }
            MarkdownFormat::HideKeyboard => {
                window.focus(&self.focus, cx);
                return;
            }
            _ => {}
        }
        let Some((editor, rendered)) = self
            .active_tab()
            .map(|open| (open.editor.clone(), open.rendered.clone()))
        else {
            return;
        };
        if !editor.read(cx).editable() {
            return;
        }
        let target_input = if matches!(self.mode(), Some(Mode::Rendered | Mode::Source)) {
            rendered.and_then(|rendered| rendered.read(cx).active_input())
        } else {
            None
        };

        if let Some(input) = target_input {
            apply_format_to_input(&input, format, window, cx);
        } else {
            let body = editor.read(cx).body().clone();
            apply_format_to_input(&body, format, window, cx);
        }
    }
}

fn apply_format_to_input<T: TextInput + Focusable>(
    input: &Entity<T>,
    format: MarkdownFormat,
    window: &mut Window,
    cx: &mut App,
) {
    match format {
        MarkdownFormat::Undo => {
            input.focus_handle(cx).focus(window, cx);
            window.dispatch_action(Box::new(Undo), cx);
        }
        MarkdownFormat::Redo => {
            input.focus_handle(cx).focus(window, cx);
            window.dispatch_action(Box::new(Redo), cx);
        }
        MarkdownFormat::Indent => {
            if !crate::shared::lists::apply(input, crate::shared::lists::Key::Indent, window, cx) {
                prefix_current_line(input, "  ", window, cx);
            }
        }
        MarkdownFormat::Outdent => {
            if !crate::shared::lists::apply(input, crate::shared::lists::Key::Outdent, window, cx) {
                unprefix_current_line(input, "  ", window, cx);
            }
        }
        MarkdownFormat::Heading => cycle_heading(input, window, cx),
        MarkdownFormat::Bold => toggle_wrap_selection(input, "**", "**", window, cx),
        MarkdownFormat::Italic => toggle_wrap_selection(input, "*", "*", window, cx),
        MarkdownFormat::Strikethrough => toggle_wrap_selection(input, "~~", "~~", window, cx),
        MarkdownFormat::InlineCode => toggle_wrap_selection(input, "`", "`", window, cx),
        MarkdownFormat::WikiLink => toggle_wrap_selection(input, "[[", "]]", window, cx),
        MarkdownFormat::BulletList => toggle_line_prefix(input, "- ", window, cx),
        MarkdownFormat::NumberedList => toggle_line_prefix(input, "1. ", window, cx),
        MarkdownFormat::Checklist => toggle_line_prefix(input, "- [ ] ", window, cx),
        MarkdownFormat::Quote => toggle_line_prefix(input, "> ", window, cx),
        MarkdownFormat::CommandPalette | MarkdownFormat::HideKeyboard => {}
    }
}

/// Wraps the selection (or inserts an empty pair with the caret inside), and
/// unwraps when the selection is already bounded by `prefix` / `suffix` either
/// inside or immediately outside the selection.
fn toggle_wrap_selection<T: TextInput>(
    input: &Entity<T>,
    prefix: &str,
    suffix: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let (text, range) = {
        let state = input.read(cx);
        (state.value().to_string(), state.selected_range())
    };
    let (next, next_sel) =
        crate::shared::rendered_markdown::toggle_inline_wrap(&text, range, prefix, suffix);
    if let Some((start, removed, inserted)) = refmd_model::splice(&text, &next) {
        input.update(cx, |input, cx| {
            input.set_selected_range(start..(start + removed), cx);
            input.replace(inserted.to_owned().into(), window, cx);
            input.set_selected_range(next_sel, cx);
        });
    }
}

/// Cycles the current line's Markdown heading prefix (`# ` → `## ` → … →
/// `###### ` → none).
fn cycle_heading<T: TextInput>(input: &Entity<T>, window: &mut Window, cx: &mut App) {
    let (text, range) = {
        let state = input.read(cx);
        (state.value().to_string(), state.selected_range())
    };
    let pos = range.start.min(text.len());
    if !text.is_char_boundary(pos) {
        return;
    }
    let line_start = text[..pos].rfind('\n').map_or(0, |idx| idx + 1);
    let line = &text[line_start..];
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    let existing_len = if (1..=6).contains(&hashes) && line.as_bytes().get(hashes) == Some(&b' ') {
        hashes + 1
    } else {
        0
    };
    let next = if existing_len == 0 {
        "# ".to_owned()
    } else if hashes >= 6 {
        String::new()
    } else {
        format!("{} ", "#".repeat(hashes + 1))
    };
    let new_caret = pos
        .saturating_sub(existing_len)
        .saturating_add(next.len())
        .max(line_start);
    input.update(cx, |input, cx| {
        input.set_selected_range(line_start..(line_start + existing_len), cx);
        input.replace(next.into(), window, cx);
        input.set_selected_range(new_caret..new_caret, cx);
    });
}

fn toggle_line_prefix<T: TextInput>(
    input: &Entity<T>,
    prefix: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let (text, range) = {
        let state = input.read(cx);
        (state.value().to_string(), state.selected_range())
    };
    let pos = range.start.min(text.len());
    if !text.is_char_boundary(pos) {
        return;
    }
    let line_start = text[..pos].rfind('\n').map_or(0, |idx| idx + 1);
    if text[line_start..].starts_with(prefix) {
        unprefix_current_line(input, prefix, window, cx);
    } else {
        prefix_current_line(input, prefix, window, cx);
    }
}

fn prefix_current_line<T: TextInput>(
    input: &Entity<T>,
    prefix: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let (text, range) = {
        let state = input.read(cx);
        (state.value().to_string(), state.selected_range())
    };
    let pos = range.start.min(text.len());
    if !text.is_char_boundary(pos) {
        return;
    }
    let line_start = text[..pos].rfind('\n').map_or(0, |idx| idx + 1);
    let new_caret = pos + prefix.len();
    input.update(cx, |input, cx| {
        input.set_selected_range(line_start..line_start, cx);
        input.replace(prefix.to_owned().into(), window, cx);
        input.set_selected_range(new_caret..new_caret, cx);
    });
}

fn unprefix_current_line<T: TextInput>(
    input: &Entity<T>,
    prefix: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let (text, range) = {
        let state = input.read(cx);
        (state.value().to_string(), state.selected_range())
    };
    let pos = range.start.min(text.len());
    if !text.is_char_boundary(pos) {
        return;
    }
    let line_start = text[..pos].rfind('\n').map_or(0, |idx| idx + 1);
    let remove_len = if text[line_start..].starts_with(prefix) {
        prefix.len()
    } else if text[line_start..].starts_with('\t') {
        1
    } else {
        return;
    };
    let new_caret = pos.saturating_sub(remove_len).max(line_start);
    input.update(cx, |input, cx| {
        input.set_selected_range(line_start..(line_start + remove_len), cx);
        input.replace(SharedString::default(), window, cx);
        input.set_selected_range(new_caret..new_caret, cx);
    });
}
