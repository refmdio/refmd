use gpui_kit::component::input::{
    Editor, Enter, GutterStyle, IndentInline, Input, InputState, OutdentInline, Paste,
};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{DocumentEditor, EditorEvent, RunPluginCommand};
use crate::i18n::tr;
use crate::shared::backend::Backend;
use crate::shared::lists::Key as ListKey;
use crate::shared::theme_parts::{Themed as _, ThemedText as _, editor_chain};

/// The notice above a document this device may read but not change.
pub fn read_only_notice(cx: &App) -> AnyElement {
    let notice = tr("editor.read_only");
    div()
        .id("read-only-notice")
        .role(Role::Status)
        .aria_label(notice.clone())
        .test_support()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(notice)
        .into_any_element()
}

/// A document's title as its first heading, above its text, which renames
/// the document as it is typed.
pub fn title_field(title: &Entity<InputState>, editable: bool) -> Input {
    Input::new(title)
        .id("document-title")
        .readonly(!editable)
        .appearance(false)
        // As tall as a line of its text, so that descenders show, and a
        // target of at least 24 pixels (WCAG 2.5.8).
        .h(rems(1.618 * 1.2))
        .text_size(rems(1.618))
        .line_height(relative(1.15))
        .font_weight(FontWeight::BOLD)
        .aria_label(tr("editor.title"))
}

/// The space between plain Markdown's line numbers and its text, in rem.
pub const GUTTER_GAP: f32 = 1.75;

/// How plain Markdown's line numbers are drawn: in the `muted.foreground`
/// token, or as rules on `line-number` say (themes section 3.1).
fn line_numbers(cx: &App) -> GutterStyle {
    let (color, family, size) = crate::shared::theme_parts::line_numbers(cx);
    let mut style = GutterStyle::default().with_gap(rems(GUTTER_GAP));
    if let Some(color) = color {
        style = style.with_line_number_color(color);
    }
    if let Some(family) = family {
        style = style.with_line_number_font_family(family);
    }
    if let Some(size) = size {
        style = style.with_line_number_font_size(size);
    }
    style
}

/// The URL or wiki target of a Markdown link covering `offset`, if any.
fn link_at(text: &str, offset: usize) -> Option<String> {
    let line_start = text[..offset].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[offset..].find('\n').map_or(text.len(), |i| offset + i);
    let line = &text[line_start..line_end];
    let pos = offset.saturating_sub(line_start);
    let mut scan = 0;
    while let Some(open) = line[scan..].find('[') {
        let start = scan + open;
        if let Some(mid) = line[start + 1..].find("](") {
            let url_start = start + 1 + mid + 2;
            if let Some(close) = line[url_start..].find(')') {
                let end = url_start + close + 1;
                if pos >= start && pos <= end {
                    let url = line[url_start..url_start + close].trim();
                    if !url.is_empty() {
                        return Some(url.to_owned());
                    }
                }
                scan = end;
                continue;
            }
        }
        scan = start + 1;
    }
    let mut scan = 0;
    while let Some(open) = line[scan..].find("[[") {
        let start = scan + open;
        if let Some(close) = line[start + 2..].find("]]") {
            let end = start + 2 + close + 2;
            if pos >= start && pos <= end {
                let inner = &line[start + 2..start + 2 + close];
                let target = inner.split('|').next().unwrap_or(inner).trim();
                if !target.is_empty() {
                    return Some(target.to_owned());
                }
            }
            scan = end;
            continue;
        }
        scan = start + 2;
    }
    None
}

/// The `#tag` covering `offset`, without its `#`, if any.
fn tag_at(text: &str, offset: usize) -> Option<String> {
    refmd_markdown::references::tag_at(text, offset)
}

