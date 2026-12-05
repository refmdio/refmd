//! Applying the theme's rules to the named parts of the interface (themes
//! sections 4 and 8). A part is drawn by code that knows where it is, so it
//! names its chain of parts from the window down to itself; the rules that
//! match are computed once per chain and kept until the theme, its settings,
//! or the appearance changes. Colors that rules set are checked against the
//! background they are drawn on, and adjusted as the theme's tokens are.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui_kit::component::Theme;
use gpui_kit::*;

use super::appearance::Appearance;
use super::contrast::{contrast_ratio, with_contrast};
use super::theme_style::{Part, PartStyle, States};
use super::theme_values::{Background, BorderStyle, FontFamily, TextDecoration};

/// A part of a chain, owning its attributes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PartName {
    name: &'static str,
    states: States,
    attributes: Vec<(&'static str, SharedString)>,
}

impl PartName {
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            states: States::NONE,
            attributes: Vec::new(),
        }
    }

    pub fn state(mut self, state: States, on: bool) -> Self {
        self.states = self.states.with_if(state, on);
        self
    }

    pub fn attribute(mut self, name: &'static str, value: impl Into<SharedString>) -> Self {
        self.attributes.push((name, value.into()));
        self
    }
}

/// A chain of parts, from the window down to the part drawn.
pub type Chain = Vec<PartName>;

