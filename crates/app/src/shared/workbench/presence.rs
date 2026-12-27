//! Other people's carets and selections in the open documents: who is where,
//! in which color, and how the editors draw them.

use std::collections::BTreeMap;
use std::ops::Range;
use std::time::Duration;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::input::TextDecoration;
use gpui_kit::{
    App, Bounds, ContentMask, Corners, Entity, FontWeight, HighlightStyle, Hsla, IntoElement,
    SharedString, Styled as _, TextRun, canvas, fill, point, px, size,
};

#[cfg(test)]
use crate::shared::model::Person;
use crate::shared::model::{ItemId, PresenceUpdate};

/// How often this device repeats its caret while a document stays open, and
/// how often stale carets are dropped, in seconds.
pub const HEARTBEAT_SECONDS: u64 = 10;
/// A caret not repeated for this many heartbeats is no longer shown.
const STALE_TICKS: u64 = 3;
/// How long a collaborator's name badge stays visible beside their caret after
/// they first appear in a document.
pub const BADGE_DURATION: Duration = Duration::from_secs(3);

/// Another person's caret in a document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caret {
    pub device: String,
    pub name: String,
    /// Character offsets in the document's text.
    pub anchor: usize,
    pub head: usize,
    /// The index of the person's color.
    pub color: usize,
    /// Whether the inline name badge beside the caret is currently shown.
    pub show_label: bool,
    label_id: u64,
    seen: u64,
}

impl Caret {
    /// The selected characters, which are empty when only the caret is set.
    pub fn selection(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }
}

/// The carets of others in every open document.
#[derive(Default)]
pub struct Peers {
    documents: BTreeMap<(ItemId, ItemId), BTreeMap<String, Caret>>,
    /// Colors handed out so far, so that a device keeps its color.
    colors: BTreeMap<String, usize>,
    next_label_id: u64,
    tick: u64,
}

impl Peers {
    /// Records a peer's caret update. Returns `Some(label_id)` when the peer
    /// newly appeared in this document so the caller can hide its inline name
    /// badge after [`BADGE_DURATION`].
    pub fn update(&mut self, update: PresenceUpdate) -> Option<u64> {
        let next = self.colors.len();
        let color = *self.colors.entry(update.device.clone()).or_insert(next);
        let carets = self
            .documents
            .entry((update.workspace, update.resource))
            .or_default();
        if let Some(existing) = carets.get_mut(&update.device) {
            existing.name = update.person.name();
            existing.anchor = update.anchor;
            existing.head = update.head;
            existing.color = color;
            existing.seen = self.tick;
            return None;
        }
        self.next_label_id = self.next_label_id.wrapping_add(1);
        let label_id = self.next_label_id;
        carets.insert(
            update.device.clone(),
            Caret {
                device: update.device,
                name: update.person.name(),
                anchor: update.anchor,
                head: update.head,
                color,
                show_label: true,
                label_id,
                seen: self.tick,
            },
        );
        Some(label_id)
    }

    /// Hides the inline name badge for `device` in `document` if it still
    /// matches `label_id`. Returns whether the visibility changed.
    pub fn hide_label(&mut self, document: (ItemId, ItemId), device: &str, label_id: u64) -> bool {
        let Some(caret) = self
            .documents
            .get_mut(&document)
            .and_then(|carets| carets.get_mut(device))
        else {
            return false;
        };
        if caret.label_id == label_id && caret.show_label {
            caret.show_label = false;
            return true;
        }
        false
    }

    /// Advances the clock by one heartbeat, dropping carets that were not
    /// repeated; returns whether any was dropped.
    pub fn tick(&mut self) -> bool {
        self.tick += 1;
        let tick = self.tick;
        let mut dropped = false;
        for carets in self.documents.values_mut() {
            let before = carets.len();
            carets.retain(|_, caret| tick - caret.seen < STALE_TICKS);
            dropped |= carets.len() != before;
        }
        self.documents.retain(|_, carets| !carets.is_empty());
        dropped
    }