impl<B: Backend> Render for DocumentEditor<B> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.highlighter_attached {
            self.highlighter_attached = true;
            self.body.update(cx, |state, cx| {
                state.set_highlighter_factory(
                    crate::shared::code_colors::input_highlighter_factory(),
                    cx,
                );
            });
        }
        self.follow_language(window, cx);
        if self.nvim.ready
            && (self.body.focus_handle(cx).is_focused(window) || self.focus.is_focused(window))
        {
            self.sync_nvim_viewport(window, cx);
        }
        if self.applied_line_numbers != self.show_line_numbers {
            let show = self.show_line_numbers;
            self.applied_line_numbers = show;
            self.body
                .update(cx, |body, cx| body.set_line_number(show, window, cx));
        }
        if self.pending {
            // The text arrives asynchronously; nothing can be typed before.
            return v_flex()
                .id("document-editor")
                .track_focus(&self.focus)
                .size_full()
                .px_6()
                .pt_4()
                .child(
                    h_flex()
                        .gap_2()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(Spinner::new().color(cx.theme().muted_foreground))
                        .child(tr("editor.loading")),
                );
        }
        let chain = editor_chain("source");
        // The title above the text, as its first heading, in a column of a
        // readable width.
        let column = v_flex()
            .size_full()
            .min_h_0()
            .max_w(rems(crate::shared::panes::READABLE_WITH_MARGINS))
            .when(window.viewport_size().width < px(640.), |this| {
                this.px_6().pt_2()
            })
            .when(window.viewport_size().width >= px(640.), |this| {
                this.px_8().pt_8()
            })
            .pb_2()
            .gap_3()
            .when(!self.editable, |this| this.child(read_only_notice(cx)))
            .child(
                div()
                    // Enter in the title goes on to the text, and ends
                    // there: a single-line field passes Enter on, which the
                    // browser would turn into a line break in the text that
                    // has focus by then.
                    .capture_action(cx.listener(|this, action: &Enter, window, cx| {
                        if action.secondary || this.title.read(cx).is_composing() {
                            return;
                        }
                        cx.stop_propagation();
                        this.save_now(cx);
                        if this.nvim_is_non_insert() {
                            this.nvim.state.message = None;
                            window.focus(&this.focus, cx);
                        } else {
                            this.body.update(cx, |body, cx| body.focus(window, cx));
                        }
                    }))
                    .child(title_field(&self.title, self.editable)),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            if this.nvim_is_non_insert()
                                && let Some(rt) = this.nvim.runtime.clone()
                            {
                                this.nvim.state.message = None;
                                if matches!(
                                    this.nvim.state.mode,
                                    crate::shared::nvim::NvimMode::Visual
                                        | crate::shared::nvim::NvimMode::VisualLine
                                        | crate::shared::nvim::NvimMode::VisualBlock
                                ) {
                                    rt.send_input("<Esc>");
                                }
                                let text = this.body.read(cx).value().to_string();
                                let cursor = this.body.read(cx).cursor();
                                let (line, col) =
                                    crate::shared::nvim::byte_offset_to_nvim_pos(&text, cursor);
                                rt.set_cursor(line, col);
                                window.focus(&this.focus, cx);
                                this.poll_nvim(window, cx);
                            }
                        }),
                    )
                    .children(self.render_empty_line_nvim_cursor(cx))
                    .child(
                        Editor::new(&self.body)
                            .when(self.show_line_numbers, |ed| {
                                ed.gutter_style(line_numbers(cx))
                            })
                            .when(!self.show_line_numbers, |ed| {
                                ed.gutter_style(GutterStyle::default().with_gap(px(0.)))
                            })
                            // Its usual commands, and commenting on the
                            // selection.
                            .context_menu({
                                let body = self.body.clone();
                                let commands = self.menu_commands.clone();
                                move |menu, _, cx| {
                                    let capabilities = body.read(cx).context_menu_capabilities();
                                    let mut menu =
                                        gpui_kit::component::input::default_context_menu(
                                            menu,
                                            capabilities,
                                        )
                                        .separator()
                                        .menu(
                                            tr("comments.add"),
                                            Box::new(crate::shared::comments_host::AddComment),
                                        );
                                    // And plugins' commands on the text, link, or tag under the caret.
                                    let offered = commands
                                        .as_ref()
                                        .map(|commands| commands(cx))
                                        .unwrap_or_default();
                                    let text = body.read(cx).value().to_string();
                                    let cursor = body.read(cx).cursor().min(text.len());
                                    let link = link_at(&text, cursor);
                                    let tag = tag_at(&text, cursor);
                                    let matching: Vec<_> = offered
                                        .into_iter()
                                        .filter_map(|(plugin, command, title, place)| match place {
                                            "editor" => Some((
                                                title,
                                                RunPluginCommand {
                                                    plugin,
                                                    command,
                                                    link: None,
                                                    tag: None,
                                                },
                                            )),
                                            "link" => link.as_ref().map(|link| {
                                                (
                                                    title,
                                                    RunPluginCommand {
                                                        plugin,
                                                        command,
                                                        link: Some(link.clone()),
                                                        tag: None,
                                                    },
                                                )
                                            }),
                                            "tag" => tag.as_ref().map(|tag| {
                                                (
                                                    title,
                                                    RunPluginCommand {
                                                        plugin,
                                                        command,
                                                        link: None,
                                                        tag: Some(tag.clone()),
                                                    },
                                                )
                                            }),
                                            _ => None,
                                        })
                                        .collect();
                                    if !matching.is_empty() {
                                        menu = menu.separator();
                                    }
                                    for (title, action) in matching {
                                        menu = menu.menu(title, Box::new(action));
                                    }
                                    menu
                                }
                            })
                            .readonly(!self.editable || self.nvim_is_non_insert())
                            .h_full()
                            .appearance(false)
                            .themed_text(&chain, cx)
                            .aria_label(tr("editor.text")),
                    )
                    .relative()
                    .child(crate::shared::presence::caret_layer(
                        &self.body,
                        self.carets.clone(),
                    ))
                    // Before the text area takes them: Enter, Tab, and
                    // Shift+Tab in Markdown lists and quotes.
                    .capture_action(cx.listener(|this, action: &Enter, window, cx| {
                        if !this.nvim_is_non_insert()
                            && !action.secondary
                            && !action.shift
                            && this.list_key(ListKey::Enter, window, cx)
                        {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                        if !this.nvim_is_non_insert() && this.list_key(ListKey::Indent, window, cx)
                        {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &OutdentInline, window, cx| {
                        if !this.nvim_is_non_insert() && this.list_key(ListKey::Outdent, window, cx)
                        {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &Paste, window, cx| {
                        if !this.nvim_is_non_insert()
                            && this.paste_clipboard_attachments(None, window, cx)
                        {
                            cx.stop_propagation();
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            if !this.nvim_is_non_insert()
                                && this.body.read(cx).selected_range().is_empty()
                            {
                                cx.emit(EditorEvent::BodyClicked);
                            }
                        }),
                    ),
            );
        v_flex()
            .id("document-editor")
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.handle_nvim_key(event, window, cx);
            }))
            .relative()
            .size_full()
            .min_h_0()
            .items_center()
            .themed(&chain, cx)
            .child(column)
            .children(self.render_nvim_cmdline(cx))
    }
}
