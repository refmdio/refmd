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
use super::theme_style::{Part, PartStyle, States, Stylesheet};
use super::theme_values::{
    Align, Background, BorderStyle, Cursor, Display, FlexDirection, FlexWrap, FontFamily, Length,
    LineHeight, Overflow, Position, TextAlign, TextDecoration,
};

/// A part of a chain, owning its attributes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PartName {
    name: &'static str,
    states: States,
    attributes: Vec<(&'static str, SharedString)>,
    /// A part that themes cannot hide, move, or make illegible (themes
    /// section 8), as are the parts inside it.
    protected: bool,
}

impl PartName {
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            states: States::NONE,
            attributes: Vec::new(),
            protected: false,
        }
    }

    /// Marks the part as protected (themes section 8): a security warning,
    /// a code to compare, or a confirmation. Rules cannot change its layout,
    /// visibility, opacity, or type, and its colors always keep their
    /// contrast.
    pub fn protected(mut self) -> Self {
        self.protected = true;
        self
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
    plugin_styles: RefCell<HashMap<PluginKey, Rc<PartStyle>>>,
    fonts: RefCell<Option<HashSet<String>>>,
    adjustments: RefCell<Vec<RuleAdjustment>>,
}

impl Global for StyleCache {}

/// A color of a rule below the minimum contrast (themes section 8), and
/// whether it was raised to it.
#[derive(Clone, Debug, PartialEq)]
pub struct RuleAdjustment {
    pub part: &'static str,
    pub ratio: f32,
    pub applied: bool,
}

/// The parts that hold protected parts drawn inside them: rules cannot hide,
/// move, or fade them either.
const ENCLOSES_PROTECTED: [&str; 1] = ["window"];

/// Removes what could hide, move, cover, or fade a part.
fn strip_layout(style: &mut PartStyle) {
    style.display = None;
    style.visible = None;
    style.opacity = None;
    style.overflow_x = None;
    style.overflow_y = None;
    style.position = None;
    style.inset = [None; 4];
    style.width = None;
    style.height = None;
    style.min_width = None;
    style.min_height = None;
    style.max_width = None;
    style.max_height = None;
    style.aspect_ratio = None;
    style.margin = [None; 4];
    style.padding = [None; 4];
    style.row_gap = None;
    style.column_gap = None;
    style.flex_direction = None;
    style.flex_wrap = None;
    style.flex_grow = None;
    style.flex_shrink = None;
    style.flex_basis = None;
    style.align_items = None;
    style.align_self = None;
    style.align_content = None;
    style.justify_content = None;
    style.line_clamp = None;
    style.ellipsis = None;
}

/// Removes, further, what could make a protected part's text unreadable:
/// its size, line height, family, and an image behind it.
fn strip_for_protected(style: &mut PartStyle) {
    strip_layout(style);
    style.font_size = None;
    style.line_height = None;
    style.font_family = None;
    style.wrap = None;
    if matches!(style.background, Some(Background::Image { .. })) {
        style.background = None;
    }
}

/// Forgets the computed styles, after the theme, its settings, or the
/// appearance changed.
pub fn invalidate(cx: &mut App) {
    cx.set_global(StyleCache::default());
}

/// Calls `changed` whenever the computed styles are forgotten: after the
/// theme, its settings, its rules, or the appearance changed.
pub fn observe_rules(changed: fn(&mut App), cx: &mut App) {
    cx.observe_global::<StyleCache>(changed).detach();
}

/// A plugin's part: its name and attributes, such as `variant`.
pub type PluginPart = (SharedString, Vec<(SharedString, SharedString)>);

/// The key of a plugin part's computed style.
type PluginKey = (Chain, Vec<PluginPart>, Option<u64>, bool);

/// The style of the last of a plugin view's parts (themes section 10):
/// `chain` is the client's parts down to `plugin-view[id]`, `parts` the
/// plugin's own below it, by name with their attributes. The plugin's
/// stylesheet applies first, then the theme's rules (the values of its
/// settings among their variables); colors are measured, and raised when
/// the user enforces the minimum contrast, as for the client's parts.
/// Plugin views hold no protected parts.
pub fn plugin_style_of(
    chain: &[PartName],
    parts: &[PluginPart],
    plugin_sheet: Option<&Stylesheet>,
    cx: &App,
) -> Rc<PartStyle> {
    let theme_sheet = Appearance::stylesheet(cx).filter(|sheet| !sheet.is_empty());
    let plugin_sheet = plugin_sheet.filter(|sheet| !sheet.is_empty());
    if (theme_sheet.is_none() && plugin_sheet.is_none()) || parts.is_empty() {
        return Rc::new(PartStyle::default());
    }
    let dark = cx.theme_mode_is_dark();
    let key: PluginKey = (
        chain.to_vec(),
        parts.to_vec(),
        plugin_sheet.map(Stylesheet::id),
        dark,
    );
    if let Some(cache) = cx.try_global::<StyleCache>()
        && let Some(style) = cache.plugin_styles.borrow().get(&key)
    {
        return style.clone();
    }
    let attributes: Vec<Vec<(&str, &str)>> = chain
        .iter()
        .map(|part| {
            part.attributes
                .iter()
                .map(|(name, value)| (*name, value.as_ref()))
                .collect()
        })
        .chain(parts.iter().map(|(_, attributes)| {
            attributes
                .iter()
                .map(|(name, value)| (name.as_ref(), value.as_ref()))
                .collect()
        }))
        .collect();
    let names: Vec<(&str, States)> = chain
        .iter()
        .map(|part| (part.name, part.states))
        .chain(parts.iter().map(|(name, _)| (name.as_ref(), States::NONE)))
        .collect();
    let all: Vec<Part> = names
        .iter()
        .zip(&attributes)
        .map(|((name, states), attributes)| Part::new(name).states(*states).attributes(attributes))
        .collect();
    let variables = Appearance::variables(cx);
    let mut style = plugin_sheet
        .map(|sheet| sheet.style(&all, dark, &variables))
        .unwrap_or_default();
    if let Some(theme) = &theme_sheet {
        style.overlay(&theme.style(&all, dark, &variables));
    }
    let apply = Appearance::enforce_contrast(cx);
    let shortfall = check_contrast(&mut style, chain, apply, cx);
    let style = Rc::new(style);
    if let Some(cache) = cx.try_global::<StyleCache>() {
        if let Some(ratio) = shortfall {
            let adjustment = RuleAdjustment {
                part: PLUGIN_PART,
                ratio,
                applied: apply,
            };
            let mut adjustments = cache.adjustments.borrow_mut();
            if !adjustments.contains(&adjustment) {
                adjustments.push(adjustment);
            }
        }
        cache.plugin_styles.borrow_mut().insert(key, style.clone());
    }
    style
}