    /// The carets in a document, by name.
    pub fn of(&self, document: (ItemId, ItemId)) -> Vec<Caret> {
        let mut carets: Vec<Caret> = self
            .documents
            .get(&document)
            .map(|carets| carets.values().cloned().collect())
            .unwrap_or_default();
        carets.sort_by(|a, b| a.name.cmp(&b.name).then(a.device.cmp(&b.device)));
        carets
    }

    pub fn forget(&mut self, document: (ItemId, ItemId)) {
        self.documents.remove(&document);
    }
}

/// The color of a person, from the theme's distinct base hues.
pub fn color(index: usize, cx: &App) -> Hsla {
    let theme = cx.theme();
    [
        theme.blue,
        theme.magenta,
        theme.green,
        theme.yellow,
        theme.cyan,
        theme.red,
    ][index % 6]
}

/// The byte offset of a character offset in `text`.
pub fn byte_offset(text: &str, characters: usize) -> usize {
    text.char_indices()
        .nth(characters)
        .map_or(text.len(), |(offset, _)| offset)
}

/// The character offset of a byte offset in `text`.
pub fn char_offset(text: &str, bytes: usize) -> usize {
    let mut bytes = bytes.min(text.len());
    while !text.is_char_boundary(bytes) {
        bytes -= 1;
    }
    text[..bytes].chars().count()
}

/// How an editor showing `text`, which starts at character `start` of the
/// document, draws others' selections: as a tinted background. Their carets
/// are drawn apart, as bars ([`caret_marks`], [`caret_layer`]).
pub fn decorations(text: &str, start: usize, carets: &[Caret], cx: &App) -> Vec<TextDecoration> {
    let characters = text.chars().count();
    let mut decorations = Vec::new();
    for caret in carets {
        let color = color(caret.color, cx);
        let selection = caret.selection();
        let (from, to) = (
            selection.start.saturating_sub(start),
            selection.end.saturating_sub(start),
        );
        if selection.end > start && from < characters && from < to {
            decorations.push(TextDecoration::new(
                byte_offset(text, from)..byte_offset(text, to.min(characters)),
                HighlightStyle {
                    background_color: Some(color.opacity(0.25)),
                    ..Default::default()
                },
            ));
        }
    }
    decorations
}

/// Another person's caret in an editor's text: where it is, in bytes of
/// the text, their color, and their display name for the caret badge.
#[derive(Clone, Debug, PartialEq)]
pub struct CaretMark {
    pub at: usize,
    pub color: Hsla,
    pub name: SharedString,
}

/// The carets of others in an editor showing `text`, which starts at
/// character `start` of the document.
pub fn caret_marks(text: &str, start: usize, carets: &[Caret], cx: &App) -> Vec<CaretMark> {
    let characters = text.chars().count();
    carets
        .iter()
        .filter(|caret| caret.head >= start && caret.head - start <= characters)
        .map(|caret| CaretMark {
            at: byte_offset(text, caret.head - start),
            color: color(caret.color, cx),
            name: if caret.show_label {
                badge_label(&caret.name)
            } else {
                SharedString::default()
            },
        })
        .collect()
}

/// Shortens long collaborator labels (such as full email addresses) for the
/// compact badge beside a remote caret.
fn badge_label(name: &str) -> SharedString {
    const MAX_CHARS: usize = 20;
    let mut chars = name.chars();
    let prefix: String = chars.by_ref().take(MAX_CHARS).collect();
    if chars.next().is_some() {
        format!("{prefix}…").into()
    } else {
        prefix.into()
    }
}

/// High-contrast theme foreground color for text drawn on a peer badge.
fn badge_text_color(bg: Hsla, cx: &App) -> Hsla {
    let theme = cx.theme();
    let (dark, light) = if theme.is_dark() {
        (theme.background, theme.foreground)
    } else {
        (theme.foreground, theme.background)
    };
    if bg.l > 0.58 { dark } else { light }
}

