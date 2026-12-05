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
    let adjusted = check_contrast(&mut style, cx);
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

/// Makes the text color of `style` reach its ratio against the background it
/// is drawn on: the part's own background, over the window's, or the
/// window's. Returns the ratio when it adjusted the color.
fn check_contrast(style: &mut PartStyle, cx: &App) -> Option<f32> {
    if style.color.is_none() && style.background.is_none() {
        return None;
    }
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
    let backgrounds: Vec<Hsla> = match &style.background {
        Some(Background::Color(color)) => vec![over(*color)],
        Some(Background::Gradient { from, to, .. }) => vec![over(from.0), over(to.0)],
        // An image's colors are unknown; the text keeps the window's ratio.
        Some(Background::Image { .. }) | None => vec![window],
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
        }
        self
    }
}

impl<T: Styled> Themed for T {}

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
            let window = Theme::global(cx).background;
            assert!(contrast_ratio(status.color.unwrap(), window) >= TEXT);
            assert_eq!(adjustments(cx).len(), 2);
        });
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