/// A chain of parts without states or attributes, such as
/// `chain(&["window", "status-bar"])`.
pub fn chain(names: &[&'static str]) -> Chain {
    names.iter().map(|name| PartName::new(name)).collect()
}

/// `parent` followed by `part`.
pub fn within(parent: &[PartName], part: PartName) -> Chain {
    let mut chain = parent.to_vec();
    chain.push(part);
    chain
}

/// The computed styles of chains, and the colors adjusted in them.
#[derive(Default)]
struct StyleCache {
    styles: RefCell<HashMap<(Chain, bool), Rc<PartStyle>>>,
    fonts: RefCell<Option<HashSet<String>>>,
    adjustments: RefCell<Vec<RuleAdjustment>>,
}

impl Global for StyleCache {}

/// A color of a rule the contrast check changed (themes section 8).
#[derive(Clone, Debug, PartialEq)]
pub struct RuleAdjustment {
    pub part: &'static str,
    pub ratio: f32,
}

/// Forgets the computed styles, after the theme, its settings, or the
/// appearance changed.
pub fn invalidate(cx: &mut App) {
    cx.set_global(StyleCache::default());
}

/// The colors of rules the contrast check adjusted so far.
pub fn adjustments(cx: &App) -> Vec<RuleAdjustment> {
    cx.try_global::<StyleCache>()
        .map(|cache| cache.adjustments.borrow().clone())
        .unwrap_or_default()
}

/// The style the theme's rules give the last part of `chain`, with its
/// colors checked; empty without a theme stylesheet.
pub fn style_of(chain: &[PartName], cx: &App) -> Rc<PartStyle> {
    let Some(stylesheet) = Appearance::stylesheet(cx) else {
        return Rc::new(PartStyle::default());
    };
    if stylesheet.is_empty() {
        return Rc::new(PartStyle::default());
    }
    let dark = cx.theme_mode_is_dark();
    let key = (chain.to_vec(), dark);
    if let Some(cache) = cx.try_global::<StyleCache>()
        && let Some(style) = cache.styles.borrow().get(&key)
    {
        return style.clone();
    }
    let parts: Vec<Part> = chain
        .iter()
        .map(|part| Part {
            name: part.name,
            states: part.states,
            attributes: &[],
        })
        .collect();
    // Attributes borrow from the chain.
    let attributes: Vec<Vec<(&str, &str)>> = chain
        .iter()
        .map(|part| {
            part.attributes
                .iter()
                .map(|(name, value)| (*name, value.as_ref()))
                .collect()
        })
        .collect();
    let parts: Vec<Part> = parts
        .into_iter()
        .zip(&attributes)
        .map(|(part, attributes)| part.attributes(attributes))
        .collect();
    let mut style = stylesheet.style(&parts, dark, &Appearance::variables(cx));
    let adjusted = check_contrast(&mut style, chain, cx);
    let style = Rc::new(style);
    if let Some(cache) = cx.try_global::<StyleCache>() {
        if let Some(ratio) = adjusted {
            let part = chain.last().map(|part| part.name).unwrap_or_default();
            cache
                .adjustments
                .borrow_mut()
                .push(RuleAdjustment { part, ratio });
        }
        cache.styles.borrow_mut().insert(key, style.clone());
    }
    style
}

trait ThemeModeExt {
    fn theme_mode_is_dark(&self) -> bool;
}

impl ThemeModeExt for App {
    fn theme_mode_is_dark(&self) -> bool {
        Theme::global(self).mode.is_dark()
    }
}

/// Text and large text (themes section 8).
const TEXT: f32 = 4.5;
const LARGE_TEXT: f32 = 3.;

/// The background the design tokens give a part, by its name and those of
/// the parts it is in: the sidebar's, the status bar's, a tab bar's, an
/// overlay's, or the window's.
fn token_background(chain: &[PartName], cx: &App) -> Hsla {
    let theme = Theme::global(cx);
    for part in chain.iter().rev() {
        let color = match part.name {
            "sidebar" | "sidebar-header" | "tree" | "tree-item" | "workspace-switcher" => {
                theme.sidebar
            }
            "status-bar" => theme.status_bar,
            "tab-bar" | "tab" => theme.tab_bar,
            "dialog" | "sheet" | "command-palette" | "notification" => theme.popover,
            _ => continue,
        };
        return color;
    }
    theme.background
}

/// The opaque background the last part of `chain` is drawn on, without its
/// own: the nearest enclosing part's background color from a rule, or else
/// the token background of where the part is, over the window.
fn surroundings(chain: &[PartName], cx: &App) -> Vec<Hsla> {
    let theme = Theme::global(cx);
    let window = Hsla {
        a: 1.,
        ..theme.background
    };
    let over = |color: Hsla| {
        if color.a >= 1. {
            color
        } else {
            window.blend(color)
        }
    };
    for end in (1..chain.len()).rev() {
        match &style_of(&chain[..end], cx).background {
            Some(Background::Color(color)) => return vec![over(*color)],
            Some(Background::Gradient { from, to, .. }) => return vec![over(from.0), over(to.0)],
            // Text over an image keeps the ratio its tokens give it.
            Some(Background::Image { .. }) => break,
            None => {}
        }
    }
    vec![over(token_background(chain, cx))]
}

/// Makes the text color of `style` reach its ratio against the background it
/// is drawn on: the part's own background, or what surrounds it. Returns the
/// ratio when it adjusted the color.
fn check_contrast(style: &mut PartStyle, chain: &[PartName], cx: &App) -> Option<f32> {
    if style.color.is_none() && style.background.is_none() {
        return None;
    }
    let theme = Theme::global(cx);
    let around = surroundings(chain, cx);
    let base = around[0];
    let over = |color: Hsla| {
        if color.a >= 1. {
            color
        } else {
            base.blend(color)
        }
    };
    let backgrounds: Vec<Hsla> = match &style.background {
        Some(Background::Color(color)) => vec![over(*color)],
        Some(Background::Gradient { from, to, .. }) => vec![over(from.0), over(to.0)],
        Some(Background::Image { .. }) | None => around,
    };
    let text = style.color.unwrap_or(theme.foreground);
    let size = style.font_size.unwrap_or(f32::from(theme.font_size));
    let bold = style.font_weight.unwrap_or(400.) >= 700.;
    let ratio = if size >= 24. || bold && size >= 18.66 {
        LARGE_TEXT
    } else {
        TEXT
    };
    let opaque_text = over(text);
    if backgrounds
        .iter()
        .all(|background| contrast_ratio(opaque_text, *background) >= ratio)
    {
        return None;
    }
    style.color = Some(with_contrast(text, &backgrounds, ratio));
    Some(ratio)
}

/// The family to draw with: the first named family the client has, or the
/// theme's family for a generic one.
fn family(families: &[FontFamily], cx: &App) -> Option<SharedString> {
    let theme = Theme::global(cx);
    for family in families {
        match family {
            FontFamily::Named(name) => {
                if font_available(name, cx) {
                    return Some(SharedString::from(name.clone()));
                }
            }
            FontFamily::SansSerif | FontFamily::SystemUi | FontFamily::Serif => {
                return Some(theme.font_family.clone());
            }
            FontFamily::Monospace => return Some(theme.mono_font_family.clone()),
        }
    }
    None
}

fn font_available(name: &str, cx: &App) -> bool {
    if Appearance::font_families(cx).contains(name) {
        return true;
    }
    let Some(cache) = cx.try_global::<StyleCache>() else {
        return false;
    };
    let mut fonts = cache.fonts.borrow_mut();
    fonts
        .get_or_insert_with(|| cx.text_system().all_font_names().into_iter().collect())
        .contains(name)
}

/// Writes `style` into an element's style. Font sizes follow the user's
/// zoom, which scales the theme's font size from its default of 16 pixels.
pub fn refine(target: &mut StyleRefinement, style: &PartStyle, cx: &App) {
    let zoom = f32::from(Theme::global(cx).font_size) / 16.;
    match &style.background {
        Some(Background::Color(color)) => target.background = Some((*color).into()),
        Some(Background::Gradient { angle, from, to }) => {
            target.background = Some(
                linear_gradient(
                    *angle,
                    linear_color_stop(from.0, from.1),
                    linear_color_stop(to.0, to.1),
                )
                .into(),
            )
        }
        // Drawn by the area's background layer.
        Some(Background::Image { .. }) | None => {}
    }
    if let Some(color) = style.color {
        target.text.color = Some(color);
    }
    if let Some(families) = &style.font_family
        && let Some(family) = family(families, cx)
    {
        target.text.font_family = Some(family);
    }
    if let Some(size) = style.font_size {
        target.text.font_size = Some(px(size * zoom).into());
    }
    if let Some(weight) = style.font_weight {
        target.text.font_weight = Some(FontWeight(weight));
    }
    if let Some(italic) = style.italic {
        target.text.font_style = Some(if italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        });
    }
    if let Some(height) = style.line_height {
        target.text.line_height = Some(relative(height));
    }
    match style.text_decoration {
        Some(TextDecoration::Underline) => {
            target.text.underline = Some(UnderlineStyle {
                thickness: px(1.),
                ..Default::default()
            });
            target.text.strikethrough = None;
        }
        Some(TextDecoration::LineThrough) => {
            target.text.strikethrough = Some(StrikethroughStyle {
                thickness: px(1.),
                ..Default::default()
            });
            target.text.underline = None;
        }
        Some(TextDecoration::None) => {
            target.text.underline = None;
            target.text.strikethrough = None;
        }
        None => {}
    }
    if let Some(width) = style.border_width {
        let width: AbsoluteLength = px(width).into();
        target.border_widths.top = Some(width);
        target.border_widths.right = Some(width);
        target.border_widths.bottom = Some(width);
        target.border_widths.left = Some(width);
    }
    if let Some(color) = style.border_color {
        target.border_color = Some(color);
    }
    if let Some(border_style) = style.border_style {
        target.border_style = Some(match border_style {
            BorderStyle::Solid => gpui_kit::BorderStyle::Solid,
            BorderStyle::Dashed => gpui_kit::BorderStyle::Dashed,
        });
    }
    if let Some([top_left, top_right, bottom_right, bottom_left]) = style.border_radius {
        target.corner_radii.top_left = Some(px(top_left).into());
        target.corner_radii.top_right = Some(px(top_right).into());
        target.corner_radii.bottom_right = Some(px(bottom_right).into());
        target.corner_radii.bottom_left = Some(px(bottom_left).into());
    }
    if let Some(shadows) = &style.box_shadow {
        let text = style.color.unwrap_or(Theme::global(cx).foreground);
        target.box_shadow = Some(
            shadows
                .iter()
                .map(|shadow| BoxShadow {
                    color: shadow.color.unwrap_or(text),
                    offset: point(px(shadow.x), px(shadow.y)),
                    blur_radius: px(shadow.blur),
                    spread_radius: px(shadow.spread),
                    inset: shadow.inset,
                })
                .collect(),
        );
    }
    if let Some([top, right, bottom, left]) = style.padding {
        target.padding.top = Some(px(top).into());
        target.padding.right = Some(px(right).into());
        target.padding.bottom = Some(px(bottom).into());
        target.padding.left = Some(px(left).into());
    }
    if let Some(gap) = style.gap {
        target.gap.width = Some(px(gap).into());
        target.gap.height = Some(px(gap).into());
    }
    if let Some(opacity) = style.opacity {
        target.opacity = Some(opacity);
    }
}

