//! Other people's carets and selections in the open documents: who is where,
//! in which color, and how the editors draw them.

use std::collections::BTreeMap;
use std::ops::Range;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::input::TextDecoration;
use gpui_kit::{
    App, Bounds, ContentMask, Entity, HighlightStyle, Hsla, IntoElement, Styled as _, canvas, fill,
    point, px, size,
};

#[cfg(test)]
use super::model::Person;
use super::model::{ItemId, PresenceUpdate};

/// How often this device repeats its caret while a document stays open, and
/// how often stale carets are dropped, in seconds.
pub const HEARTBEAT_SECONDS: u64 = 10;
/// A caret not repeated for this many heartbeats is no longer shown.
const STALE_TICKS: u64 = 3;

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
    tick: u64,
}

impl Peers {
    pub fn update(&mut self, update: PresenceUpdate) {
        let next = self.colors.len();
        let color = *self.colors.entry(update.device.clone()).or_insert(next);
        self.documents
            .entry((update.workspace, update.resource))
            .or_default()
            .insert(
                update.device.clone(),
                Caret {
                    device: update.device,
                    name: update.person.name(),
                    anchor: update.anchor,
                    head: update.head,
                    color,
                    seen: self.tick,
                },
            );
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

/// The color of a person, from the theme's categorical colors.
pub fn color(index: usize, cx: &App) -> Hsla {
    let theme = cx.theme();
    [
        theme.chart_1,
        theme.chart_2,
        theme.chart_3,
        theme.chart_4,
        theme.chart_5,
    ][index % 5]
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
/// the text, and their color.
#[derive(Clone, Debug, PartialEq)]
pub struct CaretMark {
    pub at: usize,
    pub color: Hsla,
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
        })
        .collect()
}

/// Draws `marks` over the text of `input` as bars as tall as a line, like
/// the reader's own caret but in each person's color: a layer to put over
/// the input, which it covers. Each bar is placed where the input laid its
/// text out in this frame, and clipped to the layer.
pub fn caret_layer<M: gpui_kit::base::input::InputModeKind>(
    input: &Entity<gpui_kit::base::input::InputBaseState<M>>,
    marks: Vec<CaretMark>,
) -> impl IntoElement {
    let input = input.clone();
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| {
            let input = input.read(cx);
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                for mark in &marks {
                    let Some(at) = input.range_to_bounds(&(mark.at..mark.at)) else {
                        continue;
                    };
                    let width = px(2.);
                    window.paint_quad(fill(
                        Bounds::new(
                            point(at.left() - width / 2., at.top()),
                            size(width, at.size.height),
                        ),
                        mark.color,
                    ));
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