/// The name under which shortfalls in plugin views are listed.
const PLUGIN_PART: &str = "plugin-view";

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
    let mut style = rules_for(&stylesheet, chain, dark, cx);
    let protected = chain.iter().any(|part| part.protected);
    if protected {
        strip_for_protected(&mut style);
    } else if chain
        .last()
        .is_some_and(|part| ENCLOSES_PROTECTED.contains(&part.name))
    {
        strip_layout(&mut style);
    }
    // Colors below the minimum contrast are raised for protected parts, and
    // for any part when the user asks; otherwise they are only reported.
    let apply = protected || Appearance::enforce_contrast(cx);
    let shortfall = check_contrast(&mut style, chain, apply, cx);
    let style = Rc::new(style);
    if let Some(cache) = cx.try_global::<StyleCache>() {
        if let Some(ratio) = shortfall {
            let part = chain.last().map(|part| part.name).unwrap_or_default();
            let mut adjustments = cache.adjustments.borrow_mut();
            let adjustment = RuleAdjustment {
                part,
                ratio,
                applied: apply,
            };
            if !adjustments.contains(&adjustment) {
                adjustments.push(adjustment);
            }
        }
        cache.styles.borrow_mut().insert(key, style.clone());
    }
    style
}

/// What the rules of `stylesheet` give the last part of `chain`, unchecked.
fn rules_for(stylesheet: &Stylesheet, chain: &[PartName], dark: bool, cx: &App) -> PartStyle {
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
    let parts: Vec<Part> = chain
        .iter()
        .zip(&attributes)
        .map(|(part, attributes)| {
            Part {
                name: part.name,
                states: part.states,
                attributes: &[],
            }
            .attributes(attributes)
        })
        .collect();
    stylesheet.style(&parts, dark, &Appearance::variables(cx))
}

/// What the theme's rules give the last part of `chain`, with its colors
/// unchecked, for parts measured where they are drawn, as highlighted code
/// is (themes section 8); empty without a theme stylesheet.
pub fn unchecked_style_of(chain: &[PartName], cx: &App) -> PartStyle {
    match Appearance::stylesheet(cx) {
        Some(stylesheet) if !stylesheet.is_empty() => {
            rules_for(&stylesheet, chain, cx.theme_mode_is_dark(), cx)
        }
        _ => PartStyle::default(),
    }
}

/// The backgrounds highlighted code is drawn on (themes section 8): code
/// blocks in the view and in rendered editing, in the `muted` token or as
/// rules set `code-block`, and the text of plain Markdown.
pub fn code_backgrounds(cx: &App) -> Vec<Hsla> {
    let theme = Theme::global(cx);
    let mut backgrounds = Vec::new();
    for mode in ["preview", "rendered"] {
        let chain = within(&content_chain(mode), PartName::new("code-block"));
        let around = surroundings(&chain, cx);
        let over = |color: Hsla| {
            if color.a >= 1. {
                color
            } else {
                around[0].blend(color)
            }
        };
        match &style_of(&chain, cx).background {
            Some(Background::Color(color)) => backgrounds.push(over(*color)),
            Some(Background::Gradient { from, to, .. }) => {
                backgrounds.extend([over(from.0), over(to.0)])
            }
            Some(Background::Image { .. }) | None => backgrounds.push(over(theme.muted)),
        }
    }
    // Plain Markdown's text is drawn on what surrounds it.
    backgrounds.extend(surroundings(
        &within(&editor_chain("source"), PartName::new("line-number")),
        cx,
    ));
    backgrounds.dedup();
    backgrounds
}