/// The style of a part in a state, minus what it has without the state: the
/// refinement to apply while the state holds.
fn state_style(chain: &[PartName], state: States, cx: &App) -> Option<Rc<PartStyle>> {
    let mut stated = chain.to_vec();
    let last = stated.last_mut()?;
    if last.states.with(state) == last.states {
        return None;
    }
    last.states = last.states.with(state);
    let style = style_of(&stated, cx);
    let base = style_of(chain, cx);
    (*style != *base).then_some(style)
}

/// Theme styles for elements that name their part.
pub trait Themed: Styled + Sized {
    /// Applies the style the theme's rules give `chain`'s last part.
    fn themed(mut self, chain: &[PartName], cx: &App) -> Self {
        let style = style_of(chain, cx);
        if !style.is_empty() {
            refine(self.style(), &style, cx);
            // An area with an image shows it through its own background.
            if let Some(Background::Image { path, .. }) = &style.background
                && chain
                    .last()
                    .is_some_and(|part| super::theme_render::IMAGE_AREAS.contains(&part.name))
                && Appearance::image(path, cx).is_some()
            {
                self.style().background = Some(gpui_kit::transparent_black().into());
            }
        }
        self
    }
}

impl<T: Styled> Themed for T {}

/// Writes only the text properties of `style`: for an element inside a part
/// that the part's own element already styles.
fn refine_text(target: &mut StyleRefinement, style: &PartStyle, cx: &App) {
    let text_only = PartStyle {
        color: style.color,
        font_family: style.font_family.clone(),
        font_size: style.font_size,
        font_weight: style.font_weight,
        italic: style.italic,
        line_height: style.line_height,
        text_decoration: style.text_decoration,
        ..PartStyle::default()
    };
    refine(target, &text_only, cx);
}

