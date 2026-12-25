//! In-document Find & Replace (`Ctrl/Cmd+F`, `Ctrl/Cmd+H`) for [`RenderedEditor`].
//!
//! Works across Source, Rendered (Live Preview), and Preview (read-only) modes,
//! highlighting matches inline, stepping forward/backward with `Enter` /
//! `Shift+Enter`, auto-unfolding collapsed sections containing the active match,
//! and recording single-step document undo entries for Replace and Replace All.

use std::ops::Range;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::RenderedEditor;
use super::helpers::fold_end_index;
use crate::i18n::tr;
use crate::shared::workbench::Hooks;

/// Active in-document find & replace state owned by a [`RenderedEditor`].
pub(super) struct FindState {
    pub query: Entity<InputState>,
    pub replacement: Entity<InputState>,
    pub replace_open: bool,
    pub case_sensitive: bool,
    pub query_text: String,
    pub matches: Vec<Range<usize>>,
    pub current: usize,
    _subscriptions: Vec<Subscription>,
}

/// Finds all non-overlapping byte ranges of `needle` in `haystack`.
///
/// Case-insensitive matching handles UTF-8 / Unicode safely by scanning
/// character boundaries in `haystack` so every returned `Range<usize>` is
/// guaranteed to lie on valid UTF-8 boundaries of `haystack`.
pub(crate) fn find_all_matches(
    haystack: &str,
    needle: &str,
    case_sensitive: bool,
) -> Vec<Range<usize>> {
    if needle.is_empty() || haystack.is_empty() {
        return Vec::new();
    }
    if case_sensitive {
        return haystack
            .match_indices(needle)
            .map(|(start, m)| start..start + m.len())
            .collect();
    }
    if haystack.is_ascii() && needle.is_ascii() {
        let h = haystack.as_bytes();
        let n: Vec<u8> = needle.bytes().map(|b| b.to_ascii_lowercase()).collect();
        let mut out = Vec::new();
        let mut i = 0;
        while i + n.len() <= h.len() {
            if h[i..i + n.len()]
                .iter()
                .zip(n.iter())
                .all(|(hb, nb)| hb.to_ascii_lowercase() == *nb)
            {
                out.push(i..i + n.len());
                i += n.len();
            } else {
                i += 1;
            }
        }
        return out;
    }
    let needle_lower: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    if needle_lower.is_empty() {
        return Vec::new();
    }
    // Map each lowercased character back to its original `(byte_start, byte_end)`
    // in `haystack` so multi-byte / case-expanding characters preserve exact slices.
    let mut lowered: Vec<(char, usize, usize)> = Vec::with_capacity(haystack.len());
    for (byte_idx, ch) in haystack.char_indices() {
        let byte_end = byte_idx + ch.len_utf8();
        for lch in ch.to_lowercase() {
            lowered.push((lch, byte_idx, byte_end));
        }
    }
    let mut out = Vec::new();
    let nlen = needle_lower.len();
    let mut i = 0;
    while i + nlen <= lowered.len() {
        if lowered[i..i + nlen]
            .iter()
            .zip(needle_lower.iter())
            .all(|((hc, _, _), nc)| hc == nc)
        {
            let start = lowered[i].1;
            let end = lowered[i + nlen - 1].2;
            if haystack.is_char_boundary(start) && haystack.is_char_boundary(end) && start < end {
                out.push(start..end);
            }
            i += nlen;
        } else {
            i += 1;
        }
    }
    out
}