/// Draws `marks` over the text of `input` as bars as tall as a line, a left-edge
/// line indicator, and a compact user badge beside each bar, in each person's
/// color: a layer to put over the input, which it covers. Each bar and badge is
/// placed where the input laid its text out in this frame, and clipped to the
/// layer.
pub fn caret_layer<M: gpui_kit::base::input::InputModeKind>(
    input: &Entity<gpui_kit::base::input::InputBaseState<M>>,
    marks: Vec<CaretMark>,
) -> impl IntoElement {
    let input = input.clone();
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| {
            let positioned: Vec<_> = {
                let input = input.read(cx);
                marks
                    .iter()
                    .filter_map(|mark| {
                        let at = input.range_to_bounds(&(mark.at..mark.at))?;
                        Some((at, mark))
                    })
                    .collect()
            };
            let mut font = window.text_style().font();
            font.weight = FontWeight::MEDIUM;
            let font_size = px(10.5);
            let badge_h = px(15.);
            let pad_x = px(5.);
            let badge_gap_x = px(4.);
            let badge_gap_y = px(2.);
            let line_bar_w = px(3.);
            let mut line_slots: Vec<f32> = Vec::with_capacity(positioned.len());
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                for (at, mark) in positioned {
                    let top_f: f32 = at.top().into();
                    let slot = line_slots
                        .iter()
                        .filter(|&&y| (y - top_f).abs() < 2.0)
                        .count() as f32;
                    line_slots.push(top_f);
                    window.paint_quad(
                        fill(
                            Bounds::new(
                                point(bounds.left() + px(1.) + px(4.) * slot, at.top()),
                                size(line_bar_w, at.size.height),
                            ),
                            mark.color.opacity(0.85),
                        )
                        .corner_radii(Corners::all(px(1.5))),
                    );

                    let width = px(2.);
                    let bar_left = at.left() - width / 2.;
                    window.paint_quad(fill(
                        Bounds::new(point(bar_left, at.top()), size(width, at.size.height)),
                        mark.color,
                    ));
                    if mark.name.is_empty() {
                        continue;
                    }
                    let run = TextRun {
                        len: mark.name.len(),
                        font: font.clone(),
                        color: badge_text_color(mark.color, cx),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let shaped =
                        window
                            .text_system()
                            .shape_line(mark.name.clone(), font_size, &[run], None);
                    let badge_w = shaped.width + pad_x * 2.;
                    let badge_x = (bar_left + width + badge_gap_x)
                        .min(bounds.right() - badge_w - px(2.))
                        .max(bounds.left() + px(2.));
                    let badge_y = (at.top() - badge_h - badge_gap_y).max(bounds.top() + px(1.));
                    window.paint_quad(
                        fill(
                            Bounds::new(point(badge_x, badge_y), size(badge_w, badge_h)),
                            mark.color,
                        )
                        .corner_radii(Corners::all(px(3.))),
                    );
                    let text_y = badge_y + (badge_h - font_size) / 2. - px(1.);
                    let _ = shaped.paint(
                        point(badge_x + pad_x, text_y),
                        font_size,
                        gpui_kit::TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                }
            });
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update(device: &str, head: usize) -> PresenceUpdate {
        PresenceUpdate {
            workspace: ItemId([1; 16]),
            resource: ItemId([2; 16]),
            device: device.into(),
            person: Person::Member {
                account: ItemId([3; 16]),
                email: Some(format!("{device}@example.com")),
            },
            anchor: head,
            head,
            view_presence: None,
        }
    }

    #[test]
    fn carets_keep_their_color_and_expire() {
        let mut peers = Peers::default();
        peers.update(update("b", 1));
        peers.update(update("a", 2));
        peers.update(update("b", 3));
        let document = (ItemId([1; 16]), ItemId([2; 16]));
        let carets = peers.of(document);
        assert_eq!(carets.len(), 2);
        assert_eq!(
            (carets[0].name.as_str(), carets[0].color),
            ("a@example.com", 1)
        );
        assert_eq!((carets[1].head, carets[1].color), (3, 0));
        assert!(!peers.tick());
        peers.update(update("a", 4));
        assert!(!peers.tick());
        assert!(peers.tick());
        assert_eq!(peers.of(document).len(), 1);
    }

    #[test]
    fn offsets_convert_between_bytes_and_characters() {
        let text = "日本語 text";
        assert_eq!(byte_offset(text, 2), 6);
        assert_eq!(char_offset(text, 6), 2);
        assert_eq!(char_offset(text, 7), 2);
        assert_eq!(byte_offset(text, 100), text.len());
    }
}