/// Theme text styles for text inputs inside a part, such as the source
/// editor's text.
pub trait ThemedText: Styled + Sized {
    fn themed_text(mut self, chain: &[PartName], cx: &App) -> Self {
        let style = style_of(chain, cx);
        if !style.is_empty() {
            refine_text(self.style(), &style, cx);
        }
        self
    }
}

impl<T: Styled> ThemedText for T {}

/// The parts that rules can name but the client does not style yet: links,
/// list items, and tasks are drawn inline by the Markdown view, and other
/// editors' carets and selections are drawn as decorations of the text, in
/// each person's color (themes sections 4.3 and 5).
pub const NOT_APPLIED_YET: [&str; 5] = [
    "link",
    "list-item",
    "task",
    "presence-caret",
    "presence-selection",
];

/// The chain of an editor in a mode, as `editor[mode="…"]` in a pane.
pub fn editor_chain(mode: &'static str) -> Chain {
    vec![
        PartName::new("window"),
        PartName::new("pane"),
        PartName::new("editor").attribute("mode", mode),
    ]
}

/// The chain of a document's content in an editor mode.
pub fn content_chain(mode: &'static str) -> Chain {
    within(&editor_chain(mode), PartName::new("content"))
}

/// The part of a block of a document, by what it holds.
pub fn block_part(block: &super::blocks::Block, source: &str, plugin: bool) -> PartName {
    use super::blocks::BlockKind;
    match &block.kind {
        BlockKind::Heading => {
            let level = source
                .trim_start()
                .chars()
                .take_while(|c| *c == '#')
                .count()
                .clamp(1, 6);
            PartName::new("heading").attribute("level", level.to_string())
        }
        BlockKind::Paragraph => {
            let trimmed = source.trim();
            let image =
                trimmed.starts_with("![") && trimmed.ends_with(')') && !trimmed.contains('\n');
            PartName::new(if image { "image" } else { "paragraph" })
        }
        BlockKind::List => PartName::new("list"),
        BlockKind::Quote => PartName::new("blockquote"),
        BlockKind::Table => PartName::new("table"),
        BlockKind::Rule => PartName::new("rule"),
        BlockKind::Code { language } if plugin => {
            let formula = matches!(
                language.to_ascii_lowercase().as_str(),
                "math" | "latex" | "tex" | "katex"
            );
            PartName::new(if formula { "formula" } else { "diagram" })
        }
        BlockKind::Code { .. } => PartName::new("code-block"),
    }
}