/// Overlays find-match background highlights onto existing sorted,
/// non-overlapping `HighlightStyle` runs for a segment of text.
pub(super) fn overlay_find_highlights(
    text: &str,
    base: Vec<(Range<usize>, HighlightStyle)>,
    query: &str,
    case_sensitive: bool,
    active_local: Option<Range<usize>>,
    match_bg: Hsla,
    active_bg: Hsla,
) -> Vec<(Range<usize>, HighlightStyle)> {
    if query.is_empty() || text.is_empty() {
        return base;
    }
    let hits = find_all_matches(text, query, case_sensitive);
    if hits.is_empty() {
        return base;
    }
    let mut cuts: Vec<usize> = Vec::with_capacity(base.len() * 2 + hits.len() * 2);
    for (r, _) in &base {
        cuts.push(r.start.min(text.len()));
        cuts.push(r.end.min(text.len()));
    }
    for r in &hits {
        cuts.push(r.start.min(text.len()));
        cuts.push(r.end.min(text.len()));
    }
    cuts.sort_unstable();
    cuts.dedup();

    let mut out: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    for pair in cuts.windows(2) {
        let seg = pair[0]..pair[1];
        if seg.is_empty() {
            continue;
        }
        let base_style = base
            .iter()
            .find(|(r, _)| r.start <= seg.start && r.end >= seg.end)
            .map(|(_, s)| *s);
        let in_hit = hits
            .iter()
            .any(|r| r.start <= seg.start && r.end >= seg.end);
        let in_active = active_local
            .as_ref()
            .is_some_and(|a| a.start <= seg.start && a.end >= seg.end);
        if !in_hit && base_style.is_none() {
            continue;
        }
        let mut style = base_style.unwrap_or_default();
        if in_active {
            style.background_color = Some(active_bg);
        } else if in_hit {
            style.background_color = Some(match_bg);
        }
        if let Some((last_range, last_style)) = out.last_mut()
            && last_range.end == seg.start
            && *last_style == style
        {
            last_range.end = seg.end;
        } else {
            out.push((seg, style));
        }
    }
    out
}