/// How rules draw the line numbers of plain Markdown (`line-number`): their
/// color, measured against the text's background, family, and size in
/// pixels at the user's zoom.
pub fn line_numbers(cx: &App) -> (Option<Hsla>, Option<SharedString>, Option<Pixels>) {
    let style = style_of(
        &within(&editor_chain("source"), PartName::new("line-number")),
        cx,
    );
    let zoom = f32::from(Theme::global(cx).font_size) / 16.;
    (
        style.color,
        style
            .font_family
            .as_ref()
            .and_then(|families| family(families, cx)),
        style.font_size.map(|size| px(size * zoom)),
    )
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
/// the parts it is in: the window's frame around documents (the sidebars,
/// the tabs, and the status bar), an overlay's, or the window's.
fn token_background(chain: &[PartName], cx: &App) -> Hsla {
    let theme = Theme::global(cx);
    for part in chain.iter().rev() {
        let color = match part.name {
            "sidebar" | "sidebar-header" | "tree" | "tree-item" | "workspace-switcher"
            | "ribbon" | "status-bar" | "tab-bar" | "tab" => theme.sidebar,
            "dialog" | "command-palette" | "notification" => theme.popover,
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

/// Measures the text color of `style` against the background it is drawn
/// on: the part's own background, or what surrounds it. Returns the ratio
/// it falls short of, and with `apply` raises the color to it.
fn check_contrast(style: &mut PartStyle, chain: &[PartName], apply: bool, cx: &App) -> Option<f32> {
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
    if apply {
        style.color = Some(with_contrast(text, &backgrounds, ratio));
    }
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

/// A length as GPUI takes it.
/// Lengths relative to the font size or the view are resolved before, in
/// plugin views, the only parts that take them.
fn gpui_length(length: Length) -> gpui_kit::Length {
    match length {
        Length::Px(value) => px(value).into(),
        Length::Fraction(value) => relative(value).into(),
        Length::Auto | Length::ViewWidth(_) | Length::ViewHeight(_) => auto(),
        Length::Em(value) => px(value * 16.).into(),
    }
}

/// A length that cannot be automatic, as GPUI takes it; automatic is zero.
fn gpui_definite(length: Length) -> DefiniteLength {
    match length {
        Length::Px(value) => px(value).into(),
        Length::Fraction(value) => relative(value),
        Length::Auto | Length::ViewWidth(_) | Length::ViewHeight(_) => px(0.).into(),
        Length::Em(value) => px(value * 16.).into(),
    }
}

fn gpui_align(align: Align) -> AlignItems {
    match align {
        Align::Start => AlignItems::Start,
        Align::End => AlignItems::End,
        Align::FlexStart => AlignItems::FlexStart,
        Align::FlexEnd => AlignItems::FlexEnd,
        Align::Center => AlignItems::Center,
        Align::Baseline => AlignItems::Baseline,
        // Distributions are for content; for items they stretch.
        Align::Stretch | Align::SpaceBetween | Align::SpaceAround | Align::SpaceEvenly => {
            AlignItems::Stretch
        }
    }
}

fn gpui_content(align: Align) -> AlignContent {
    match align {
        Align::Start => AlignContent::Start,
        Align::End => AlignContent::End,
        Align::FlexStart => AlignContent::FlexStart,
        Align::FlexEnd => AlignContent::FlexEnd,
        Align::Center | Align::Baseline => AlignContent::Center,
        Align::Stretch => AlignContent::Stretch,
        Align::SpaceBetween => AlignContent::SpaceBetween,
        Align::SpaceAround => AlignContent::SpaceAround,
        Align::SpaceEvenly => AlignContent::SpaceEvenly,
    }
}

fn gpui_overflow(overflow: Overflow) -> gpui_kit::Overflow {
    match overflow {
        Overflow::Visible => gpui_kit::Overflow::Visible,
        Overflow::Hidden => gpui_kit::Overflow::Hidden,
        Overflow::Clip => gpui_kit::Overflow::Clip,
        Overflow::Scroll => gpui_kit::Overflow::Scroll,
    }
}

fn gpui_cursor(cursor: Cursor) -> CursorStyle {
    match cursor {
        Cursor::Default => CursorStyle::Arrow,
        Cursor::Pointer => CursorStyle::PointingHand,
        Cursor::Text => CursorStyle::IBeam,
        Cursor::Crosshair => CursorStyle::Crosshair,
        Cursor::Grab => CursorStyle::OpenHand,
        Cursor::Grabbing => CursorStyle::ClosedHand,
        Cursor::NotAllowed => CursorStyle::OperationNotAllowed,
        Cursor::ColumnResize => CursorStyle::ResizeColumn,
        Cursor::RowResize => CursorStyle::ResizeRow,
        Cursor::HorizontalResize => CursorStyle::ResizeLeftRight,
        Cursor::VerticalResize => CursorStyle::ResizeUpDown,
        Cursor::ContextMenu => CursorStyle::ContextualMenu,
        Cursor::Copy => CursorStyle::DragCopy,
        Cursor::Alias => CursorStyle::DragLink,
    }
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
    match style.line_height {
        Some(LineHeight::Multiple(multiple)) => target.text.line_height = Some(relative(multiple)),
        Some(LineHeight::Px(pixels)) => target.text.line_height = Some(px(pixels * zoom).into()),
        None => {}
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
    if let Some(align) = style.text_align {
        target.text.text_align = Some(match align {
            TextAlign::Left => gpui_kit::TextAlign::Left,
            TextAlign::Center => gpui_kit::TextAlign::Center,
            TextAlign::Right => gpui_kit::TextAlign::Right,
        });
    }
    if let Some(wrap) = style.wrap {
        target.text.white_space = Some(if wrap {
            WhiteSpace::Normal
        } else {
            WhiteSpace::Nowrap
        });
    }
    if let Some(ellipsis) = style.ellipsis {
        target.text.text_overflow = ellipsis.then(|| TextOverflow::Truncate("…".into()));
    }
    if let Some(lines) = style.line_clamp {
        target.text.line_clamp = lines;
    }
    let [top, right, bottom, left] = style.border_width;
    let width = |value: Option<f32>| value.map(|value| AbsoluteLength::from(px(value)));
    if top.is_some() {
        target.border_widths.top = width(top);
    }
    if right.is_some() {
        target.border_widths.right = width(right);
    }
    if bottom.is_some() {
        target.border_widths.bottom = width(bottom);
    }
    if left.is_some() {
        target.border_widths.left = width(left);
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
    let [top, right, bottom, left] = style.padding;
    if let Some(value) = top {
        target.padding.top = Some(gpui_definite(value));
    }
    if let Some(value) = right {
        target.padding.right = Some(gpui_definite(value));
    }
    if let Some(value) = bottom {
        target.padding.bottom = Some(gpui_definite(value));
    }
    if let Some(value) = left {
        target.padding.left = Some(gpui_definite(value));
    }
    let [top, right, bottom, left] = style.margin;
    if let Some(value) = top {
        target.margin.top = Some(gpui_length(value));
    }
    if let Some(value) = right {
        target.margin.right = Some(gpui_length(value));
    }
    if let Some(value) = bottom {
        target.margin.bottom = Some(gpui_length(value));
    }
    if let Some(value) = left {
        target.margin.left = Some(gpui_length(value));
    }
    let [top, right, bottom, left] = style.inset;
    if let Some(value) = top {
        target.inset.top = Some(gpui_length(value));
    }
    if let Some(value) = right {
        target.inset.right = Some(gpui_length(value));
    }
    if let Some(value) = bottom {
        target.inset.bottom = Some(gpui_length(value));
    }
    if let Some(value) = left {
        target.inset.left = Some(gpui_length(value));
    }
    if let Some(gap) = style.column_gap {
        target.gap.width = Some(gpui_definite(gap));
    }
    if let Some(gap) = style.row_gap {
        target.gap.height = Some(gpui_definite(gap));
    }
    if let Some(opacity) = style.opacity {
        target.opacity = Some(opacity);
    }
    if let Some(display) = style.display {
        target.display = Some(match display {
            Display::Block => gpui_kit::Display::Block,
            Display::Flex => gpui_kit::Display::Flex,
            Display::Grid => gpui_kit::Display::Grid,
            Display::None => gpui_kit::Display::None,
        });
    }
    if let Some(visible) = style.visible {
        target.visibility = Some(if visible {
            Visibility::Visible
        } else {
            Visibility::Hidden
        });
    }
    if let Some(overflow) = style.overflow_x {
        target.overflow.x = Some(gpui_overflow(overflow));
    }
    if let Some(overflow) = style.overflow_y {
        target.overflow.y = Some(gpui_overflow(overflow));
    }
    if let Some(position) = style.position {
        target.position = Some(match position {
            Position::Relative => gpui_kit::Position::Relative,
            Position::Absolute => gpui_kit::Position::Absolute,
        });
    }
    if let Some(width) = style.width {
        target.size.width = Some(gpui_length(width));
    }
    if let Some(height) = style.height {
        target.size.height = Some(gpui_length(height));
    }
    if let Some(width) = style.min_width {
        target.min_size.width = Some(gpui_length(width));
    }
    if let Some(height) = style.min_height {
        target.min_size.height = Some(gpui_length(height));
    }
    if let Some(width) = style.max_width {
        target.max_size.width = Some(gpui_length(width));
    }
    if let Some(height) = style.max_height {
        target.max_size.height = Some(gpui_length(height));
    }
    if let Some(ratio) = style.aspect_ratio {
        target.aspect_ratio = ratio;
    }
    if let Some(direction) = style.flex_direction {
        target.flex_direction = Some(match direction {
            FlexDirection::Row => gpui_kit::FlexDirection::Row,
            FlexDirection::Column => gpui_kit::FlexDirection::Column,
            FlexDirection::RowReverse => gpui_kit::FlexDirection::RowReverse,
            FlexDirection::ColumnReverse => gpui_kit::FlexDirection::ColumnReverse,
        });
    }
    if let Some(wrap) = style.flex_wrap {
        target.flex_wrap = Some(match wrap {
            FlexWrap::NoWrap => gpui_kit::FlexWrap::NoWrap,
            FlexWrap::Wrap => gpui_kit::FlexWrap::Wrap,
            FlexWrap::WrapReverse => gpui_kit::FlexWrap::WrapReverse,
        });
    }
    if let Some(grow) = style.flex_grow {
        target.flex_grow = Some(grow);
    }
    if let Some(shrink) = style.flex_shrink {
        target.flex_shrink = Some(shrink);
    }
    if let Some(basis) = style.flex_basis {
        target.flex_basis = Some(gpui_length(basis));
    }
    if let Some(align) = style.align_items {
        target.align_items = Some(gpui_align(align));
    }
    if let Some(align) = style.align_self {
        target.align_self = Some(gpui_align(align));
    }
    if let Some(align) = style.align_content {
        target.align_content = Some(gpui_content(align));
    }
    if let Some(justify) = style.justify_content {
        target.justify_content = Some(gpui_content(justify));
    }
    if let Some(cursor) = style.cursor {
        target.mouse_cursor = Some(gpui_cursor(cursor));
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

/// The chain of a panel, such as members, sharing, or the audit log, in a
/// dialog;
/// `protected` for a panel that shows codes, safety numbers, or permission
/// prompts (themes section 8).
pub fn panel_chain(protected: bool) -> Chain {
    let panel = PartName::new("panel");
    vec![
        PartName::new("window"),
        PartName::new("dialog"),
        if protected { panel.protected() } else { panel },
    ]
}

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

/// The part of a rendered unit of a document, by what it holds.
pub fn block_part(
    kind: &super::rendered_markdown::LiveUnitKind,
    source: &str,
    plugin: bool,
) -> PartName {
    use super::rendered_markdown::LiveUnitKind;
    match kind {
        LiveUnitKind::Heading(level) => {
            PartName::new("heading").attribute("level", (*level).clamp(1, 6).to_string())
        }
        LiveUnitKind::Paragraph => {
            let trimmed = source.trim();
            let image =
                trimmed.starts_with("![") && trimmed.ends_with(')') && !trimmed.contains('\n');
            PartName::new(if image { "image" } else { "paragraph" })
        }
        LiveUnitKind::ListItem { .. } => PartName::new("list"),
        LiveUnitKind::Quote { .. } | LiveUnitKind::Callout { .. } => PartName::new("blockquote"),
        LiveUnitKind::Table => PartName::new("table"),
        LiveUnitKind::Rule => PartName::new("rule"),
        LiveUnitKind::Code { language } if plugin => {
            let formula = matches!(
                language.to_ascii_lowercase().as_str(),
                "math" | "latex" | "tex" | "katex"
            );
            PartName::new(if formula { "formula" } else { "diagram" })
        }
        LiveUnitKind::MathBlock => PartName::new("formula"),
        LiveUnitKind::Code { .. }
        | LiveUnitKind::CodeFenceOpen { .. }
        | LiveUnitKind::CodeLine { .. }
        | LiveUnitKind::CodeFenceClose { .. } => PartName::new("code-block"),
        LiveUnitKind::Image(_) => PartName::new("image"),
        LiveUnitKind::FrontMatter => PartName::new("properties"),
        LiveUnitKind::Blank | LiveUnitKind::Embed(_) | LiveUnitKind::FootnoteDef { .. } => {
            PartName::new("paragraph")
        }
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
    // A code block's language is not written over it: its label would take
    // a row of space above the code, and the highlighting shows the
    // language. Actions in the label's corner, here none, replace it.
    let view = view.code_block_actions(|_, _, _| gpui_kit::Empty);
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

/// The colors of protected surfaces (themes section 8): the theme's own,
/// raised to the minimum contrast, whatever the theme and the user's
/// settings. Protected surfaces set these themselves, so that a theme stays
/// free everywhere else.
pub fn safe_colors(cx: &App) -> gpui_kit::component::ThemeColor {
    super::contrast::adjusted(&Theme::global(cx).colors, true).0
}

/// A container for a protected surface: a security warning, a code to
/// compare, a permission prompt, or a confirmation. It draws its own
/// background, text, and border in [`safe_colors`], over whatever is behind
/// it, and takes no rules of the theme; content inside it that sets its own
/// colors should take them from [`safe_colors`] too, and buttons from
/// [`safe_button`].
pub fn protected_surface(overlay: bool, cx: &App) -> Div {
    let colors = safe_colors(cx);
    let (background, foreground) = if overlay {
        (colors.popover, colors.popover_foreground)
    } else {
        (colors.background, colors.foreground)
    };
    div()
        .bg(Hsla {
            a: 1.,
            ..background
        })
        .text_color(foreground)
        .border_color(colors.border)
        .pinned_sans()
}

/// Whether a protected surface with controls is shown: a protected dialog,
/// page, or confirmation, or the sign-in screen.
#[derive(Default)]
pub struct ProtectedShown(bool);

impl Global for ProtectedShown {}

impl ProtectedShown {
    pub fn active(cx: &App) -> bool {
        cx.try_global::<Self>().is_some_and(|shown| shown.0)
    }
}

/// Notes that a protected surface with controls is shown. GPUI Kit's
/// inputs, checkboxes, and switches draw their fields and indicators from
/// the theme, with no colors of their own to set, so while such a surface is
/// shown the theme's colors are raised to the minimum contrast everywhere
/// (themes section 8); [`release_protected_controls`] restores them.
pub fn protect_controls(cx: &mut App) {
    if ProtectedShown::active(cx) {
        return;
    }
    cx.set_global(ProtectedShown(true));
    cx.defer(super::contrast::guard);
}

/// Restores the theme's colors once no protected dialog is open:
/// called when the workbench is drawn, after sign-in and after an overlay
/// closes.
pub fn release_protected_controls(window: &mut Window, cx: &mut App) {
    use gpui_kit::component::WindowExt as _;
    if !ProtectedShown::active(cx) || window.has_active_dialog(cx) {
        return;
    }
    release(cx);
}

/// Restores the theme's colors when a protected page of an overlay that
/// stays open, such as the account page of the settings, gives way to
/// another page.
pub fn release_protected_page(cx: &mut App) {
    if ProtectedShown::active(cx) {
        release(cx);
    }
}

/// Restores the theme's colors.
fn release(cx: &mut App) {
    cx.set_global(ProtectedShown(false));
    cx.defer(|cx| Appearance::apply(None, cx));
}

/// The faces protected surfaces are drawn with, from the client's binary,
/// whatever the theme names (themes section 8). Theme fonts cannot take
/// their names (`shared::theme_fonts`).
pub const PINNED_SANS: &str = "IBM Plex Sans";

/// The faces that draw what the interface's faces lack, such as Japanese,
/// in the order tried: each platform's sans-serif faces for Japanese, then
/// for Chinese and Korean. Without them, a weight a platform's sans-serif CJK
/// face lacks, such as the semibold of headings, falls back to whichever
/// face has it, which may be a serif one. Faces a machine lacks are skipped.
const INTERFACE_FALLBACKS: &[&str] = &[
    "Noto Sans CJK JP",
    "Noto Sans JP",
    "Source Han Sans JP",
    "Hiragino Sans",
    "Hiragino Kaku Gothic ProN",
    "Yu Gothic UI",
    "Meiryo UI",
    "Noto Sans CJK SC",
    "PingFang SC",
    "Microsoft YaHei UI",
    "Noto Sans CJK KR",
    "Apple SD Gothic Neo",
    "Malgun Gothic",
];

/// [`INTERFACE_FALLBACKS`] as GPUI takes them.
pub fn interface_fallbacks() -> FontFallbacks {
    FontFallbacks::from_fonts(
        INTERFACE_FALLBACKS
            .iter()
            .map(|face| (*face).to_owned())
            .collect(),
    )
}

/// Draws an element's text in the pinned sans face, with its fallbacks.
pub trait PinnedSans: Styled + Sized {
    fn pinned_sans(mut self) -> Self {
        let text = self.text_style();
        text.font_family = Some(PINNED_SANS.into());
        text.font_fallbacks = Some(interface_fallbacks());
        self
    }
}

impl<E: Styled> PinnedSans for E {}

/// Gives every window's text [`INTERFACE_FALLBACKS`]: the window's root
/// surface holds the views and their overlays, which inherit its text style.
struct TextFallbacks;

impl Render for TextFallbacks {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl gpui_kit::base::RootPlugin for TextFallbacks {
    fn style(&self, surface: &mut Stateful<Div>, _: &mut Window, _: &mut App) {
        surface.text_style().font_fallbacks = Some(interface_fallbacks());
    }
}

/// Registers [`TextFallbacks`] for the windows opened afterwards.
pub fn register_text_fallbacks(cx: &mut App) {
    gpui_kit::base::Root::register_plugin::<TextFallbacks>(cx, |_, _| TextFallbacks);
}
pub const PINNED_MONO: &str = "IBM Plex Mono";

/// Adds the pinned faces to the text system. The web client adds them when
/// it starts (`bin/web.rs`).
#[cfg(not(target_arch = "wasm32"))]
pub fn add_pinned_faces(cx: &mut App) {
    let _ = cx.text_system().add_fonts(vec![
        std::borrow::Cow::Borrowed(
            include_bytes!("../../assets/fonts/IBMPlexSans-Regular.ttf").as_slice(),
        ),
        std::borrow::Cow::Borrowed(
            include_bytes!("../../assets/fonts/IBMPlexSans-SemiBold.ttf").as_slice(),
        ),
        std::borrow::Cow::Borrowed(
            include_bytes!("../../assets/fonts/IBMPlexMono-Regular.ttf").as_slice(),
        ),
    ]);
}

/// The tone of text on a protected surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SafeTone {
    Normal,
    Muted,
    Danger,
}

/// Text for a protected surface, in [`safe_colors`] and the pinned face:
/// for the titles, descriptions, and codes of protected dialogs, whose own
/// text would take the theme's colors.
pub fn safe_text(
    text: impl Into<SharedString>,
    tone: SafeTone,
    cx: &App,
) -> gpui_kit::component::label::Label {
    let colors = safe_colors(cx);
    let color = match tone {
        SafeTone::Normal => colors.popover_foreground,
        SafeTone::Muted => colors.muted_foreground,
        SafeTone::Danger => colors.danger,
    };
    gpui_kit::component::label::Label::new(text)
        .text_color(color)
        .pinned_sans()
}

/// A code to compare or copy on a protected surface, in the pinned
/// monospace face.
pub fn safe_code(text: impl Into<SharedString>, cx: &App) -> gpui_kit::component::label::Label {
    gpui_kit::component::label::Label::new(text)
        .text_color(safe_colors(cx).popover_foreground)
        .font_family(PINNED_MONO)
}

type Dialog = gpui_kit::component::dialog::Dialog;
type AlertDialog = gpui_kit::component::dialog::AlertDialog;

/// Wraps the builder of a dialog so that the dialog takes the theme's rules
/// for `dialog` (themes section 4.3): `window.open_dialog(cx,
/// dialog_part(move |dialog, window, cx| …))`.
pub fn dialog_part<F>(build: F) -> impl Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static
where
    F: Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static,
{
    move |dialog, window, cx| build(dialog, window, cx).themed(&chain(&["window", "dialog"]), cx)
}

/// Wraps the builder of a dialog the same way, then hands the themed
/// dialog to `finish`, which may read what the theme set, such as its
/// padding.
pub fn dialog_part_then<F, G>(
    build: F,
    finish: G,
) -> impl Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static
where
    F: Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static,
    G: Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static,
{
    move |dialog, window, cx| {
        let dialog = build(dialog, window, cx).themed(&chain(&["window", "dialog"]), cx);
        finish(dialog, window, cx)
    }
}

/// Wraps the builder of a confirmation the same way.
pub fn alert_part<F>(
    build: F,
) -> impl Fn(AlertDialog, &mut Window, &mut App) -> AlertDialog + 'static
where
    F: Fn(AlertDialog, &mut Window, &mut App) -> AlertDialog + 'static,
{
    move |alert, window, cx| build(alert, window, cx).themed(&chain(&["window", "dialog"]), cx)
}

/// Opens a dialog titled `title` holding one view, such as the
/// notifications: the same frame as the dialogs of pages, without their
/// list. The dialog is named by its title and takes focus.
pub fn open_panel_dialog(title: SharedString, content: AnyView, window: &mut Window, cx: &mut App) {
    use gpui_kit::component::WindowExt as _;
    let width = Theme::global(cx).font_size * 36.;
    window.open_dialog(
        cx,
        dialog_part(move |dialog, window, _| {
            let width = width.min(window.viewport_size().width - px(48.));
            let height = (window.viewport_size().height - px(200.)).clamp(px(240.), px(640.));
            dialog.title(title.clone()).w(width).centered().child(
                div()
                    .id("panel-dialog")
                    .max_h(height)
                    .overflow_y_scroll()
                    .child(content.clone()),
            )
        }),
    );
}

/// The chain of a protected dialog: it takes no rule that could hide, move,
/// or fade it (themes section 8).
fn protected_dialog_chain() -> Chain {
    vec![PartName::new("window"), PartName::new("dialog").protected()]
}

/// Wraps the builder of a protected confirmation (themes section 8): it is
/// drawn in [`safe_colors`] and the pinned face, its buttons too, and takes
/// no rule that could hide, move, or fade it. Its title and description
/// should be [`safe_text`]. With `danger`, its OK button is the danger one.
pub fn protected_alert<F>(
    danger: bool,
    build: F,
) -> impl Fn(AlertDialog, &mut Window, &mut App) -> AlertDialog + 'static
where
    F: Fn(AlertDialog, &mut Window, &mut App) -> AlertDialog + 'static,
{
    move |alert, window, cx| {
        let colors = safe_colors(cx);
        let (ok, cancel) = safe_variants(danger, cx);
        protect_controls(cx);
        build(alert, window, cx)
            .themed(&protected_dialog_chain(), cx)
            .bg(Hsla {
                a: 1.,
                ..colors.popover
            })
            .text_color(colors.popover_foreground)
            .pinned_sans()
            .ok_variant(ok)
            .cancel_variant(cancel)
    }
}

/// Wraps the builder of a protected dialog: drawn in [`safe_colors`] and
/// the pinned face, taking no rule that could hide, move, or fade it. Its
/// content should be a [`protected_surface`] and its buttons [`safe_button`].
pub fn protected_dialog<F>(build: F) -> impl Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static
where
    F: Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static,
{
    move |dialog, window, cx| {
        let colors = safe_colors(cx);
        protect_controls(cx);
        build(dialog, window, cx)
            .themed(&protected_dialog_chain(), cx)
            .bg(Hsla {
                a: 1.,
                ..colors.popover
            })
            .text_color(colors.popover_foreground)
            .pinned_sans()
    }
}

/// The OK and Cancel button variants of a protected confirmation.
fn safe_variants(
    danger: bool,
    cx: &App,
) -> (
    gpui_kit::component::button::ButtonVariant,
    gpui_kit::component::button::ButtonVariant,
) {
    let ok = if danger {
        SafeButton::Danger
    } else {
        SafeButton::Primary
    };
    (
        safe_variant(ok, cx),
        safe_variant(SafeButton::Secondary, cx),
    )
}

/// The variant a protected surface's button of `kind` is drawn in: for the
/// primary and the danger buttons, the theme's own, solid as everywhere
/// else, where its text is legible on its fills over the window and over
/// overlays; otherwise, and for the secondary button, tints of
/// [`safe_button_colors`], which always are.
fn safe_variant(kind: SafeButton, cx: &App) -> gpui_kit::component::button::ButtonVariant {
    use gpui_kit::component::button::ButtonVariant;
    let own = match kind {
        SafeButton::Primary => Some(ButtonVariant::Primary),
        SafeButton::Danger => Some(ButtonVariant::Danger),
        SafeButton::Secondary => None,
    };
    match own {
        Some(variant) if theme_button_legible(kind, cx) => variant,
        _ => ButtonVariant::Custom(safe_button_colors(kind, cx).variant(cx)),
    }
}

/// The text and fills, at rest, hovered, and pressed, of the theme's own
/// button of `kind`, for the primary and the danger buttons.
fn theme_button(kind: SafeButton, cx: &App) -> Option<(Hsla, [Hsla; 3])> {
    let colors = &Theme::global(cx).colors;
    match kind {
        SafeButton::Primary => Some((
            colors.button_primary_foreground,
            [
                colors.button_primary,
                colors.button_primary_hover,
                colors.button_primary_active,
            ],
        )),
        SafeButton::Danger => Some((
            colors.button_danger_foreground,
            [
                colors.button_danger,
                colors.button_danger_hover,
                colors.button_danger_active,
            ],
        )),
        SafeButton::Secondary => None,
    }
}

/// Whether the theme's own button of `kind` is legible in every state, over
/// the window and over overlays.
fn theme_button_legible(kind: SafeButton, cx: &App) -> bool {
    use super::contrast::{contrast_ratio, over};
    let Some((text, fills)) = theme_button(kind, cx) else {
        return false;
    };
    let colors = &Theme::global(cx).colors;
    [colors.background, colors.popover]
        .into_iter()
        .all(|surface| {
            fills.iter().all(|fill| {
                let seen = over(*fill, surface);
                contrast_ratio(over(text, seen), seen) >= TEXT
            })
        })
}

/// How a protected surface's button of `kind` is painted, as its text and
/// its fills at rest, hovered, and pressed, which may be translucent over
/// what is behind the button.
pub fn safe_button_look(kind: SafeButton, cx: &App) -> (Hsla, [Hsla; 3]) {
    if theme_button_legible(kind, cx)
        && let Some(look) = theme_button(kind, cx)
    {
        return look;
    }
    let safe = safe_button_colors(kind, cx);
    (
        safe.text,
        [safe.color.opacity(0.2), safe.hover, safe.active],
    )
}

/// What a button of a protected surface does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SafeButton {
    Primary,
    Danger,
    Secondary,
}

/// The colors of a button on a protected surface. GPUI Kit paints a custom
/// button at rest in its color at 20%, and hovered and pressed in the fills
/// given, translucent here at 30% and 40% of the same color, so all three
/// are tints of the button's color over what is behind it; the text is
/// legible on each, over the window and over overlays.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SafeButtonColors {
    pub color: Hsla,
    pub text: Hsla,
    pub hover: Hsla,
    pub active: Hsla,
}

impl SafeButtonColors {
    fn variant(self, cx: &App) -> gpui_kit::component::button::ButtonCustomVariant {
        gpui_kit::component::button::ButtonCustomVariant::new(cx)
            .color(self.color)
            .foreground(self.text)
            .hover(self.hover)
            .active(self.active)
    }
}

/// The colors of a protected surface's button of `kind`, from
/// [`safe_colors`].
pub fn safe_button_colors(kind: SafeButton, cx: &App) -> SafeButtonColors {
    use super::contrast::{over, with_contrast};
    let colors = safe_colors(cx);
    let (color, text) = match kind {
        SafeButton::Primary => (colors.primary, colors.primary),
        SafeButton::Danger => (colors.danger, colors.danger),
        SafeButton::Secondary => (colors.secondary, colors.secondary_foreground),
    };
    let color = Hsla { a: 1., ..color };
    let fills: Vec<Hsla> = [colors.background, colors.popover]
        .into_iter()
        .flat_map(|surface| [0.2, 0.3, 0.4].map(|opacity| over(color.opacity(opacity), surface)))
        .collect();
    SafeButtonColors {
        color,
        text: with_contrast(Hsla { a: 1., ..text }, &fills, TEXT),
        hover: color.opacity(0.3),
        active: color.opacity(0.4),
    }
}

/// A button for a protected surface, legible whatever the theme
/// ([`safe_variant`]).
pub fn safe_button(
    button: gpui_kit::component::button::Button,
    kind: SafeButton,
    cx: &App,
) -> gpui_kit::component::button::Button {
    use gpui_kit::component::button::ButtonVariants as _;
    button.with_variant(safe_variant(kind, cx))
}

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

    /// The color and style highlighted code of `kind` is drawn in now.
    fn code_style(kind: &str, cx: &mut TestAppContext) -> gpui_kit::HighlightStyle {
        cx.read(|cx| {
            Theme::global(cx)
                .highlight_theme
                .style(kind)
                .unwrap_or_default()
        })
    }

    /// Rules on `syntax[kind]` color code over the theme's tokens, with the
    /// tokens as variables, by appearance; colors short of 4.5:1 against
    /// the code blocks, as rules draw them, and the page are reported, and
    /// raised when the user asks.
    #[gpui_kit::test]
    async fn rules_color_highlighted_code(cx: &mut TestAppContext) {
        with_style(
            r#"syntax[kind="keyword"] { color: #ff0000; font-style: italic }
               syntax[kind="string"] { color: var(--syntax-function) }
               syntax[kind="title"] { font-weight: 300 }
               @media (prefers-color-scheme: dark) {
                 syntax[kind="comment"] { color: #00ff00 }
               }
               code-block { background: #d0d0d0 }"#,
            cx,
        )
        .await;
        cx.update(super::super::code_colors::keep);
        cx.run_until_parked();
        let own = super::super::code_colors::own(false, false);
        let keyword = code_style("keyword", cx);
        assert_eq!(keyword.color, Some(gpui_kit::rgb(0xff0000).into()));
        assert_eq!(keyword.font_style, Some(gpui_kit::FontStyle::Italic));
        assert_eq!(
            code_style("string", cx).color,
            super::super::code_colors::color_of(&own, "function")
        );
        assert_eq!(code_style("title", cx).font_weight, Some(FontWeight::LIGHT));
        // Not in light mode.
        assert_eq!(
            code_style("comment", cx).color,
            super::super::code_colors::color_of(&own, "comment")
        );
        // Red on the grey code blocks and the light page falls short;
        // reported, as the theme is not the client's own, and kept.
        let reported = |cx: &mut TestAppContext| {
            cx.read(|cx| {
                super::super::contrast::ContrastReport::adjustments(cx)
                    .iter()
                    .filter(|adjustment| adjustment.token() == "syntax.keyword")
                    .map(|adjustment| adjustment.applied())
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(reported(cx), [false]);
        cx.update(|cx| Appearance::set_enforce_contrast(true, None, cx));
        cx.run_until_parked();
        assert_eq!(reported(cx), [true]);
        let raised = code_style("keyword", cx).color.unwrap();
        cx.read(|cx| {
            let theme = Theme::global(cx);
            for background in [gpui_kit::rgb(0xd0d0d0).into(), theme.background] {
                assert!(contrast_ratio(raised, background) >= TEXT - 0.01);
            }
        });
        cx.update(|cx| Appearance::choose_mode(Mode::Dark, None, cx));
        cx.run_until_parked();
        let comment = code_style("comment", cx).color.unwrap();
        assert!((comment.h - gpui_kit::Hsla::from(gpui_kit::rgb(0x00ff00)).h).abs() < 0.01);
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
            let px_ = super::super::theme_values::Length::Px;
            assert_eq!(
                style.padding,
                [Some(px_(2.)), Some(px_(8.)), Some(px_(2.)), Some(px_(8.))]
            );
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
    async fn colors_of_rules_are_measured_and_raised_on_request(cx: &mut TestAppContext) {
        with_style(
            r#"
            tree-item:selected { background: #ffffff; color: #eeeeee }
            status-bar { color: #fafafa }
            "#,
            cx,
        )
        .await;
        cx.update(|cx| {
            // A theme is free: its colors are taken as written and the
            // shortfalls reported.
            let style = style_of(&tree_item(true), cx);
            let color = style.color.unwrap();
            assert!(contrast_ratio(color, gpui_kit::white()) < TEXT);
            let shortfalls = adjustments(cx);
            assert_eq!(shortfalls.len(), 1);
            assert!(!shortfalls[0].applied);
            // With the minimum contrast enforced, they are raised.
            Appearance::set_enforce_contrast(true, None, cx);
            let color = style_of(&tree_item(true), cx).color.unwrap();
            assert!(contrast_ratio(color, gpui_kit::white()) >= TEXT);
            let status = style_of(&[PartName::new("window"), PartName::new("status-bar")], cx);
            // Measured against the status bar's own background.
            let bar = Theme::global(cx).status_bar;
            assert!(contrast_ratio(status.color.unwrap(), bar) >= TEXT);
            assert!(adjustments(cx).iter().all(|adjustment| adjustment.applied));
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
            Appearance::set_enforce_contrast(true, None, cx);
            let color = style_of(&tree_item(false), cx).color.unwrap();
            // Lightened to read on the sidebar's black, not the window's.
            assert!(contrast_ratio(color, gpui_kit::black()) >= TEXT);
        });
    }

    #[gpui_kit::test]
    async fn protected_parts_cannot_be_hidden_moved_or_made_illegible(cx: &mut TestAppContext) {
        with_style(
            r#"
            banner { display: none; opacity: 0; position: absolute; width: 0; font-size: 1px;
                     background: #ffffff; color: #fefefe; border-radius: 12px }
            window { display: none; opacity: 0.1; background: #102030 }
            sidebar { display: none }
            "#,
            cx,
        )
        .await;
        cx.update(|cx| {
            let banner = style_of(
                &[PartName::new("window"), PartName::new("banner").protected()],
                cx,
            );
            assert_eq!(banner.display, None);
            assert_eq!(banner.opacity, None);
            assert_eq!(banner.position, None);
            assert_eq!(banner.width, None);
            assert_eq!(banner.font_size, None);
            // Colors stay, raised to the minimum contrast; other looks stay.
            assert!(contrast_ratio(banner.color.unwrap(), gpui_kit::white()) >= TEXT);
            assert_eq!(banner.border_radius, Some([12.; 4]));
            // The window holds a protected part: it cannot be hidden either.
            let window = style_of(&[PartName::new("window")], cx);
            assert_eq!(window.display, None);
            assert_eq!(window.opacity, None);
            assert!(window.background.is_some());
            // Other parts are free.
            let sidebar = style_of(&[PartName::new("window"), PartName::new("sidebar")], cx);
            assert_eq!(
                sidebar.display,
                Some(super::super::theme_values::Display::None)
            );
        });
    }

    #[gpui_kit::test]
    fn protected_surfaces_keep_their_contrast_in_any_theme(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            // An illegible theme: text almost the color of the background.
            let theme = Theme::global_mut(cx);
            theme.colors.background = gpui_kit::white();
            theme.colors.foreground = gpui_kit::hsla(0., 0., 0.95, 1.);
            theme.colors.popover = gpui_kit::white();
            theme.colors.popover_foreground = gpui_kit::hsla(0., 0., 0.95, 1.);
            // A primary button whose text is its fill's color.
            theme.colors.button_primary = gpui_kit::hsla(0., 0., 0.1, 1.);
            theme.colors.button_primary_foreground = gpui_kit::hsla(0., 0., 0.12, 1.);
            let colors = super::safe_colors(cx);
            assert!(contrast_ratio(colors.foreground, gpui_kit::white()) >= TEXT);
            // Protected buttons then draw their own colors, legible in each
            // state.
            for kind in [
                super::SafeButton::Primary,
                super::SafeButton::Danger,
                super::SafeButton::Secondary,
            ] {
                let (text, fills) = super::safe_button_look(kind, cx);
                for fill in fills {
                    let seen = super::super::contrast::over(fill, gpui_kit::white());
                    assert!(contrast_ratio(text, seen) >= TEXT, "{kind:?}");
                }
            }
            assert!(contrast_ratio(colors.popover_foreground, gpui_kit::white()) >= TEXT);
            // The theme itself is left as it is.
            assert!(contrast_ratio(Theme::global(cx).foreground, gpui_kit::white()) < TEXT);
            // Protected surfaces draw with the bundled face, whatever the
            // theme names; no theme font can take its name.
            let mut surface = super::protected_surface(true, cx);
            assert_eq!(
                gpui_kit::Styled::style(&mut surface)
                    .text
                    .font_family
                    .as_ref()
                    .map(|family| family.as_ref()),
                Some(super::PINNED_SANS)
            );
            // What the face lacks, such as Japanese, is drawn by the
            // platform's sans-serif faces, not whichever face has the weight.
            assert!(
                gpui_kit::Styled::style(&mut surface)
                    .text
                    .font_fallbacks
                    .as_ref()
                    .is_some_and(|fallbacks| fallbacks
                        .fallback_list()
                        .iter()
                        .any(|face| face == "Noto Sans CJK JP"))
            );
            assert!(super::super::theme_fonts::reserved(super::PINNED_SANS));
            assert!(super::super::theme_fonts::reserved(super::PINNED_MONO));
        });
    }

    #[gpui_kit::test]
    async fn plugin_parts_take_the_plugin_sheet_then_the_theme(cx: &mut TestAppContext) {
        use super::super::theme_style::{Stylesheet, Vocabulary};
        use super::plugin_style_of;
        with_style(
            r#"plugin-view[id="org.example.kanban"] card { color: #123456 }"#,
            cx,
        )
        .await;
        let plugin = Stylesheet::parse_for_plugin(
            r#"card[variant="badge"] { border-radius: 9px; color: #654321 }
               sidebar { display: none }"#,
            &Vocabulary::version(1),
            "org.example.kanban",
        );
        cx.update(|cx| {
            let chain = vec![
                PartName::new("window"),
                PartName::new("plugin-view").attribute("id", "org.example.kanban"),
            ];
            let parts = vec![("card".into(), vec![("variant".into(), "badge".into())])];
            let style = plugin_style_of(&chain, &parts, Some(&plugin), cx);
            // The plugin's radius, and the theme's color over the plugin's.
            assert_eq!(style.border_radius, Some([9.; 4]));
            let expected = super::super::theme_values::parse_color("#123456");
            assert_eq!(style.color, expected);
            // Computed once.
            let again = plugin_style_of(&chain, &parts, Some(&plugin), cx);
            assert!(Rc::ptr_eq(&style, &again));
            // The plugin's sheet reaches nothing of the client's.
            assert!(
                style_of(&[PartName::new("window"), PartName::new("sidebar")], cx)
                    .display
                    .is_none()
            );
        });
    }

    #[gpui_kit::test]
    async fn controls_are_legible_only_while_a_protected_surface_is_shown(cx: &mut TestAppContext) {
        // An installed theme whose text barely shows on its background.
        cx.update(|cx| {
            gpui_kit::init(cx);
            Appearance::init(Rc::new(Memory::default()), false, cx);
            Appearance::choose_mode(Mode::Light, None, cx);
        });
        let manifest = manifest("org.example.faint").replace(
            r##""background": "#eceff4""##,
            r##""background": "#ffffff", "foreground": "#f4f4f4", "input.border": "#fafafa""##,
        );
        let bytes = archive(&[("theme.json", manifest.as_bytes(), false)]);
        let mut async_cx = cx.to_async();
        Appearance::install(bytes, Source::File, false, &mut async_cx)
            .await
            .unwrap();
        cx.run_until_parked();
        let foreground = |cx: &mut TestAppContext| cx.update(|cx| Theme::global(cx).foreground);
        let faint = foreground(cx);
        assert!(contrast_ratio(faint, gpui_kit::white()) < TEXT);
        cx.update(super::protect_controls);
        cx.run_until_parked();
        assert!(contrast_ratio(foreground(cx), gpui_kit::white()) >= TEXT);
        cx.update(super::release);
        cx.run_until_parked();
        assert_eq!(foreground(cx), faint);
    }

    /// Every dialog and confirmation the client opens takes the
    /// theme's rules, or is protected (themes sections 4.3 and 8): a new
    /// overlay opened without one of the wrappers fails this test.
    #[test]
    fn every_overlay_is_themed_or_protected() {
        fn sources(directory: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    sources(&path, found);
                } else if path.extension().is_some_and(|extension| extension == "rs") {
                    found.push(path);
                }
            }
        }
        let mut files = Vec::new();
        sources(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        let mut unwrapped = Vec::new();
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            for opener in [".open_dialog(", ".open_alert_dialog("] {
                for (at, _) in text.match_indices(opener) {
                    let line_start = text[..at].rfind('\n').map_or(0, |start| start + 1);
                    if text[line_start..at].trim_start().starts_with("//") {
                        continue;
                    }
                    let rest = text[at + opener.len()..].trim_start();
                    let Some(rest) = rest.strip_prefix("cx,") else {
                        continue;
                    };
                    let builder = rest.trim_start();
                    let wrapped = [
                        "dialog_part(",
                        "dialog_part_then(",
                        "alert_part(",
                        "protected_",
                    ]
                    .iter()
                    .any(|wrapper| builder.starts_with(wrapper));
                    if !wrapped {
                        let line = text[..at].matches('\n').count() + 1;
                        unwrapped.push(format!("{}:{line}", file.display()));
                    }
                }
            }
        }
        assert!(unwrapped.is_empty(), "{unwrapped:#?}");
    }

    /// A dialog is named by its title only when the title is plain text:
    /// GPUI Kit reads no name from a composed title, and Orca announced
    /// such dialogs as "dialog" alone (WCAG 4.1.2). Protected dialogs draw
    /// a plain title in their safe colors and pinned face already.
    #[test]
    fn dialog_titles_are_plain_text() {
        fn sources(directory: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    sources(&path, found);
                } else if path.extension().is_some_and(|extension| extension == "rs") {
                    found.push(path);
                }
            }
        }
        let mut files = Vec::new();
        sources(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        let composed = [".title(", "safe_text("].concat();
        let found: Vec<String> = files
            .iter()
            .filter(|file| std::fs::read_to_string(file).unwrap().contains(&composed))
            .map(|file| file.display().to_string())
            .collect();
        assert!(found.is_empty(), "{found:#?}");
    }

    #[test]
    fn blocks_are_named_by_what_they_hold() {
        use super::super::rendered_markdown::{LiveUnitKind, split_live_units_with};
        use super::block_part;
        let text = "# Title\n\n### Third\n\nText.\n\n- one\n\n> quoted\n\n---\n\n| a |\n|---|\n| 1 |\n\n```rust\nfn main() {}\n```\n\n```mermaid\ngraph TD\n```\n\n```math\nx\n```\n\n![alt](refmd://attachment)\n";
        let units = split_live_units_with(text, |src| {
            src.starts_with("```mermaid") || src.starts_with("```math")
        });
        let names: Vec<(String, Option<String>)> = units
            .iter()
            .filter(|unit| !matches!(unit.kind, LiveUnitKind::Blank))
            .map(|unit| {
                let source = &text[unit.range.clone()];
                let plugin = source.starts_with("```mermaid") || source.starts_with("```math");
                let part = block_part(&unit.kind, source, plugin);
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
            ("code-block", None),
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