/// The Markdown view with the styles rules give the parts it draws inside a
/// document (themes section 5): heading sizes, code blocks, inline code,
/// block quotes, and tables. `content` is the chain down to the document's
/// `content` part.
pub fn text_view(
    view: gpui_kit::component::text::TextView,
    content: &[PartName],
    cx: &App,
) -> gpui_kit::component::text::TextView {
    use gpui_kit::component::text::TextViewStyle;
    if Appearance::stylesheet(cx).is_none_or(|stylesheet| stylesheet.is_empty()) {
        return view;
    }
    let part = |name: &'static str| style_of(&within(content, PartName::new(name)), cx);
    let refinement = |style: &PartStyle| {
        let mut refinement = StyleRefinement::default();
        refine(&mut refinement, style, cx);
        refinement
    };
    let zoom = f32::from(Theme::global(cx).font_size) / 16.;
    let headings: Vec<Option<f32>> = (1..=6)
        .map(|level| {
            style_of(
                &within(
                    content,
                    PartName::new("heading").attribute("level", level.to_string()),
                ),
                cx,
            )
            .font_size
            .map(|size| size * zoom)
        })
        .collect();
    let mut style = TextViewStyle::default();
    if headings.iter().any(Option::is_some) {
        // Levels without a rule keep the view's proportions to the body text.
        let body = f32::from(Theme::global(cx).font_size);
        style = style.heading_font_size(move |level, _| {
            let default = match level {
                1 => 2.,
                2 => 1.5,
                3 => 1.25,
                4 => 1.125,
                _ => 1.,
            } * body;
            px(headings
                .get(usize::from(level.saturating_sub(1)))
                .copied()
                .flatten()
                .unwrap_or(default))
        });
    }
    let code_block = part("code-block");
    if !code_block.is_empty() {
        style = style.code_block(refinement(&code_block));
    }
    let table = part("table");
    if !table.is_empty() {
        style = style.table(refinement(&table));
    }
    let head = part("table-header");
    if !head.is_empty() {
        style = style.table_head(refinement(&head));
    }
    let cell = part("table-cell");
    if !cell.is_empty() {
        style.table_cell = refinement(&cell);
    }
    let mut view = view.style(style);
    let quote = part("blockquote");
    if !quote.is_empty() {
        view = view.blockquote_style(refinement(&quote));
    }
    let code = part("code");
    if !code.is_empty() {
        view = view.inline_code_style(refinement(&code));
    }
    view
}