impl<B: Hooks> RenderedEditor<B> {
    /// Opens (or re-focuses) the in-document Find & Replace bar.
    pub fn open_find(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        let can_replace = !self.read_only && self.editor.read(cx).editable();
        let show_replace = replace && can_replace;
        let prefill = self.selected_single_line_text(cx);

        if let Some(find) = &mut self.find {
            if show_replace {
                find.replace_open = true;
            }
            if let Some(seed) = prefill {
                find.query_text = seed.clone();
                let query = find.query.clone();
                query.update(cx, |input, cx| {
                    input.set_value(seed, window, cx);
                    input.focus(window, cx);
                });
                self.recompute_find_matches_and_reveal(true, cx);
            } else {
                let target = if show_replace && !find.query_text.is_empty() {
                    find.replacement.clone()
                } else {
                    find.query.clone()
                };
                target.update(cx, |input, cx| input.focus(window, cx));
            }
            cx.notify();
            return;
        }

        let initial_query = prefill.unwrap_or_default();
        let query = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("editor.find_placeholder"))
                .default_value(initial_query.clone())
        });
        let replacement =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("editor.replace_placeholder")));

        let sub_query = cx.subscribe_in(&query, window, |this, _, event, window, cx| match event {
            InputEvent::Change => {
                if let Some(find) = &mut this.find {
                    find.query_text = find.query.read(cx).value().to_string();
                }
                this.recompute_find_matches_and_reveal(true, cx);
            }
            InputEvent::PressEnter { shift, .. } => {
                this.find_step(!*shift, window, cx);
            }
            _ => {}
        });
        let sub_replace = cx.subscribe_in(&replacement, window, |this, _, event, window, cx| {
            if let InputEvent::PressEnter { shift, .. } = event {
                if *shift {
                    this.replace_all_matches(window, cx);
                } else {
                    this.replace_current_match(window, cx);
                }
            }
        });

        self.find = Some(FindState {
            query: query.clone(),
            replacement,
            replace_open: show_replace,
            case_sensitive: false,
            query_text: initial_query,
            matches: Vec::new(),
            current: 0,
            _subscriptions: vec![sub_query, sub_replace],
        });
        self.recompute_find_matches_and_reveal(true, cx);
        query.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// Closes the in-document Find & Replace bar and restores editor focus.
    pub fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.take().is_none() {
            return;
        }
        if self.active.is_some() || self.active_table.is_some() {
            self.input.update(cx, |input, cx| input.focus(window, cx));
        } else {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    /// Whether the in-document Find bar is currently open.
    #[cfg(test)]
    pub fn is_find_open(&self) -> bool {
        self.find.is_some()
    }

    /// Current find match count and 1-based active index (for tests).
    #[cfg(test)]
    pub fn find_status(&self) -> Option<(usize, usize)> {
        let find = self.find.as_ref()?;
        let cur = if find.matches.is_empty() {
            0
        } else {
            find.current + 1
        };
        Some((cur, find.matches.len()))
    }

    /// Sets the find query directly (used by tests and callers).
    #[cfg(test)]
    pub fn set_find_query(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(find) = &mut self.find {
            find.query_text = query.to_owned();
            let q = find.query.clone();
            q.update(cx, |input, cx| {
                input.set_value(query.to_owned(), window, cx)
            });
            self.recompute_find_matches_and_reveal(true, cx);
        }
    }

    /// Sets the replacement text directly (used by tests and callers).
    #[cfg(test)]
    pub fn set_find_replacement(
        &mut self,
        replacement: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(find) = &self.find {
            let r = find.replacement.clone();
            r.update(cx, |input, cx| {
                input.set_value(replacement.to_owned(), window, cx)
            });
        }
    }

    /// Refreshes cached match offsets after `self.text` changes (without
    /// stealing scroll position when the user is typing in the document).
    pub(super) fn refresh_find_matches(&mut self) {
        let Some(find) = &mut self.find else {
            return;
        };
        let prev_start = find.matches.get(find.current).map(|r| r.start);
        find.matches = find_all_matches(&self.text, &find.query_text, find.case_sensitive);
        if find.matches.is_empty() {
            find.current = 0;
        } else if let Some(prev) = prev_start {
            find.current = find
                .matches
                .iter()
                .position(|r| r.start >= prev)
                .unwrap_or(0);
        } else {
            find.current = find.current.min(find.matches.len() - 1);
        }
    }

    fn recompute_find_matches_and_reveal(&mut self, reveal: bool, cx: &mut Context<Self>) {
        let anchor = self
            .active
            .as_ref()
            .map(|r| r.start)
            .or_else(|| {
                self.find
                    .as_ref()
                    .and_then(|f| f.matches.get(f.current).map(|r| r.start))
            })
            .unwrap_or(0);
        if let Some(find) = &mut self.find {
            find.matches = find_all_matches(&self.text, &find.query_text, find.case_sensitive);
            if find.matches.is_empty() {
                find.current = 0;
            } else {
                find.current = find
                    .matches
                    .iter()
                    .position(|r| r.start >= anchor)
                    .unwrap_or(0);
            }
        }
        if reveal {
            self.reveal_active_find_match();
        }
        cx.notify();
    }

    /// Moves to the next (`forward == true`) or previous match and scrolls it
    /// into view.
    pub fn find_step(&mut self, forward: bool, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else {
            return;
        };
        let total = find.matches.len();
        if total == 0 {
            return;
        }
        find.current = if forward {
            (find.current + 1) % total
        } else {
            (find.current + total - 1) % total
        };
        self.reveal_active_find_match();
        cx.notify();
    }

    /// Toggles case-sensitive matching.
    pub fn toggle_find_case(&mut self, cx: &mut Context<Self>) {
        if let Some(find) = &mut self.find {
            find.case_sensitive = !find.case_sensitive;
        }
        self.recompute_find_matches_and_reveal(true, cx);
    }

    /// Toggles visibility of the Replace row (only when editable).
    pub fn toggle_find_replace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        if let Some(find) = &mut self.find {
            find.replace_open = !find.replace_open;
            if find.replace_open {
                let replacement = find.replacement.clone();
                replacement.update(cx, |input, cx| input.focus(window, cx));
            }
        }
        cx.notify();
    }

    /// Replaces the currently highlighted match with the replacement text as a
    /// single undoable document edit and advances to the next match.
    pub fn replace_current_match(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.read_only || !self.editor.read(cx).editable() {
            return false;
        }
        let Some((range, replacement_text)) = self.find.as_ref().and_then(|find| {
            let range = find.matches.get(find.current)?.clone();
            let repl = find.replacement.read(cx).value().to_string();
            Some((range, repl))
        }) else {
            return false;
        };
        if range.end > self.text.len()
            || !self.text.is_char_boundary(range.start)
            || !self.text.is_char_boundary(range.end)
        {
            return false;
        }
        self.record_undo(range.start);
        let mut next =
            String::with_capacity(self.text.len() - range.len() + replacement_text.len());
        next.push_str(&self.text[..range.start]);
        next.push_str(&replacement_text);
        next.push_str(&self.text[range.end..]);
        let after = range.start + replacement_text.len();
        self.active = None;
        self.active_table = None;
        self.doc_selection = None;
        self.set_text_local(next);
        self.push_text_to_editor(Some((range, &replacement_text)), window, cx);
        if let Some(find) = &mut self.find {
            find.matches = find_all_matches(&self.text, &find.query_text, find.case_sensitive);
            find.current = find
                .matches
                .iter()
                .position(|r| r.start >= after)
                .unwrap_or(0);
        }
        self.reveal_active_find_match();
        self.decorate(cx);
        cx.notify();
        true
    }

    /// Replaces every match in the document in one pass and one undo snapshot.
    pub fn replace_all_matches(&mut self, window: &mut Window, cx: &mut Context<Self>) -> usize {
        if self.read_only || !self.editor.read(cx).editable() {
            return 0;
        }
        let Some((matches, replacement_text)) = self.find.as_ref().map(|find| {
            (
                find.matches.clone(),
                find.replacement.read(cx).value().to_string(),
            )
        }) else {
            return 0;
        };
        if matches.is_empty() {
            return 0;
        }
        self.record_undo(matches[0].start);
        let count = matches.len();
        let mut next = String::with_capacity(self.text.len());
        let mut cursor = 0usize;
        for range in matches {
            if range.start < cursor || range.end > self.text.len() {
                continue;
            }
            next.push_str(&self.text[cursor..range.start]);
            next.push_str(&replacement_text);
            cursor = range.end;
        }
        next.push_str(&self.text[cursor..]);
        self.active = None;
        self.active_table = None;
        self.doc_selection = None;
        self.set_text_local(next);
        self.push_text_to_editor(None, window, cx);
        self.refresh_find_matches();
        self.decorate(cx);
        cx.notify();
        count
    }

    /// The document byte range of the currently focused find match, if any.
    pub(super) fn active_find_match(&self) -> Option<Range<usize>> {
        let find = self.find.as_ref()?;
        find.matches.get(find.current).cloned()
    }

    /// Active find `(query, case_sensitive)` for inline match highlighting.
    pub(super) fn find_query_for_highlight(&self) -> Option<(&str, bool)> {
        let find = self.find.as_ref()?;
        (!find.query_text.is_empty()).then_some((find.query_text.as_str(), find.case_sensitive))
    }

    /// Unfolds any collapsed section hiding the active find match and arms
    /// scroll-into-view on the next paint.
    fn reveal_active_find_match(&mut self) {
        let Some(range) = self.active_find_match() else {
            return;
        };
        if !self.folded_starts.is_empty()
            && let Some(target_idx) = self
                .units
                .iter()
                .position(|u| u.range.start <= range.start && range.start <= u.range.end)
        {
            let to_unfold: Vec<usize> = self
                .units
                .iter()
                .enumerate()
                .filter(|(idx, u)| {
                    *idx < target_idx
                        && self.folded_starts.contains(&u.range.start)
                        && fold_end_index(&self.units, *idx).is_some_and(|end| target_idx <= end)
                })
                .map(|(_, u)| u.range.start)
                .collect();
            if !to_unfold.is_empty() {
                for start in to_unfold {
                    self.folded_starts.remove(&start);
                }
                self.bump_ui_revision();
            }
        }
        self.scroll_to_find_match.set(true);
    }

    fn selected_single_line_text(&self, cx: &App) -> Option<String> {
        if let Some(range) = self.doc_selection_range()
            && !range.is_empty()
        {
            let slice = &self.text[range];
            if !slice.contains('\n') && slice.len() <= 200 {
                return Some(slice.to_owned());
            }
        }
        if self.active.is_some() || self.active_table.is_some() {
            let input = self.input.read(cx);
            let sel = input.selected_range();
            if !sel.is_empty() {
                let val = input.value();
                if sel.end <= val.len()
                    && val.is_char_boundary(sel.start)
                    && val.is_char_boundary(sel.end)
                {
                    let slice = &val[sel];
                    if !slice.contains('\n') && slice.len() <= 200 {
                        return Some(slice.to_owned());
                    }
                }
            }
        }
        None
    }

    /// Renders the floating top-right Find & Replace bar when open.
    pub(super) fn render_find_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let find = self.find.as_ref()?;
        let can_replace = !self.read_only && self.editor.read(cx).editable();
        let total = find.matches.len();
        let count_label: SharedString = if find.query_text.is_empty() || total == 0 {
            "0 / 0".into()
        } else {
            format!("{} / {}", find.current + 1, total).into()
        };
        let theme = cx.theme().clone();
        let case_sensitive = find.case_sensitive;
        let replace_open = find.replace_open && can_replace;
        let has_matches = total > 0;
        let query = find.query.clone();
        let replacement = find.replacement.clone();

        Some(
            v_flex()
                .id("editor-find-bar")
                .test_support()
                .occlude()
                .absolute()
                .top_2()
                .right_2()
                .w(px(360.))
                .max_w(relative(0.95))
                .p_2()
                .gap_1p5()
                .rounded(theme.radius)
                .bg(theme.popover)
                .border_1()
                .border_color(theme.border)
                .shadow_md()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        cx.stop_propagation();
                        this.close_find(window, cx);
                    }
                }))
                .child(
                    h_flex()
                        .w_full()
                        .gap_1()
                        .items_center()
                        .when(can_replace, |this| {
                            this.child(
                                Button::new("find-toggle-replace")
                                    .ghost()
                                    .xsmall()
                                    .icon(if replace_open {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    })
                                    .tooltip(tr("editor.find_toggle_replace"))
                                    .accessibility_label(tr("editor.find_toggle_replace"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_find_replace(window, cx);
                                    })),
                            )
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&query).xsmall().cleanable(true)),
                        )
                        .child(
                            div()
                                .id("find-match-count")
                                .test_support()
                                .flex_none()
                                .px_1()
                                .text_xs()
                                .text_color(if !find.query_text.is_empty() && !has_matches {
                                    theme.danger
                                } else {
                                    theme.muted_foreground
                                })
                                .child(count_label),
                        )
                        .child(
                            Button::new("find-case-toggle")
                                .map(|btn| {
                                    if case_sensitive {
                                        btn.primary()
                                    } else {
                                        btn.ghost()
                                    }
                                })
                                .xsmall()
                                .label("Aa")
                                .tooltip(tr("editor.find_case_sensitive"))
                                .accessibility_label(tr("editor.find_case_sensitive"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.toggle_find_case(cx);
                                })),
                        )
                        .child(
                            Button::new("find-prev")
                                .ghost()
                                .xsmall()
                                .icon(IconName::ChevronUp)
                                .disabled(!has_matches)
                                .tooltip(tr("editor.find_previous"))
                                .accessibility_label(tr("editor.find_previous"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.find_step(false, window, cx);
                                })),
                        )
                        .child(
                            Button::new("find-next")
                                .ghost()
                                .xsmall()
                                .icon(IconName::ChevronDown)
                                .disabled(!has_matches)
                                .tooltip(tr("editor.find_next"))
                                .accessibility_label(tr("editor.find_next"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.find_step(true, window, cx);
                                })),
                        )
                        .child(
                            Button::new("find-close")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .tooltip(tr("common.close"))
                                .accessibility_label(tr("common.close"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.close_find(window, cx);
                                })),
                        ),
                )
                .when(replace_open, |this| {
                    this.child(
                        h_flex()
                            .w_full()
                            .gap_1()
                            .items_center()
                            .pl(px(28.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&replacement).xsmall()),
                            )
                            .child(
                                Button::new("find-replace-one")
                                    .ghost()
                                    .xsmall()
                                    .disabled(!has_matches)
                                    .label(tr("editor.find_replace"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.replace_current_match(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("find-replace-all")
                                    .ghost()
                                    .xsmall()
                                    .disabled(!has_matches)
                                    .label(tr("editor.find_replace_all"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.replace_all_matches(window, cx);
                                    })),
                            ),
                    )
                })
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::find_all_matches;

    #[test]
    fn find_all_matches_handles_case_and_unicode() {
        assert_eq!(
            find_all_matches("Alpha beta ALPHA", "alpha", false),
            vec![0..5, 11..16]
        );
        assert_eq!(
            find_all_matches("Alpha beta ALPHA", "Alpha", true),
            vec![0..5]
        );
        assert_eq!(
            find_all_matches("日本語のテストとテスト", "テスト", false),
            vec![
                "日本語の".len().."日本語のテスト".len(),
                "日本語のテストと".len().."日本語のテストとテスト".len()
            ]
        );
        assert!(find_all_matches("hello", "", false).is_empty());
    }
}
