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

use crate::shared::appearance::Appearance;
use crate::shared::contrast::{contrast_ratio, with_contrast};
use crate::shared::theme_style::{Part, PartStyle, States, Stylesheet};
use crate::shared::theme_values::{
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
    Appearance::invalidate_variables(cx);
    cx.set_global(StyleCache::default());
}

/// Calls `changed` whenever the computed styles are forgotten: after the
/// theme, its settings, its rules, or the appearance changed.
pub fn observe_rules(changed: fn(&mut App), cx: &mut App) {
    cx.observe_global::<StyleCache>(changed).detach();
}

/// Applies the contrast requirement of themes section 8/10 to a computed
/// plugin-view style and records any shortfall under `"plugin-view"`.
pub(crate) fn check_plugin_contrast(style: &mut PartStyle, cx: &App) {
    let apply = Appearance::enforce_contrast(cx);
    let chain = [PartName::new("window"), PartName::new(PLUGIN_PART)];
    let shortfall = check_contrast(style, &chain, apply, cx);
    if let Some(ratio) = shortfall
        && let Some(cache) = cx.try_global::<StyleCache>()
    {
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
    let variables = Appearance::variables_rc(cx);
    stylesheet.style(&parts, dark, &variables)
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

/// Theme styles for elements that name their part.
pub trait Themed: Styled + Sized {
    /// Applies the style the theme's rules give `chain`'s last part.
    fn themed(mut self, chain: &[PartName], cx: &App) -> Self {
        let style = style_of(chain, cx);
        if !style.is_empty() {
            refine(self.style(), &style, cx);
            // An area with an image shows it through its own background.
            if let Some(Background::Image { path, .. }) = &style.background
                && chain.last().is_some_and(|part| {
                    crate::shared::theme_render::IMAGE_AREAS.contains(&part.name)
                })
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
    kind: &crate::shared::rendered_markdown::LiveUnitKind,
    source: &str,
    plugin: bool,
) -> PartName {
    use crate::shared::rendered_markdown::LiveUnitKind;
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
        LiveUnitKind::Table | LiveUnitKind::TableLine => PartName::new("table"),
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
        LiveUnitKind::FrontMatter | LiveUnitKind::FrontMatterLine { .. } => {
            PartName::new("properties")
        }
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

mod protected;
pub use protected::*;

/// The background image layer of an area, to be its first child (themes
/// section 7).
pub fn area_layer(chain: &[PartName], window: &Window, cx: &App) -> Option<AnyElement> {
    let area = chain.last()?.name;
    let style = style_of(chain, cx);
    crate::shared::theme_render::background_layer(area, style.background.as_ref()?, window, cx)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::rc::Rc;

    use gpui_kit::component::Theme;
    use gpui_kit::{FontWeight, StyleRefinement, TestAppContext, px};

    use super::{Chain, PartName, TEXT, adjustments, refine, style_of};
    use crate::shared::appearance::{Appearance, AppearanceHost, Mode};
    use crate::shared::contrast::contrast_ratio;
    use crate::shared::theme_package::testing::{archive, manifest};
    use crate::shared::theme_store::Source;
    use crate::shared::theme_style::States;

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
        cx.update(crate::shared::code_colors::keep);
        cx.run_until_parked();
        let own = crate::shared::code_colors::own(false, false);
        let keyword = code_style("keyword", cx);
        assert_eq!(keyword.color, Some(gpui_kit::rgb(0xff0000).into()));
        assert_eq!(keyword.font_style, Some(gpui_kit::FontStyle::Italic));
        assert_eq!(
            code_style("string", cx).color,
            crate::shared::code_colors::color_of(&own, "function")
        );
        assert_eq!(code_style("title", cx).font_weight, Some(FontWeight::LIGHT));
        // Not in light mode.
        assert_eq!(
            code_style("comment", cx).color,
            crate::shared::code_colors::color_of(&own, "comment")
        );
        // Red on the grey code blocks and the light page falls short;
        // reported, as the theme is not the client's own, and kept.
        let reported = |cx: &mut TestAppContext| {
            cx.read(|cx| {
                crate::shared::contrast::ContrastReport::adjustments(cx)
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
            let px_ = crate::shared::theme_values::Length::Px;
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
                Some(crate::shared::theme_values::Display::None)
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
                    let seen = crate::shared::contrast::over(fill, gpui_kit::white());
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
            assert!(crate::shared::theme_fonts::reserved(super::PINNED_SANS));
            assert!(crate::shared::theme_fonts::reserved(super::PINNED_MONO));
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
        use super::block_part;
        use crate::shared::rendered_markdown::{LiveUnitKind, split_live_units_with};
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