/// Theme styles for interactive elements: also their `:hover` and `:active`
/// rules, which GPUI applies while the pointer is over or pressing them.
pub trait ThemedInteractive: Themed + StatefulInteractiveElement {
    fn themed_interactive(self, chain: &[PartName], cx: &App) -> Self {
        let mut element = self.themed(chain, cx);
        if let Some(hover) = state_style(chain, States::HOVER, cx) {
            let mut refinement = StyleRefinement::default();
            refine(&mut refinement, &hover, cx);
            element = element.hover(move |style| style.refined(refinement.clone()));
        }
        if let Some(active) = state_style(chain, States::ACTIVE, cx) {
            let mut refinement = StyleRefinement::default();
            refine(&mut refinement, &active, cx);
            element = element.active(move |style| style.refined(refinement.clone()));
        }
        element
    }
}

impl<T: Themed + StatefulInteractiveElement> ThemedInteractive for T {}

/// The background image layer of an area, to be its first child (themes
/// section 7).
pub fn area_layer(chain: &[PartName], window: &Window, cx: &App) -> Option<AnyElement> {
    let area = chain.last()?.name;
    let style = style_of(chain, cx);
    super::theme_render::background_layer(area, style.background.as_ref()?, window, cx)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::rc::Rc;

    use gpui_kit::component::Theme;
    use gpui_kit::{FontWeight, StyleRefinement, TestAppContext, px};

    use super::super::appearance::{Appearance, AppearanceHost, Mode};
    use super::super::contrast::contrast_ratio;
    use super::super::theme_package::testing::{archive, manifest};
    use super::super::theme_store::Source;
    use super::super::theme_style::States;
    use super::{Chain, PartName, TEXT, adjustments, refine, state_style, style_of};

    #[derive(Default)]
    struct Memory(std::cell::RefCell<HashMap<String, Vec<u8>>>);

    impl AppearanceHost for Memory {
        fn read(&self, name: &str) -> Option<Vec<u8>> {
            self.0.borrow().get(name).cloned()
        }

        fn write(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
            self.0.borrow_mut().insert(name.to_owned(), bytes.to_vec());
            Ok(())
        }

        fn remove(&self, name: &str) {
            self.0.borrow_mut().remove(name);
        }
    }

    async fn with_style(css: &str, cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            Appearance::init(Rc::new(Memory::default()), false, cx);
            Appearance::choose_mode(Mode::Light, None, cx);
        });
        let bytes = archive(&[
            ("theme.json", manifest("org.example.nord").as_bytes(), false),
            ("style.css", css.as_bytes(), false),
        ]);
        let mut async_cx = cx.to_async();
        Appearance::install(bytes, Source::File, false, &mut async_cx)
            .await
            .unwrap();
        cx.run_until_parked();
    }

    fn tree_item(selected: bool) -> Chain {
        vec![
            PartName::new("window"),
            PartName::new("sidebar"),
            PartName::new("tree"),
            PartName::new("tree-item")
                .attribute("kind", "document")
                .state(States::SELECTED, selected),
        ]
    }

    #[gpui_kit::test]
    async fn parts_get_their_rules_into_gpui_styles(cx: &mut TestAppContext) {
        with_style(
            r#"
            tree-item { padding: 2px 8px; border-radius: 6px; font-size: 20px; font-weight: 600 }
            tree-item:selected { background: #1d4ed8; color: #ffffff }
            tree-item:hover { background: #e5e7eb }
            "#,
            cx,
        )
        .await;
        cx.update(|cx| {
            let style = style_of(&tree_item(true), cx);
            assert_eq!(style.padding, Some([2., 8., 2., 8.]));
            let mut refinement = StyleRefinement::default();
            refine(&mut refinement, &style, cx);
            assert_eq!(refinement.padding.left, Some(px(8.).into()));
            assert_eq!(refinement.corner_radii.top_left, Some(px(6.).into()));
            assert_eq!(refinement.text.font_weight, Some(FontWeight(600.)));
            // Scaled with the theme's font size, 16 pixels by default.
            let zoom = f32::from(Theme::global(cx).font_size) / 16.;
            assert_eq!(refinement.text.font_size, Some(px(20. * zoom).into()));
            assert!(refinement.background.is_some());
            // The hover rule differs from the base: a refinement for it.
            assert!(state_style(&tree_item(false), States::HOVER, cx).is_some());
            assert!(state_style(&tree_item(false), States::ACTIVE, cx).is_none());
            // Computed once per chain.
            let again = style_of(&tree_item(true), cx);
            assert!(Rc::ptr_eq(&style, &again));
        });
    }

    #[gpui_kit::test]
    async fn colors_of_rules_are_checked_for_contrast(cx: &mut TestAppContext) {
        with_style(
            r#"
            tree-item:selected { background: #ffffff; color: #eeeeee }
            status-bar { color: #fafafa }
            "#,
            cx,
        )
        .await;
        cx.update(|cx| {
            let style = style_of(&tree_item(true), cx);
            let color = style.color.unwrap();
            assert!(contrast_ratio(color, gpui_kit::white()) >= TEXT);
            let status = style_of(&[PartName::new("window"), PartName::new("status-bar")], cx);
            // Measured against the status bar's own background.
            let bar = Theme::global(cx).status_bar;
            assert!(contrast_ratio(status.color.unwrap(), bar) >= TEXT);
            assert_eq!(adjustments(cx).len(), 2);
        });
    }

    #[gpui_kit::test]
    async fn colors_are_measured_against_what_surrounds_them(cx: &mut TestAppContext) {
        with_style(
            r#"
            sidebar { background: #000000 }
            tree-item { color: #111111 }
            "#,
            cx,
        )
        .await;
        cx.update(|cx| {
            let color = style_of(&tree_item(false), cx).color.unwrap();
            // Lightened to read on the sidebar's black, not the window's.
            assert!(contrast_ratio(color, gpui_kit::black()) >= TEXT);
        });
    }

    #[test]
    fn blocks_are_named_by_what_they_hold() {
        use super::super::blocks::split;
        use super::block_part;
        let text = "# Title\n\n### Third\n\nText.\n\n- one\n- two\n\n> quoted\n\n---\n\n| a |\n|---|\n| 1 |\n\n```rust\nfn main() {}\n```\n\n```mermaid\ngraph TD\n```\n\n```math\nx\n```\n\n![alt](refmd://attachment)\n";
        let blocks = split(text);
        let names: Vec<(String, Option<String>)> = blocks
            .iter()
            .map(|block| {
                let source = &text[block.range.clone()];
                let plugin = source.starts_with("```mermaid") || source.starts_with("```math");
                let part = block_part(block, source, plugin);
                let level = part
                    .attributes
                    .iter()
                    .find(|(name, _)| *name == "level")
                    .map(|(_, value)| value.to_string());
                (part.name.to_owned(), level)
            })
            .collect();
        let expected = [
            ("heading", Some("1")),
            ("heading", Some("3")),
            ("paragraph", None),
            ("list", None),
            ("blockquote", None),
            ("rule", None),
            ("table", None),
            ("code-block", None),
            ("diagram", None),
            ("formula", None),
            ("image", None),
        ];
        let expected: Vec<(String, Option<String>)> = expected
            .iter()
            .map(|(name, level)| (name.to_string(), level.map(str::to_owned)))
            .collect();
        assert_eq!(names, expected);
    }

    #[gpui_kit::test]
    async fn without_a_theme_stylesheet_nothing_changes(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            Appearance::init(Rc::new(Memory::default()), false, cx);
            assert!(style_of(&tree_item(true), cx).is_empty());
        });
    }
}
