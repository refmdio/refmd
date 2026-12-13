//! The theme stylesheet (themes sections 4 and 5): a subset of CSS whose
//! selectors name parts of the interface and of documents. The stylesheet
//! is parsed once; the style of a part is then computed from the chain of
//! parts from the window down to it, as the interface renders them, with
//! their states and attributes.
//!
//! What a theme can name is a vocabulary: the versioned list of names, to
//! which others can be added without changing the matcher, which knows
//! nothing of names. Inside a plugin's view, `plugin-view[id="…"]`, the
//! names are the plugin's own (themes section 10), so the parts a selector
//! names after `plugin-view` are not checked against the vocabulary.

use std::collections::{BTreeSet, HashMap, HashSet};

use cssparser::{
    AtRuleParser, CowRcStr, DeclarationParser, ParseError, Parser, ParserState,
    QualifiedRuleParser, RuleBodyItemParser, RuleBodyParser, StyleSheetParser, Token,
};
use gpui_kit::Hsla;
use gpui_kit::component::{Theme, ThemeColor};

use super::theme_values::{
    Align, Background, BorderStyle, Cursor, Display, FlexDirection, FlexWrap, FontFamily, Length,
    LineHeight, ListStyle, Longhand, Overflow, Position, Property, Shadow, TextAlign,
    TextDecoration, css_hex, parse_value,
};

/// The most rules, selectors of a rule, and parts of a selector.
const MAX_RULES: usize = 4096;
const MAX_SELECTORS: usize = 64;
const MAX_COMPOUNDS: usize = 16;
/// How deeply `var()` substitutes.
const MAX_SUBSTITUTIONS: usize = 16;
/// The most `var()` one value may resolve, and one part's style in all, and
/// the longest a value may grow to: a stylesheet cannot make substitution
/// take unbounded time or memory.
const MAX_RESOLUTIONS_PER_VALUE: usize = 256;
const MAX_RESOLUTIONS_PER_PART: usize = 4096;
const MAX_SUBSTITUTED: usize = 4096;

/// What substitution may still do for one part.
struct Budget {
    remaining: usize,
}

impl Budget {
    fn new() -> Self {
        Self {
            remaining: MAX_RESOLUTIONS_PER_PART,
        }
    }
}

/// The states a part can be in (themes section 4.1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct States(u16);

impl States {
    pub const NONE: Self = Self(0);
    pub const HOVER: Self = Self(1);
    pub const ACTIVE: Self = Self(1 << 1);
    pub const FOCUS: Self = Self(1 << 2);
    pub const FOCUS_VISIBLE: Self = Self(1 << 3);
    pub const SELECTED: Self = Self(1 << 4);
    pub const DISABLED: Self = Self(1 << 5);
    pub const CHECKED: Self = Self(1 << 6);
    /// The focus is in the part, in plugin views.
    pub const FOCUS_WITHIN: Self = Self(1 << 7);
    pub const FIRST_CHILD: Self = Self(1 << 8);
    pub const LAST_CHILD: Self = Self(1 << 9);
    /// The part has no content.
    pub const EMPTY: Self = Self(1 << 10);

    pub const fn bits(self) -> u16 {
        self.0
    }

    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "hover" => Self::HOVER,
            "active" => Self::ACTIVE,
            "focus" => Self::FOCUS,
            "focus-visible" => Self::FOCUS_VISIBLE,
            "selected" => Self::SELECTED,
            "disabled" => Self::DISABLED,
            "checked" => Self::CHECKED,
            "focus-within" => Self::FOCUS_WITHIN,
            "first-child" => Self::FIRST_CHILD,
            "last-child" => Self::LAST_CHILD,
            "empty" => Self::EMPTY,
            _ => return None,
        })
    }

    pub fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// `other`'s states only when `on`.
    pub fn with_if(self, other: Self, on: bool) -> Self {
        if on { self.with(other) } else { self }
    }

    fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    fn count(self) -> u16 {
        self.0.count_ones() as u16
    }
}

/// A part as the interface renders it: its name, its states, and its
/// attributes, such as `level` of a heading or `mode` of the editor.
#[derive(Clone, Copy, Debug)]
pub struct Part<'a> {
    pub name: &'a str,
    pub states: States,
    pub attributes: &'a [(&'a str, &'a str)],
}

impl<'a> Part<'a> {
    pub const fn new(name: &'a str) -> Self {
        Self {
            name,
            states: States::NONE,
            attributes: &[],
        }
    }

    pub fn states(mut self, states: States) -> Self {
        self.states = states;
        self
    }

    pub fn attributes(mut self, attributes: &'a [(&'a str, &'a str)]) -> Self {
        self.attributes = attributes;
        self
    }

    fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(known, _)| *known == name)
            .map(|(_, value)| *value)
    }
}

/// The names rules can use.
#[derive(Clone, Debug)]
pub struct Vocabulary {
    names: BTreeSet<String>,
}

/// The names of version 1 (themes sections 4.3 and 5).
const NAMES_1: &[&str] = &[
    "window",
    "sidebar",
    "sidebar-header",
    "tree",
    "tree-item",
    "workspace-switcher",
    "ribbon",
    "tab-bar",
    "tab",
    "pane",
    "pane-header",
    "editor",
    "status-bar",
    "command-palette",
    "dialog",
    "panel",
    "notification",
    "banner",
    "comment",
    "presence-caret",
    "presence-selection",
    "content",
    "heading",
    "paragraph",
    "list",
    "list-item",
    "task",
    "blockquote",
    "code-block",
    "code",
    "table",
    "table-header",
    "table-cell",
    "link",
    "rule",
    "image",
    "attachment",
    "diagram",
    "formula",
    "properties",
    "plugin-view",
    "syntax",
    "line-number",
];

/// The part that holds a plugin's view (themes section 10).
pub const PLUGIN_VIEW: &str = "plugin-view";

impl Vocabulary {
    /// The names of a version of the list, and of the versions before it
    /// that this client still accepts.
    pub fn version(_version: u64) -> Self {
        Self {
            names: NAMES_1.iter().map(|name| name.to_string()).collect(),
        }
    }

    pub fn knows(&self, name: &str) -> bool {
        self.names.contains(name)
    }
}

/// The appearance a rule applies in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scheme {
    Light,
    Dark,
}

/// What a `@media` block selects its rules by: the appearance, and, in a
/// plugin's stylesheet, the width of the view, in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Media {
    scheme: Option<Scheme>,
    min_width: Option<f32>,
    max_width: Option<f32>,
}

impl Media {
    fn applies(&self, dark: bool, width: Option<f32>) -> bool {
        let scheme = match self.scheme {
            None => true,
            Some(Scheme::Dark) => dark,
            Some(Scheme::Light) => !dark,
        };
        scheme
            && self
                .min_width
                .is_none_or(|min| width.is_some_and(|width| width >= min))
            && self
                .max_width
                .is_none_or(|max| width.is_some_and(|width| width <= max))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Combinator {
    Descendant,
    Child,
}

#[derive(Clone, Debug, PartialEq)]
struct Compound {
    /// The part's name, or empty for any part, as in `.entry` inside a
    /// plugin's view.
    name: String,
    states: States,
    attributes: Vec<(String, String)>,
    /// Attributes the part has, whatever their values: `[draggable]`.
    present: Vec<String>,
    /// Words of the part's `class` attribute: `.entry`.
    classes: Vec<String>,
    /// The part's `id` attribute: `#entries`.
    id: Option<String>,
    /// Whether this compound is `:root` (maps to `plugin-view` in plugin
    /// stylesheets).
    root: bool,
}

impl Compound {
    fn matches(&self, part: &Part) -> bool {
        (self.name.is_empty() || self.name == part.name)
            && part.states.contains(self.states)
            && self
                .attributes
                .iter()
                .all(|(name, value)| part.attribute(name) == Some(value.as_str()))
            && self
                .present
                .iter()
                .all(|name| part.attribute(name).is_some())
            && self
                .id
                .as_ref()
                .is_none_or(|id| part.attribute("id") == Some(id.as_str()))
            && (self.classes.is_empty() || {
                let class_attr = part.attribute("class").unwrap_or_default();
                self.classes.iter().all(|class| {
                    class_attr
                        .split_ascii_whitespace()
                        .any(|word| word == class)
                })
            })
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Selector {
    /// From the outermost part to the part styled.
    compounds: Vec<Compound>,
    /// Between each compound and the next.
    combinators: Vec<Combinator>,
    /// Attributes and states, then names.
    specificity: (u16, u16),
}

enum Memo {
    Small([u64; MAX_COMPOUNDS + 2]),
    Large { stride: usize, bits: Vec<bool> },
}

impl Memo {
    fn new(compounds: usize, ancestors_len: usize) -> Self {
        if ancestors_len < 64 && compounds <= MAX_COMPOUNDS + 1 {
            Self::Small([0; MAX_COMPOUNDS + 2])
        } else {
            let stride = ancestors_len + 1;
            Self::Large {
                stride,
                bits: vec![false; (compounds + 1) * stride],
            }
        }
    }

    fn is_failed(&self, index: usize, len: usize) -> bool {
        match self {
            Self::Small(rows) => (rows[index] & (1u64 << len)) != 0,
            Self::Large { stride, bits } => bits[index * stride + len],
        }
    }

    fn mark_failed(&mut self, index: usize, len: usize) {
        match self {
            Self::Small(rows) => rows[index] |= 1u64 << len,
            Self::Large { stride, bits } => bits[index * *stride + len] = true,
        }
    }
}

impl Selector {
    /// Whether the selector matches the last part of `chain` in
    /// `O(compounds * chain.len())` worst-case time via memoization.
    fn matches(&self, chain: &[Part]) -> bool {
        let Some((last, ancestors)) = chain.split_last() else {
            return false;
        };
        let index = self.compounds.len() - 1;
        if !self.compounds[index].matches(last) {
            return false;
        }
        if index == 0 {
            return true;
        }
        let mut memo = Memo::new(self.compounds.len(), ancestors.len());
        self.ancestors_match(index, ancestors, &mut memo)
    }

    /// Whether the compounds before `index` match among `ancestors`, the
    /// parts above the one compound `index` matched.
    fn ancestors_match(&self, index: usize, ancestors: &[Part], memo: &mut Memo) -> bool {
        if index == 0 {
            return true;
        }
        if memo.is_failed(index, ancestors.len()) {
            return false;
        }
        let compound = &self.compounds[index - 1];
        let matched = match self.combinators[index - 1] {
            Combinator::Child => match ancestors.split_last() {
                Some((parent, rest)) => {
                    compound.matches(parent) && self.ancestors_match(index - 1, rest, memo)
                }
                None => false,
            },
            Combinator::Descendant => (0..ancestors.len()).rev().any(|at| {
                compound.matches(&ancestors[at])
                    && self.ancestors_match(index - 1, &ancestors[..at], memo)
            }),
        };
        if !matched {
            memo.mark_failed(index, ancestors.len());
        }
        matched
    }
}

/// A declaration of a rule.
#[derive(Clone, Debug, PartialEq)]
enum Declaration {
    /// A value without variables, parsed when the stylesheet is.
    Parsed(Vec<Longhand>),
    /// A value with `var()`, parsed once its variables are known.
    Deferred { property: Property, text: String },
    /// A custom property, as text.
    Custom { name: String, text: String },
}

#[derive(Clone, Debug)]
struct Rule {
    selectors: Vec<Selector>,
    media: Media,
    declarations: Vec<Declaration>,
}

/// Something the stylesheet uses that the client ignores, for the theme's
/// details (themes section 4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Issue {
    /// A selector the subset does not support; the rule is ignored.
    Selector(String),
    /// A property the subset does not support.
    Property(String),
    /// A value that is not understood.
    Value(String),
    /// An at-rule, or a media query, the subset does not support.
    AtRule(String),
}

/// What the client ignored or changed in a stylesheet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StyleReport {
    /// Names that are not in the vocabulary; their rules are ignored.
    pub unknown_names: BTreeSet<String>,
    /// Other issues, with their line from 1.
    pub issues: Vec<(u32, Issue)>,
}

impl StyleReport {
    pub fn is_empty(&self) -> bool {
        self.unknown_names.is_empty() && self.issues.is_empty()
    }
}

/// Parsed inline `style="..."` declarations evaluated within a view's
/// custom-property scope without inserting into any global stylesheet cache.
#[derive(Clone, Debug, Default)]
pub struct InlineStyle {
    declarations: Vec<Declaration>,
    uses_viewport_units: bool,
}

impl InlineStyle {
    /// Parses a CSS declaration list (as in an HTML `style="..."` attribute).
    pub fn parse(text: &str) -> Self {
        let mut parser = Parser::new(text);
        let mut report = StyleReport::default();
        let mut body = Declarations {
            report: &mut report,
            declarations: Vec::new(),
            plugin: true,
        };
        for _ in RuleBodyParser::new(&mut parser, &mut body) {}
        let uses_viewport_units = body.declarations.iter().any(|decl| match decl {
            Declaration::Custom { text, .. } | Declaration::Deferred { text, .. } => {
                contains_viewport_unit(text)
            }
            Declaration::Parsed(longhands) => longhands.iter().any(longhand_uses_viewport),
        });
        Self {
            declarations: body.declarations,
            uses_viewport_units,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.declarations.is_empty()
    }

    pub fn uses_viewport_units(&self) -> bool {
        self.uses_viewport_units
    }
}

/// Per-state rightmost-compound filter so `:hover` / `:active` style probes
/// only run on elements that can actually match a `:hover` / `:active` rule.
#[derive(Clone, Debug, Default)]
struct StateIndex {
    any: bool,
    ids: HashSet<String>,
    classes: HashSet<String>,
    names: HashSet<String>,
    attrs: HashSet<String>,
}

impl StateIndex {
    fn record(&mut self, compound: &Compound) {
        if let Some(id) = &compound.id {
            self.ids.insert(id.clone());
        } else if let Some(class) = compound.classes.first() {
            self.classes.insert(class.clone());
        } else if !compound.name.is_empty() {
            self.names.insert(compound.name.clone());
        } else if let Some((attr, _)) = compound.attributes.first() {
            self.attrs.insert(attr.clone());
        } else if let Some(attr) = compound.present.first() {
            self.attrs.insert(attr.clone());
        } else {
            self.any = true;
        }
    }

    fn may_match(&self, part: &Part) -> bool {
        if self.any {
            return true;
        }
        if !self.ids.is_empty()
            && let Some(id) = part.attribute("id")
            && self.ids.contains(id)
        {
            return true;
        }
        if !self.classes.is_empty()
            && let Some(class_attr) = part.attribute("class")
            && class_attr
                .split_ascii_whitespace()
                .any(|cls| self.classes.contains(cls))
        {
            return true;
        }
        if !self.names.is_empty() && self.names.contains(part.name) {
            return true;
        }
        if !self.attrs.is_empty()
            && part
                .attributes
                .iter()
                .any(|(name, _)| self.attrs.contains(*name))
        {
            return true;
        }
        false
    }
}

/// A parsed stylesheet.
#[derive(Clone, Debug, Default)]
pub struct Stylesheet {
    /// Whether it is a plugin's, which takes lengths relative to the font
    /// size and the view.
    plugin: bool,
    rules: Vec<Rule>,
    /// Rules indexed by rightmost `#id` (highest selectivity).
    by_id: HashMap<String, Vec<(usize, usize)>>,
    /// Rules indexed by rightmost `.class` (second selectivity).
    by_class: HashMap<String, Vec<(usize, usize)>>,
    /// Rules indexed by rightmost tag/part name (third selectivity).
    by_name: HashMap<String, Vec<(usize, usize)>>,
    /// Rules indexed by rightmost `[attr]` (fourth selectivity).
    by_attr: HashMap<String, Vec<(usize, usize)>>,
    /// Truly universal selectors.
    universal: Vec<(usize, usize)>,
    /// All explicit tag/part names styled by any selector (for `styles()`).
    styled_names: HashSet<String>,
    /// Fast per-element applicability index for `:hover` and `:active`.
    hover_index: StateIndex,
    active_index: StateIndex,
    /// Sorted unique `@media` width breakpoints (`min-width` / `max-width`).
    media_breakpoints: Vec<f32>,
    /// Whether any declaration in this stylesheet uses `vw` / `vh` units.
    uses_viewport_units: bool,
    /// Whether any rule declares a custom property (`--*`). When `false`,
    /// `var()` resolution skips ancestor walks completely.
    has_custom_declarations: bool,
    report: StyleReport,
}

/// The computed style of a part: what the theme sets, and nothing else.
/// Box values of four sides are in top, right, bottom, left order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PartStyle {
    pub background: Option<Background>,
    pub color: Option<Hsla>,
    pub font_family: Option<Vec<FontFamily>>,
    pub font_size: Option<f32>,
    pub font_weight: Option<f32>,
    pub italic: Option<bool>,
    pub line_height: Option<LineHeight>,
    pub text_decoration: Option<TextDecoration>,
    pub text_align: Option<TextAlign>,
    pub wrap: Option<bool>,
    pub ellipsis: Option<bool>,
    pub line_clamp: Option<Option<usize>>,
    pub border_width: [Option<f32>; 4],
    pub border_color: Option<Hsla>,
    pub border_style: Option<BorderStyle>,
    pub border_radius: Option<[f32; 4]>,
    pub box_shadow: Option<Vec<Shadow>>,
    pub padding: [Option<Length>; 4],
    pub margin: [Option<Length>; 4],
    pub row_gap: Option<Length>,
    pub column_gap: Option<Length>,
    pub opacity: Option<f32>,
    pub display: Option<Display>,
    pub visible: Option<bool>,
    pub overflow_x: Option<Overflow>,
    pub overflow_y: Option<Overflow>,
    pub position: Option<Position>,
    pub inset: [Option<Length>; 4],
    pub width: Option<Length>,
    pub height: Option<Length>,
    pub min_width: Option<Length>,
    pub min_height: Option<Length>,
    pub max_width: Option<Length>,
    pub max_height: Option<Length>,
    pub aspect_ratio: Option<Option<f32>>,
    pub flex_direction: Option<FlexDirection>,
    pub flex_wrap: Option<FlexWrap>,
    pub flex_grow: Option<f32>,
    pub flex_shrink: Option<f32>,
    pub flex_basis: Option<Length>,
    pub align_items: Option<Align>,
    pub align_self: Option<Align>,
    pub align_content: Option<Align>,
    pub justify_content: Option<Align>,
    pub cursor: Option<Cursor>,
    /// A font size relative to the parent's, in plugin views.
    pub font_size_em: Option<f32>,
    pub list_style: Option<ListStyle>,
}

impl PartStyle {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// `self` with what `over` sets, as when a later origin of the cascade
    /// wins: a plugin's stylesheet under the theme's rules, the theme's
    /// rules under its settings (themes section 10).
    pub fn overlay(&mut self, over: &PartStyle) {
        macro_rules! take {
            ($($field:ident),*) => {
                $(if over.$field.is_some() {
                    self.$field = over.$field.clone();
                })*
            };
        }
        macro_rules! take_sides {
            ($($field:ident),*) => {
                $(for side in 0..4 {
                    if over.$field[side].is_some() {
                        self.$field[side] = over.$field[side];
                    }
                })*
            };
        }
        take!(
            background,
            color,
            font_family,
            font_size,
            font_weight,
            italic,
            line_height,
            text_decoration,
            text_align,
            wrap,
            ellipsis,
            line_clamp,
            border_color,
            border_style,
            border_radius,
            box_shadow,
            row_gap,
            column_gap,
            opacity,
            display,
            visible,
            overflow_x,
            overflow_y,
            position,
            width,
            height,
            min_width,
            min_height,
            max_width,
            max_height,
            aspect_ratio,
            flex_direction,
            flex_wrap,
            flex_grow,
            flex_shrink,
            flex_basis,
            align_items,
            align_self,
            align_content,
            justify_content,
            cursor,
            list_style
        );
        if over.font_size.is_some() {
            self.font_size = over.font_size;
            self.font_size_em = None;
        } else if over.font_size_em.is_some() {
            self.font_size_em = over.font_size_em;
            self.font_size = None;
        }
        take_sides!(border_width, padding, margin, inset);
    }

    fn set(&mut self, longhand: &Longhand) {
        match longhand.clone() {
            Longhand::Background(value) => self.background = Some(value),
            Longhand::Color(value) => self.color = Some(value),
            Longhand::FontFamily(value) => self.font_family = Some(value),
            Longhand::FontSize(value) => {
                self.font_size = Some(value);
                self.font_size_em = None;
            }
            Longhand::FontWeight(value) => self.font_weight = Some(value),
            Longhand::Italic(value) => self.italic = Some(value),
            Longhand::LineHeight(value) => self.line_height = Some(value),
            Longhand::TextDecoration(value) => self.text_decoration = Some(value),
            Longhand::TextAlign(value) => self.text_align = Some(value),
            Longhand::Wrap(value) => self.wrap = Some(value),
            Longhand::Ellipsis(value) => self.ellipsis = Some(value),
            Longhand::LineClamp(value) => self.line_clamp = Some(value),
            Longhand::BorderWidth(side, value) => self.border_width[side.index()] = Some(value),
            Longhand::BorderColor(value) => self.border_color = Some(value),
            Longhand::BorderStyle(value) => self.border_style = Some(value),
            Longhand::BorderRadius(value) => self.border_radius = Some(value),
            Longhand::BoxShadow(value) => self.box_shadow = Some(value),
            Longhand::Padding(side, value) => self.padding[side.index()] = Some(value),
            Longhand::Margin(side, value) => self.margin[side.index()] = Some(value),
            Longhand::RowGap(value) => self.row_gap = Some(value),
            Longhand::ColumnGap(value) => self.column_gap = Some(value),
            Longhand::Opacity(value) => self.opacity = Some(value),
            Longhand::Display(value) => self.display = Some(value),
            Longhand::Visible(value) => self.visible = Some(value),
            Longhand::OverflowX(value) => self.overflow_x = Some(value),
            Longhand::OverflowY(value) => self.overflow_y = Some(value),
            Longhand::Position(value) => self.position = Some(value),
            Longhand::Inset(side, value) => self.inset[side.index()] = Some(value),
            Longhand::Width(value) => self.width = Some(value),
            Longhand::Height(value) => self.height = Some(value),
            Longhand::MinWidth(value) => self.min_width = Some(value),
            Longhand::MinHeight(value) => self.min_height = Some(value),
            Longhand::MaxWidth(value) => self.max_width = Some(value),
            Longhand::MaxHeight(value) => self.max_height = Some(value),
            Longhand::AspectRatio(value) => self.aspect_ratio = Some(value),
            Longhand::FlexDirection(value) => self.flex_direction = Some(value),
            Longhand::FlexWrap(value) => self.flex_wrap = Some(value),
            Longhand::FlexGrow(value) => self.flex_grow = Some(value),
            Longhand::FlexShrink(value) => self.flex_shrink = Some(value),
            Longhand::FlexBasis(value) => self.flex_basis = Some(value),
            Longhand::AlignItems(value) => self.align_items = Some(value),
            Longhand::AlignSelf(value) => self.align_self = Some(value),
            Longhand::AlignContent(value) => self.align_content = Some(value),
            Longhand::JustifyContent(value) => self.justify_content = Some(value),
            Longhand::Cursor(value) => self.cursor = Some(value),
            Longhand::FontSizeEm(value) => {
                self.font_size_em = Some(value);
                self.font_size = None;
            }
            Longhand::ListStyle(value) => self.list_style = Some(value),
        }
    }
}

/// Variables supplied from outside the stylesheet, by name with `--`: the
/// design tokens of the theme in use, which the stylesheet's own custom
/// properties can override, and the values of the theme's settings (themes
/// section 6), which take precedence over everything.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Variables {
    tokens: HashMap<String, String>,
    settings: HashMap<String, String>,
}

impl Variables {
    #[cfg(test)]
    pub fn new() -> Self {
        Self::default()
    }

    /// The design tokens of `theme` (themes section 4.1): each color as
    /// `--{key with dots replaced by hyphens}`, such as
    /// `--primary-background`, and the fonts, the font size, and the radii.
    pub fn from_theme(theme: &Theme) -> Self {
        Self {
            tokens: token_variables(theme),
            settings: HashMap::new(),
        }
    }

    pub fn with_settings(mut self, settings: impl IntoIterator<Item = (String, String)>) -> Self {
        self.settings.extend(settings);
        self
    }
}

/// Where the theme keeps a color token.
type ColorOf = fn(&ThemeColor) -> Hsla;

/// The color tokens of GPUI Kit's theme format and where the theme keeps
/// them.
const COLOR_TOKENS: &[(&str, ColorOf)] = &[
    ("accent.background", |c| c.accent),
    ("accent.foreground", |c| c.accent_foreground),
    ("accordion.background", |c| c.accordion),
    ("background", |c| c.background),
    ("border", |c| c.border),
    ("button.background", |c| c.button),
    ("button.active.background", |c| c.button_active),
    ("button.foreground", |c| c.button_foreground),
    ("button.hover.background", |c| c.button_hover),
    ("button.danger.background", |c| c.button_danger),
    ("button.danger.active.background", |c| {
        c.button_danger_active
    }),
    ("button.danger.foreground", |c| c.button_danger_foreground),
    ("button.danger.hover.background", |c| c.button_danger_hover),
    ("button.info.background", |c| c.button_info),
    ("button.info.active.background", |c| c.button_info_active),
    ("button.info.foreground", |c| c.button_info_foreground),
    ("button.info.hover.background", |c| c.button_info_hover),
    ("button.primary.background", |c| c.button_primary),
    ("button.primary.active.background", |c| {
        c.button_primary_active
    }),
    ("button.primary.foreground", |c| c.button_primary_foreground),
    ("button.primary.hover.background", |c| {
        c.button_primary_hover
    }),
    ("button.secondary.background", |c| c.button_secondary),
    ("button.secondary.active.background", |c| {
        c.button_secondary_active
    }),
    ("button.secondary.foreground", |c| {
        c.button_secondary_foreground
    }),
    ("button.secondary.hover.background", |c| {
        c.button_secondary_hover
    }),
    ("button.success.background", |c| c.button_success),
    ("button.success.active.background", |c| {
        c.button_success_active
    }),
    ("button.success.foreground", |c| c.button_success_foreground),
    ("button.success.hover.background", |c| {
        c.button_success_hover
    }),
    ("button.warning.background", |c| c.button_warning),
    ("button.warning.active.background", |c| {
        c.button_warning_active
    }),
    ("button.warning.foreground", |c| c.button_warning_foreground),
    ("button.warning.hover.background", |c| {
        c.button_warning_hover
    }),
    ("group_box.background", |c| c.group_box),
    ("group_box.foreground", |c| c.group_box_foreground),
    ("caret", |c| c.caret),
    ("chart.1", |c| c.chart_1),
    ("chart.2", |c| c.chart_2),
    ("chart.3", |c| c.chart_3),
    ("chart.4", |c| c.chart_4),
    ("chart.5", |c| c.chart_5),
    ("chart.bullish", |c| c.chart_bullish),
    ("chart.bearish", |c| c.chart_bearish),
    ("chart.grid", |c| c.chart_grid),
    ("danger.background", |c| c.danger),
    ("danger.active.background", |c| c.danger_active),
    ("danger.foreground", |c| c.danger_foreground),
    ("danger.hover.background", |c| c.danger_hover),
    ("description_list.label.background", |c| {
        c.description_list_label
    }),
    ("description_list.label.foreground", |c| {
        c.description_list_label_foreground
    }),
    ("drag.border", |c| c.drag_border),
    ("drop_target.background", |c| c.drop_target),
    ("foreground", |c| c.foreground),
    ("info.background", |c| c.info),
    ("info.active.background", |c| c.info_active),
    ("info.foreground", |c| c.info_foreground),
    ("info.hover.background", |c| c.info_hover),
    ("input.border", |c| c.input),
    ("link", |c| c.link),
    ("link.active", |c| c.link_active),
    ("link.hover", |c| c.link_hover),
    ("list.background", |c| c.list),
    ("list.active.background", |c| c.list_active),
    ("list.active.border", |c| c.list_active_border),
    ("list.even.background", |c| c.list_even),
    ("list.head.background", |c| c.list_head),
    ("list.hover.background", |c| c.list_hover),
    ("list.highlight.foreground", |c| c.list_highlight_foreground),
    ("muted.background", |c| c.muted),
    ("muted.foreground", |c| c.muted_foreground),
    ("popover.background", |c| c.popover),
    ("popover.foreground", |c| c.popover_foreground),
    ("primary.background", |c| c.primary),
    ("primary.active.background", |c| c.primary_active),
    ("primary.foreground", |c| c.primary_foreground),
    ("primary.hover.background", |c| c.primary_hover),
    ("progress.bar.background", |c| c.progress_bar),
    ("ring", |c| c.ring),
    ("scrollbar.background", |c| c.scrollbar),
    ("scrollbar.thumb.background", |c| c.scrollbar_thumb),
    ("scrollbar.thumb.hover.background", |c| {
        c.scrollbar_thumb_hover
    }),
    ("secondary.background", |c| c.secondary),
    ("secondary.active.background", |c| c.secondary_active),
    ("secondary.foreground", |c| c.secondary_foreground),
    ("secondary.hover.background", |c| c.secondary_hover),
    ("selection.background", |c| c.selection),
    ("sidebar.background", |c| c.sidebar),
    ("sidebar.accent.background", |c| c.sidebar_accent),
    ("sidebar.accent.foreground", |c| c.sidebar_accent_foreground),
    ("sidebar.border", |c| c.sidebar_border),
    ("sidebar.foreground", |c| c.sidebar_foreground),
    ("sidebar.primary.background", |c| c.sidebar_primary),
    ("sidebar.primary.foreground", |c| {
        c.sidebar_primary_foreground
    }),
    ("skeleton.background", |c| c.skeleton),
    ("slider.background", |c| c.slider_bar),
    ("slider.thumb.background", |c| c.slider_thumb),
    ("success.background", |c| c.success),
    ("success.foreground", |c| c.success_foreground),
    ("success.hover.background", |c| c.success_hover),
    ("success.active.background", |c| c.success_active),
    ("switch.background", |c| c.switch),
    ("switch.thumb.background", |c| c.switch_thumb),
    ("tab.background", |c| c.tab),
    ("tab.active.background", |c| c.tab_active),
    ("tab.active.foreground", |c| c.tab_active_foreground),
    ("tab_bar.background", |c| c.tab_bar),
    ("tab_bar.segmented.background", |c| c.tab_bar_segmented),
    ("tab.foreground", |c| c.tab_foreground),
    ("table.background", |c| c.table),
    ("table.active.background", |c| c.table_active),
    ("table.active.border", |c| c.table_active_border),
    ("table.even.background", |c| c.table_even),
    ("table.head.background", |c| c.table_head),
    ("table.head.foreground", |c| c.table_head_foreground),
    ("table.foot.background", |c| c.table_foot),
    ("table.foot.foreground", |c| c.table_foot_foreground),
    ("table.hover.background", |c| c.table_hover),
    ("table.row.border", |c| c.table_row_border),
    ("title_bar.background", |c| c.title_bar),
    ("title_bar.border", |c| c.title_bar_border),
    ("status_bar.background", |c| c.status_bar),
    ("status_bar.border", |c| c.status_bar_border),
    ("warning.background", |c| c.warning),
    ("warning.active.background", |c| c.warning_active),
    ("warning.hover.background", |c| c.warning_hover),
    ("warning.foreground", |c| c.warning_foreground),
    ("overlay", |c| c.overlay),
    ("window.border", |c| c.window_border),
    ("base.blue", |c| c.blue),
    ("base.blue.light", |c| c.blue_light),
    ("base.cyan", |c| c.cyan),
    ("base.cyan.light", |c| c.cyan_light),
    ("base.green", |c| c.green),
    ("base.green.light", |c| c.green_light),
    ("base.magenta", |c| c.magenta),
    ("base.magenta.light", |c| c.magenta_light),
    ("base.red", |c| c.red),
    ("base.red.light", |c| c.red_light),
    ("base.yellow", |c| c.yellow),
    ("base.yellow.light", |c| c.yellow_light),
];

/// A family name as a CSS string.
fn css_string(text: &str) -> String {
    let mut out = String::from('"');
    for c in text.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// Zero-allocation hash across every design token of `theme` (mode, fonts,
/// sizes, radii, and all 120+ `COLOR_TOKENS`) so `Appearance::variables_rc`
/// detects any `Theme` mutation reliably.
pub(super) fn theme_fingerprint(theme: &Theme) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    theme.mode.is_dark().hash(&mut hasher);
    theme.font_family.as_ref().hash(&mut hasher);
    theme.mono_font_family.as_ref().hash(&mut hasher);
    f32::from(theme.font_size).to_bits().hash(&mut hasher);
    f32::from(theme.radius).to_bits().hash(&mut hasher);
    f32::from(theme.radius_lg).to_bits().hash(&mut hasher);
    for &(_, color_of) in COLOR_TOKENS {
        let c = color_of(&theme.colors);
        c.h.to_bits().hash(&mut hasher);
        c.s.to_bits().hash(&mut hasher);
        c.l.to_bits().hash(&mut hasher);
        c.a.to_bits().hash(&mut hasher);
    }
    hasher.finish()
}

fn token_variables(theme: &Theme) -> HashMap<String, String> {
    let mut tokens: HashMap<String, String> = COLOR_TOKENS
        .iter()
        .map(|(key, color)| {
            (
                format!("--{}", key.replace('.', "-")),
                css_hex(color(&theme.colors)),
            )
        })
        .collect();
    tokens.insert("--font-family".into(), css_string(&theme.font_family));
    tokens.insert(
        "--mono-font-family".into(),
        css_string(&theme.mono_font_family),
    );
    tokens.insert(
        "--font-size".into(),
        format!("{}px", f32::from(theme.font_size)),
    );
    tokens.insert("--radius".into(), format!("{}px", f32::from(theme.radius)));
    tokens.insert(
        "--radius-lg".into(),
        format!("{}px", f32::from(theme.radius_lg)),
    );
    for (name, color) in super::code_colors::variables(theme) {
        tokens.insert(name, css_hex(color));
    }
    tokens
}

impl Stylesheet {
    /// Parses a stylesheet. Rules with unknown names, unsupported selectors,
    /// or unsupported at-rules are left out, and so are declarations that
    /// are not understood; each is reported.
    pub fn parse(text: &str, vocabulary: &Vocabulary) -> Self {
        Self::parse_scoped(text, vocabulary, None)
    }

    /// Parses a plugin's stylesheet (plugins, section 5.6): its selectors
    /// name the elements of its views and apply inside them only, as if each
    /// began with `plugin-view[id="<plugin>"]`, so that a plugin cannot
    /// restyle the client's interface.
    pub fn parse_for_plugin(text: &str, vocabulary: &Vocabulary, plugin: &str) -> Self {
        Self::parse_scoped(text, vocabulary, Some(plugin))
    }

    fn parse_scoped(text: &str, vocabulary: &Vocabulary, plugin: Option<&str>) -> Self {
        let mut parser = Parser::new(text);
        let mut rules_parser = Rules {
            vocabulary,
            plugin,
            media: Media::default(),
            report: StyleReport::default(),
            rules: Vec::new(),
        };
        let results: Vec<_> = StyleSheetParser::new(&mut parser, &mut rules_parser).collect();
        for result in results {
            if let Err((_, slice, location)) = result {
                let text = first_line(slice);
                if !text.is_empty() {
                    rules_parser
                        .report
                        .issues
                        .push((location.line + 1, Issue::Selector(text)));
                }
            }
        }
        let Rules { report, rules, .. } = rules_parser;
        let mut by_id: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        let mut by_class: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        let mut by_name: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        let mut by_attr: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        let mut universal: Vec<(usize, usize)> = Vec::new();
        let mut styled_names: HashSet<String> = HashSet::new();
        let mut hover_index = StateIndex::default();
        let mut active_index = StateIndex::default();
        let mut media_breakpoints: Vec<f32> = Vec::new();
        let mut uses_viewport_units = false;
        let mut has_custom_declarations = false;
        for (rule_index, rule) in rules.iter().enumerate() {
            if let Some(min_w) = rule.media.min_width {
                media_breakpoints.push(min_w);
            }
            if let Some(max_w) = rule.media.max_width {
                media_breakpoints.push(max_w);
            }
            for decl in &rule.declarations {
                match decl {
                    Declaration::Custom { text, .. } => {
                        has_custom_declarations = true;
                        if contains_viewport_unit(text) {
                            uses_viewport_units = true;
                        }
                    }
                    Declaration::Deferred { text, .. } => {
                        if contains_viewport_unit(text) {
                            uses_viewport_units = true;
                        }
                    }
                    Declaration::Parsed(longhands) => {
                        if longhands.iter().any(longhand_uses_viewport) {
                            uses_viewport_units = true;
                        }
                    }
                }
            }
            for (selector_index, selector) in rule.selectors.iter().enumerate() {
                let last = &selector.compounds[selector.compounds.len() - 1];
                if !last.name.is_empty() {
                    styled_names.insert(last.name.clone());
                }
                if last.states.contains(States::HOVER) {
                    hover_index.record(last);
                }
                if last.states.contains(States::ACTIVE) {
                    active_index.record(last);
                }
                // Bucket priority: #id > .class > tag > [attr] > *
                if let Some(id) = &last.id {
                    by_id
                        .entry(id.clone())
                        .or_default()
                        .push((rule_index, selector_index));
                } else if let Some(first_class) = last.classes.first() {
                    by_class
                        .entry(first_class.clone())
                        .or_default()
                        .push((rule_index, selector_index));
                } else if !last.name.is_empty() {
                    by_name
                        .entry(last.name.clone())
                        .or_default()
                        .push((rule_index, selector_index));
                } else if let Some((attr, _)) = last.attributes.first() {
                    by_attr
                        .entry(attr.clone())
                        .or_default()
                        .push((rule_index, selector_index));
                } else if let Some(attr) = last.present.first() {
                    by_attr
                        .entry(attr.clone())
                        .or_default()
                        .push((rule_index, selector_index));
                } else {
                    universal.push((rule_index, selector_index));
                }
            }
        }
        media_breakpoints.sort_by(|a, b| a.total_cmp(b));
        media_breakpoints.dedup_by(|a, b| a.to_bits() == b.to_bits());
        Self {
            plugin: plugin.is_some(),
            rules,
            by_id,
            by_class,
            by_name,
            by_attr,
            universal,
            styled_names,
            hover_index,
            active_index,
            media_breakpoints,
            uses_viewport_units,
            has_custom_declarations,
            report,
        }
    }

    pub fn report(&self) -> &StyleReport {
        &self.report
    }

    /// Whether a rule styles parts named `name`.
    pub fn styles(&self, name: &str) -> bool {
        self.styled_names.contains(name)
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Sorted `@media` width breakpoints (`min-width` / `max-width`) in pixels.
    pub fn media_breakpoints(&self) -> &[f32] {
        &self.media_breakpoints
    }

    /// Whether any rule in this stylesheet references `vw` or `vh` units.
    pub fn uses_viewport_units(&self) -> bool {
        self.uses_viewport_units
    }

    /// Whether any `:hover` / `:active` rule in this stylesheet could match
    /// `part` as its subject.
    pub fn uses_state_for(&self, state: States, part: &Part) -> bool {
        match state {
            States::HOVER => self.hover_index.may_match(part),
            States::ACTIVE => self.active_index.may_match(part),
            _ => self.uses_state(state),
        }
    }

    /// The rules that apply to the last part of `chain`, in cascade order:
    /// by specificity, then by their order in the stylesheet.
    fn matching(&self, chain: &[Part], dark: bool, width: Option<f32>) -> Vec<usize> {
        let Some(last) = chain.last() else {
            return Vec::new();
        };
        let mut matched: Vec<((u16, u16), usize)> = Vec::new();
        let mut consider = |candidates: &[(usize, usize)]| {
            for &(rule_index, selector_index) in candidates {
                let rule = &self.rules[rule_index];
                let applies = rule.media.applies(dark, width);
                let selector = &rule.selectors[selector_index];
                if applies && selector.matches(chain) {
                    // A rule that matches through several selectors counts with
                    // its most specific one.
                    match matched.iter_mut().find(|(_, known)| *known == rule_index) {
                        Some(entry) => entry.0 = entry.0.max(selector.specificity),
                        None => matched.push((selector.specificity, rule_index)),
                    }
                }
            }
        };
        if !self.by_id.is_empty()
            && let Some(id) = last.attribute("id")
            && let Some(by_id) = self.by_id.get(id)
        {
            consider(by_id);
        }
        if !self.by_class.is_empty()
            && let Some(class_attr) = last.attribute("class")
        {
            for cls in class_attr.split_ascii_whitespace() {
                if let Some(by_class) = self.by_class.get(cls) {
                    consider(by_class);
                }
            }
        }
        if let Some(by_name) = self.by_name.get(last.name) {
            consider(by_name);
        }
        if !self.by_attr.is_empty() {
            for (name, _) in last.attributes {
                if let Some(by_attr) = self.by_attr.get(*name) {
                    consider(by_attr);
                }
            }
        }
        if !self.universal.is_empty() {
            consider(&self.universal);
        }
        matched.sort();
        matched.into_iter().map(|(_, rule)| rule).collect()
    }

    /// The custom properties in effect at the last part of `chain`, as CSS
    /// computes them: each part's declarations, with their `var()`
    /// resolved at that part, over the values its parent inherits.
    /// The tokens of `variables` are inherited from the window, under every
    /// declaration; its settings take precedence everywhere.
    fn custom_properties(
        &self,
        chain: &[Part],
        dark: bool,
        width: Option<f32>,
        variables: &Variables,
        budget: &mut Budget,
    ) -> HashMap<String, String> {
        let mut computed: HashMap<String, String> = variables.tokens.clone();
        for end in 1..=chain.len() {
            let mut declared: Vec<(&String, &String)> = Vec::new();
            for rule in self.matching(&chain[..end], dark, width) {
                for declaration in &self.rules[rule].declarations {
                    if let Declaration::Custom { name, text } = declaration {
                        declared.retain(|(known, _)| *known != name);
                        declared.push((name, text));
                    }
                }
            }
            if declared.is_empty() {
                continue;
            }
            let mut scope = computed.clone();
            for (name, text) in &declared {
                scope.insert((*name).clone(), (*text).clone());
            }
            scope.extend(
                variables
                    .settings
                    .iter()
                    .map(|(name, value)| (name.clone(), value.clone())),
            );
            for (name, text) in declared {
                // A value that cannot be resolved makes the property
                // invalid, and its uses fall back.
                match substitute(text, &scope, budget) {
                    Some(value) => computed.insert(name.clone(), value),
                    None => computed.remove(name),
                };
            }
        }
        computed.extend(
            variables
                .settings
                .iter()
                .map(|(name, value)| (name.clone(), value.clone())),
        );
        computed
    }

    /// The style of the last part of `chain`.
    pub fn style(&self, chain: &[Part], dark: bool, variables: &Variables) -> PartStyle {
        self.style_at(chain, dark, None, variables)
    }

    /// Attribute names (other than `class`) inspected by any selector in this
    /// stylesheet (`"id"` is included only when `#id` or `[id=...]` selectors
    /// exist on non-`plugin-view` compounds; skips both the synthetic index-0
    /// wrapper in plugin sheets and `plugin-view[id="..."]` in theme sheets).
    pub fn selector_attributes(&self) -> std::collections::HashSet<String> {
        let mut attrs = std::collections::HashSet::new();
        let skip = usize::from(self.plugin);
        for rule in &self.rules {
            for selector in &rule.selectors {
                for compound in selector.compounds.iter().skip(skip) {
                    let is_plugin_view = compound.name == PLUGIN_VIEW;
                    if compound.id.is_some() && !is_plugin_view {
                        attrs.insert("id".to_owned());
                    }
                    for (name, _) in &compound.attributes {
                        if is_plugin_view && name == "id" {
                            continue;
                        }
                        attrs.insert(name.clone());
                    }
                    for name in &compound.present {
                        if is_plugin_view && name == "id" {
                            continue;
                        }
                        attrs.insert(name.clone());
                    }
                }
            }
        }
        attrs
    }

    /// Whether any selector in this stylesheet references `state`.
    pub fn uses_state(&self, state: States) -> bool {
        self.rules.iter().any(|rule| {
            rule.selectors.iter().any(|selector| {
                selector
                    .compounds
                    .iter()
                    .any(|compound| compound.states.contains(state))
            })
        })
    }

    pub fn style_at(
        &self,
        chain: &[Part],
        dark: bool,
        width: Option<f32>,
        variables: &Variables,
    ) -> PartStyle {
        self.style_at_with_inline(chain, dark, width, variables, None)
    }

    /// Computes the style of `chain` from this stylesheet and optionally
    /// overlays `inline` (`style="..."`) declarations evaluated in the same
    /// custom-property scope (so `style="color: var(--plugin-var)"` resolves
    /// plugin custom properties without a second ancestor walk).
    pub fn style_at_with_inline(
        &self,
        chain: &[Part],
        dark: bool,
        width: Option<f32>,
        variables: &Variables,
        inline: Option<&InlineStyle>,
    ) -> PartStyle {
        let mut style = PartStyle::default();
        let matching = self.matching(chain, dark, width);
        let has_inline = inline.is_some_and(|inline| !inline.is_empty());
        if matching.is_empty() && !has_inline {
            return style;
        }
        let mut custom: Option<HashMap<String, String>> = None;
        let mut budget = Budget::new();
        let apply_declarations = |declarations: &[Declaration],
                                  plugin_mode: bool,
                                  custom: &mut Option<HashMap<String, String>>,
                                  budget: &mut Budget,
                                  style: &mut PartStyle| {
            for declaration in declarations {
                match declaration {
                    Declaration::Parsed(longhands) => {
                        for longhand in longhands {
                            style.set(longhand);
                        }
                    }
                    Declaration::Deferred { property, text } => {
                        let scope: &HashMap<String, String> = if let Some(custom_map) =
                            custom.as_ref()
                        {
                            custom_map
                        } else if !self.has_custom_declarations && variables.settings.is_empty() {
                            &variables.tokens
                        } else {
                            custom.get_or_insert_with(|| {
                                if !self.has_custom_declarations {
                                    let mut map = variables.tokens.clone();
                                    map.extend(
                                        variables
                                            .settings
                                            .iter()
                                            .map(|(name, value)| (name.clone(), value.clone())),
                                    );
                                    map
                                } else {
                                    self.custom_properties(chain, dark, width, variables, budget)
                                }
                            })
                        };
                        // Invalid once substituted: the declaration does
                        // nothing.
                        if let Some(text) = substitute(text, scope, budget)
                            && let Ok(parsed) = parse_value(*property, &text)
                            && (plugin_mode || !parsed.longhands.iter().any(Longhand::is_relative))
                        {
                            for longhand in &parsed.longhands {
                                style.set(longhand);
                            }
                        }
                    }
                    Declaration::Custom { .. } => {}
                }
            }
        };
        for rule in matching {
            apply_declarations(
                &self.rules[rule].declarations,
                self.plugin,
                &mut custom,
                &mut budget,
                &mut style,
            );
        }
        if let Some(inline) = inline.filter(|inline| !inline.is_empty()) {
            // Inline custom properties override inherited ones on this element.
            let inline_customs: Vec<(&String, &String)> = inline
                .declarations
                .iter()
                .filter_map(|decl| match decl {
                    Declaration::Custom { name, text } => Some((name, text)),
                    _ => None,
                })
                .collect();
            if !inline_customs.is_empty() {
                let base = custom.get_or_insert_with(|| {
                    if !self.has_custom_declarations {
                        let mut map = variables.tokens.clone();
                        map.extend(
                            variables
                                .settings
                                .iter()
                                .map(|(name, value)| (name.clone(), value.clone())),
                        );
                        map
                    } else {
                        self.custom_properties(chain, dark, width, variables, &mut budget)
                    }
                });
                let mut scope = base.clone();
                for (name, text) in &inline_customs {
                    scope.insert((*name).clone(), (*text).clone());
                }
                scope.extend(
                    variables
                        .settings
                        .iter()
                        .map(|(name, value)| (name.clone(), value.clone())),
                );
                for (name, text) in inline_customs {
                    match substitute(text, &scope, &mut budget) {
                        Some(value) => base.insert(name.clone(), value),
                        None => base.remove(name),
                    };
                }
                base.extend(
                    variables
                        .settings
                        .iter()
                        .map(|(name, value)| (name.clone(), value.clone())),
                );
            }
            apply_declarations(
                &inline.declarations,
                true,
                &mut custom,
                &mut budget,
                &mut style,
            );
        }
        style
    }
}

fn contains_viewport_unit(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("vw") || lower.contains("vh")
}

fn longhand_uses_viewport(longhand: &Longhand) -> bool {
    let is_vp = |len: Length| matches!(len, Length::ViewWidth(_) | Length::ViewHeight(_));
    match *longhand {
        Longhand::Padding(_, len)
        | Longhand::Margin(_, len)
        | Longhand::RowGap(len)
        | Longhand::ColumnGap(len)
        | Longhand::Inset(_, len)
        | Longhand::Width(len)
        | Longhand::Height(len)
        | Longhand::MinWidth(len)
        | Longhand::MinHeight(len)
        | Longhand::MaxWidth(len)
        | Longhand::MaxHeight(len)
        | Longhand::FlexBasis(len) => is_vp(len),
        _ => false,
    }
}

/// `text` with each `var(--name)` or `var(--name, fallback)` replaced by the
/// variable's value, or the fallback; `None` if a variable has neither, if
/// substitution goes too deep, as with a variable that refers to itself, or
/// if it exceeds its budget of resolutions or the longest value.
fn substitute(
    text: &str,
    variables: &HashMap<String, String>,
    budget: &mut Budget,
) -> Option<String> {
    let mut local = MAX_RESOLUTIONS_PER_VALUE;
    expand(text, variables, budget, &mut local, 0)
}

fn expand(
    text: &str,
    variables: &HashMap<String, String>,
    budget: &mut Budget,
    local: &mut usize,
    depth: usize,
) -> Option<String> {
    if depth > MAX_SUBSTITUTIONS {
        return None;
    }
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = find_var(rest) {
        out.push_str(&rest[..start]);
        let open = start + "var(".len();
        // The matching parenthesis, outside strings.
        let mut level = 1usize;
        let mut quote = None;
        let mut end = None;
        for (offset, c) in rest[open..].char_indices() {
            match (quote, c) {
                (Some(q), c) if c == q => quote = None,
                (Some(_), _) => {}
                (None, '"' | '\'') => quote = Some(c),
                (None, '(') => level += 1,
                (None, ')') => {
                    level -= 1;
                    if level == 0 {
                        end = Some(open + offset);
                        break;
                    }
                }
                _ => {}
            }
        }
        let end = end?;
        let inside = &rest[open..end];
        let (name, fallback) = match top_level_comma(inside) {
            Some(comma) => (inside[..comma].trim(), Some(inside[comma + 1..].trim())),
            None => (inside.trim(), None),
        };
        if !name.starts_with("--") || *local == 0 || budget.remaining == 0 {
            return None;
        }
        *local -= 1;
        budget.remaining -= 1;
        let value = match variables.get(name) {
            Some(value) => expand(value, variables, budget, local, depth + 1)?,
            None => expand(fallback?, variables, budget, local, depth + 1)?,
        };
        out.push_str(&value);
        if out.len() > MAX_SUBSTITUTED {
            return None;
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    (out.len() <= MAX_SUBSTITUTED).then_some(out)
}

/// The position of the first `var(` outside strings, case-insensitively.
fn find_var(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut quote = None;
    for (index, &byte) in bytes.iter().enumerate() {
        match (quote, byte) {
            (Some(q), b) if b == q => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(byte),
            (None, _) => {
                if bytes.len() >= index + 4
                    && bytes[index..index + 4].eq_ignore_ascii_case(b"var(")
                    && (index == 0 || !is_name_byte(bytes[index - 1]))
                {
                    return Some(index);
                }
            }
        }
    }
    None
}

fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
}

/// The first comma of `text` outside parentheses and strings.
fn top_level_comma(text: &str) -> Option<usize> {
    let mut level = 0usize;
    let mut quote = None;
    for (index, c) in text.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '(') => level += 1,
            (None, ')') => level = level.saturating_sub(1),
            (None, ',') if level == 0 => return Some(index),
            _ => {}
        }
    }
    None
}

fn first_line(text: &str) -> String {
    let line = text.trim().lines().next().unwrap_or_default().trim();
    line.chars().take(80).collect()
}

/// The parser of the stylesheet's rules.
struct Rules<'a> {
    vocabulary: &'a Vocabulary,
    /// The plugin whose stylesheet this is, which may style only its own
    /// views.
    plugin: Option<&'a str>,
    /// What the `@media` block being parsed selects by.
    media: Media,
    report: StyleReport,
    rules: Vec<Rule>,
}

/// A selector the subset does not support.
struct Refused;

impl<'i> QualifiedRuleParser<'i> for Rules<'_> {
    type Prelude = Option<Vec<Selector>>;
    type QualifiedRule = ();
    type Error = ();

    fn parse_prelude(&mut self, input: &mut Parser<'i>) -> Result<Self::Prelude, ParseError<()>> {
        let line = input.current_source_location().line + 1;
        let start = input.position();
        let selectors = selector_list(input);
        let text = first_line(input.slice_from(start));
        match selectors {
            Ok(mut selectors) => {
                // Outside plugin views, a theme's selectors name parts.
                let nameless = self.plugin.is_none()
                    && selectors.iter().any(|selector| {
                        selector
                            .compounds
                            .iter()
                            .take_while(|compound| compound.name != PLUGIN_VIEW)
                            .any(|compound| compound.name.is_empty())
                    });
                if nameless {
                    self.report.issues.push((line, Issue::Selector(text)));
                    return Ok(None);
                }
                if let Some(plugin) = self.plugin {
                    // Inside the plugin's own views. `:root` maps directly to
                    // `plugin-view[id="<plugin>"]` so `:root { --x: ... }`
                    // propagates to every element in the view.
                    let root_wrapper = || Compound {
                        name: PLUGIN_VIEW.to_owned(),
                        states: States::NONE,
                        attributes: vec![("id".to_owned(), plugin.to_owned())],
                        present: Vec::new(),
                        classes: Vec::new(),
                        id: None,
                        root: false,
                    };
                    for selector in &mut selectors {
                        if selector.compounds.first().is_some_and(|c| c.root) {
                            let first = &mut selector.compounds[0];
                            if !first.name.is_empty()
                                || !first.classes.is_empty()
                                || first.id.is_some()
                                || !first.attributes.is_empty()
                                || !first.present.is_empty()
                            {
                                self.report.issues.push((line, Issue::Selector(text)));
                                return Ok(None);
                            }
                            let states = first.states;
                            *first = root_wrapper();
                            first.states = states;
                        } else {
                            selector.compounds.insert(0, root_wrapper());
                            selector.combinators.insert(0, Combinator::Descendant);
                        }
                        if selector.compounds.iter().skip(1).any(|c| c.root) {
                            self.report.issues.push((line, Issue::Selector(text)));
                            return Ok(None);
                        }
                    }
                } else if selectors
                    .iter()
                    .any(|selector| selector.compounds.iter().any(|c| c.root))
                {
                    self.report.issues.push((line, Issue::Selector(text)));
                    return Ok(None);
                }
                // Names after `plugin-view` are the plugin's.
                let unknown: Vec<String> = selectors
                    .iter()
                    .flat_map(|selector| {
                        selector
                            .compounds
                            .iter()
                            .take_while(|compound| compound.name != PLUGIN_VIEW)
                    })
                    .map(|compound| compound.name.clone())
                    .filter(|name| !self.vocabulary.knows(name))
                    .collect();
                if unknown.is_empty() {
                    Ok(Some(selectors))
                } else {
                    self.report.unknown_names.extend(unknown);
                    Ok(None)
                }
            }
            Err(Refused) => {
                self.report.issues.push((line, Issue::Selector(text)));
                // Consume the rest of the prelude; the block is skipped.
                while input.next().is_ok() {}
                Ok(None)
            }
        }
    }

    fn parse_block(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<(), ParseError<()>> {
        let Some(selectors) = prelude else {
            // The block of a rule that is left out.
            while input.next().is_ok() {}
            return Ok(());
        };
        let mut body = Declarations {
            report: &mut self.report,
            declarations: Vec::new(),
            plugin: self.plugin.is_some(),
        };
        let results: Vec<_> = RuleBodyParser::new(input, &mut body).collect();
        for result in results {
            if let Err((_, slice, location)) = result {
                let text = first_line(slice);
                if !text.is_empty() {
                    body.report
                        .issues
                        .push((location.line + 1, Issue::Value(text)));
                }
            }
        }
        let declarations = body.declarations;
        if self.rules.len() < MAX_RULES && !declarations.is_empty() {
            self.rules.push(Rule {
                selectors,
                media: self.media,
                declarations,
            });
        }
        Ok(())
    }
}

impl<'i> AtRuleParser<'i> for Rules<'_> {
    type Prelude = Option<Media>;
    type AtRule = ();
    type Error = ();

    fn parse_prelude(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
    ) -> Result<Self::Prelude, ParseError<()>> {
        let line = input.current_source_location().line + 1;
        let start = input.position();
        let plugin = self.plugin.is_some();
        let nested = self.media != Media::default();
        let media = if name.eq_ignore_ascii_case("media") && !nested {
            input
                .try_parse(|input| media_query(input, plugin))
                .ok()
                .filter(|_| input.is_exhausted())
        } else {
            None
        };
        if media.is_none() {
            while input.next().is_ok() {}
            let text = format!("@{name} {}", first_line(input.slice_from(start)));
            self.report
                .issues
                .push((line, Issue::AtRule(text.trim().to_owned())));
        }
        Ok(media)
    }

    fn rule_without_block(
        &mut self,
        _prelude: Self::Prelude,
        _start: &ParserState,
    ) -> Result<(), ()> {
        Ok(())
    }

    fn parse_block(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<(), ParseError<()>> {
        let Some(media) = prelude else {
            while input.next().is_ok() {}
            return Ok(());
        };
        self.media = media;
        let results: Vec<_> = StyleSheetParser::new(input, self).collect();
        self.media = Media::default();
        for result in results {
            if let Err((_, slice, location)) = result {
                let text = first_line(slice);
                if !text.is_empty() {
                    self.report
                        .issues
                        .push((location.line + 1, Issue::Selector(text)));
                }
            }
        }
        Ok(())
    }
}

/// A media query: features in parentheses joined by `and`, of
/// `prefers-color-scheme`, and, in a plugin's stylesheet, `min-width` and
/// `max-width` in pixels or `rem`.
fn media_query(input: &mut Parser, plugin: bool) -> Result<Media, ParseError<()>> {
    let mut media = Media::default();
    loop {
        input.expect_parenthesis_block()?;
        input.parse_nested_block(|input| {
            let feature = input.expect_ident_cloned()?.to_ascii_lowercase();
            input.expect_colon()?;
            match &*feature {
                "prefers-color-scheme" => {
                    let value = input.expect_ident_cloned()?;
                    media.scheme = Some(match &*value.to_ascii_lowercase() {
                        "dark" => Scheme::Dark,
                        "light" => Scheme::Light,
                        _ => return Err(ParseError::<()>::custom(())),
                    });
                }
                "min-width" | "max-width" if plugin => {
                    let pixels = match input.next()?.clone() {
                        Token::Dimension { value, unit, .. } => match &*unit.to_ascii_lowercase() {
                            "px" => value,
                            "rem" => value * 16.,
                            _ => return Err(ParseError::<()>::custom(())),
                        },
                        Token::Number { value: 0., .. } => 0.,
                        _ => return Err(ParseError::<()>::custom(())),
                    };
                    if feature == "min-width" {
                        media.min_width = Some(pixels);
                    } else {
                        media.max_width = Some(pixels);
                    }
                }
                _ => return Err(ParseError::<()>::custom(())),
            }
            input.expect_exhausted()?;
            Ok(())
        })?;
        if input.is_exhausted() {
            return Ok(media);
        }
        input.expect_ident_matching("and")?;
    }
}

/// The parser of a rule's declarations.
struct Declarations<'a> {
    report: &'a mut StyleReport,
    declarations: Vec<Declaration>,
    /// Whether the stylesheet is a plugin's, which takes lengths relative
    /// to the font size and the view.
    plugin: bool,
}

impl<'i> DeclarationParser<'i> for Declarations<'_> {
    type Declaration = ();
    type Error = ();

    fn parse_value(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        _start: &ParserState,
    ) -> Result<(), ParseError<()>> {
        let line = input.current_source_location().line + 1;
        let start = input.position();
        while input.next().is_ok() {}
        let text = input.slice_from(start).trim();
        if name.starts_with("--") {
            if text.is_empty() || text.len() > 4096 {
                self.report
                    .issues
                    .push((line, Issue::Value(name.to_string())));
            } else {
                self.declarations.push(Declaration::Custom {
                    name: name.to_string(),
                    text: text.to_owned(),
                });
            }
            return Ok(());
        }
        let lowered = name.to_ascii_lowercase();
        let Some(property) = Property::from_name(&lowered) else {
            self.report.issues.push((line, Issue::Property(lowered)));
            return Ok(());
        };
        if find_var(text).is_some() {
            self.declarations.push(Declaration::Deferred {
                property,
                text: text.to_owned(),
            });
            return Ok(());
        }
        match parse_value(property, text) {
            Ok(parsed) if !self.plugin && parsed.longhands.iter().any(Longhand::is_relative) => {
                self.report.issues.push((
                    line,
                    Issue::Value(format!("{lowered}: {}", first_line(text))),
                ))
            }
            Ok(parsed) => self
                .declarations
                .push(Declaration::Parsed(parsed.longhands)),
            Err(_) => self.report.issues.push((
                line,
                Issue::Value(format!("{lowered}: {}", first_line(text))),
            )),
        }
        Ok(())
    }
}

impl<'i> AtRuleParser<'i> for Declarations<'_> {
    type Prelude = ();
    type AtRule = ();
    type Error = ();
}

impl<'i> QualifiedRuleParser<'i> for Declarations<'_> {
    type Prelude = ();
    type QualifiedRule = ();
    type Error = ();
}

impl<'i> RuleBodyItemParser<'i, (), ()> for Declarations<'_> {
    fn parse_declarations(&self) -> bool {
        true
    }

    // Nested rules are not supported.
    fn parse_qualified(&self) -> bool {
        false
    }
}

/// A list of selectors; any unsupported selector leaves the whole list
/// out, as in CSS.
fn selector_list(input: &mut Parser) -> Result<Vec<Selector>, Refused> {
    let mut selectors = Vec::new();
    loop {
        let selector = selector(input)?;
        selectors.push(selector);
        if selectors.len() > MAX_SELECTORS {
            return Err(Refused);
        }
        if input.is_exhausted() {
            return Ok(selectors);
        }
        input.expect_comma().map_err(|_| Refused)?;
    }
}

/// One selector: compounds joined by descendant (whitespace) or child
/// (`>`) combinators.
fn selector(input: &mut Parser) -> Result<Selector, Refused> {
    let mut compounds = Vec::new();
    let mut combinators = Vec::new();
    // Leading whitespace.
    while input
        .try_parse(|input| match input.next_including_whitespace() {
            Ok(Token::WhiteSpace(_)) => Ok(()),
            _ => Err(()),
        })
        .is_ok()
    {}
    loop {
        compounds.push(compound(input)?);
        if compounds.len() > MAX_COMPOUNDS {
            return Err(Refused);
        }
        // What follows: whitespace, `>`, a comma, or the end.
        let mut combinator = None;
        loop {
            let state = input.state();
            match input.next_including_whitespace() {
                Ok(Token::WhiteSpace(_)) => {
                    combinator.get_or_insert(Combinator::Descendant);
                }
                Ok(Token::Delim('>')) => {
                    if combinator == Some(Combinator::Child) {
                        return Err(Refused);
                    }
                    combinator = Some(Combinator::Child);
                }
                Ok(Token::Delim('+' | '~')) => return Err(Refused),
                Ok(_) => {
                    input.reset(&state);
                    break;
                }
                Err(_) => {
                    input.reset(&state);
                    break;
                }
            }
        }
        let state = input.state();
        let ends = input.is_exhausted() || matches!(input.next(), Ok(Token::Comma));
        input.reset(&state);
        if ends {
            if combinator == Some(Combinator::Child) {
                return Err(Refused);
            }
            break;
        }
        combinators.push(combinator.ok_or(Refused)?);
    }
    // Identifiers outweigh classes, attributes, and states, which outweigh
    // names, as in CSS.
    let specificity = compounds.iter().fold((0, 0), |(classes, names), compound| {
        (
            classes
                + 100 * u16::from(compound.id.is_some())
                + compound.states.count()
                + compound.attributes.len() as u16
                + compound.present.len() as u16
                + compound.classes.len() as u16,
            names + u16::from(!compound.name.is_empty()),
        )
    });
    Ok(Selector {
        compounds,
        combinators,
        specificity,
    })
}

/// A name followed by attributes, classes, an identifier, and states, with
/// no whitespace between; the name may be left out before the others.
fn compound(input: &mut Parser) -> Result<Compound, Refused> {
    let start = input.state();
    let name = match input.next_including_whitespace() {
        Ok(Token::Ident(name)) => name.to_ascii_lowercase(),
        Ok(Token::Delim('.') | Token::Colon)
        | Ok(Token::IDHash(_))
        | Ok(Token::SquareBracketBlock) => {
            input.reset(&start);
            String::new()
        }
        _ => return Err(Refused),
    };
    let mut compound = Compound {
        name,
        states: States::NONE,
        attributes: Vec::new(),
        present: Vec::new(),
        classes: Vec::new(),
        id: None,
        root: false,
    };
    loop {
        let state = input.state();
        match input.next_including_whitespace() {
            Ok(Token::SquareBracketBlock) => {
                let attribute = input
                    .parse_nested_block(|input| {
                        let name = input.expect_ident_cloned()?.to_ascii_lowercase();
                        if input.is_exhausted() {
                            return Ok((name, None));
                        }
                        input.expect_delim('=')?;
                        let value = match input.next()?.clone() {
                            Token::Ident(value) | Token::QuotedString(value) => value.to_string(),
                            Token::Number {
                                int_value: Some(value),
                                ..
                            } => value.to_string(),
                            _ => return Err(ParseError::<()>::custom(())),
                        };
                        input.expect_exhausted()?;
                        Ok((name, Some(value)))
                    })
                    .map_err(|_| Refused)?;
                match attribute {
                    (name, Some(value)) => compound.attributes.push((name, value)),
                    (name, None) => compound.present.push(name),
                }
            }
            Ok(Token::Delim('.')) => match input.next_including_whitespace() {
                Ok(Token::Ident(class)) => compound.classes.push(class.to_string()),
                _ => return Err(Refused),
            },
            Ok(Token::IDHash(id)) => {
                if compound.id.replace(id.to_string()).is_some() {
                    return Err(Refused);
                }
            }
            Ok(Token::Colon) => match input.next_including_whitespace() {
                Ok(Token::Ident(state_name)) => {
                    let lower = state_name.to_ascii_lowercase();
                    if lower == "root" {
                        compound.root = true;
                    } else {
                        let state = States::from_name(&lower).ok_or(Refused)?;
                        compound.states = compound.states.with(state);
                    }
                }
                _ => return Err(Refused),
            },
            Ok(Token::Delim('*' | '|')) | Ok(Token::Hash(_)) => {
                return Err(Refused);
            }
            _ => {
                input.reset(&state);
                return Ok(compound);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::Rgba;

    fn sheet(text: &str) -> Stylesheet {
        Stylesheet::parse(text, &Vocabulary::version(1))
    }

    fn hex(color: Option<Hsla>) -> String {
        let rgba = Rgba::from(color.expect("a color"));
        let byte = |value: f32| (value * 255.).round() as u8;
        format!(
            "#{:02x}{:02x}{:02x}",
            byte(rgba.r),
            byte(rgba.g),
            byte(rgba.b)
        )
    }

    const SELECTED: [(&str, &str); 1] = [("kind", "document")];

    fn tree_item(states: States) -> [Part<'static>; 4] {
        [
            Part::new("window"),
            Part::new("sidebar"),
            Part::new("tree"),
            Part::new("tree-item").states(states).attributes(&SELECTED),
        ]
    }

    #[test]
    fn selectors_match_by_name_descendant_child_state_and_attribute() {
        let stylesheet = sheet(
            r#"
            tree-item { color: #111111 }
            sidebar tree-item { color: #222222 }
            window > tree-item { color: #999999 }
            tree > tree-item:selected { color: #333333 }
            tree-item[kind="folder"] { color: #888888 }
            "#,
        );
        assert!(stylesheet.report().is_empty(), "{:?}", stylesheet.report());
        let none = Variables::new();
        assert_eq!(
            hex(stylesheet
                .style(&tree_item(States::NONE), false, &none)
                .color),
            "#222222"
        );
        assert_eq!(
            hex(stylesheet
                .style(
                    &tree_item(States::SELECTED.with(States::HOVER)),
                    false,
                    &none
                )
                .color),
            "#333333"
        );
        // A part that no rule names has no style.
        assert!(
            stylesheet
                .style(&[Part::new("window")], false, &none)
                .is_empty()
        );
    }

    #[test]
    fn specificity_then_order_decide() {
        let stylesheet = sheet(
            r#"
            tree-item:hover { color: #000001 }
            sidebar tree-item { color: #000002 }
            tree-item { color: #000003; padding: 4px }
            tree-item { color: #000004 }
            "#,
        );
        let none = Variables::new();
        // `:hover` (0, 1, 1) beats two names (0, 0, 2).
        let style = stylesheet.style(&tree_item(States::HOVER), false, &none);
        assert_eq!(hex(style.color), "#000001");
        assert_eq!(style.padding, [Some(Length::Px(4.)); 4]);
        // Two names beat one; among equals the later wins.
        assert_eq!(
            hex(stylesheet
                .style(&tree_item(States::NONE), false, &none)
                .color),
            "#000002"
        );
        let alone = sheet("tree-item { color: #000003 } tree-item { color: #000004 }");
        assert_eq!(
            hex(alone.style(&tree_item(States::NONE), false, &none).color),
            "#000004"
        );
    }

    #[test]
    fn media_selects_rules_by_appearance() {
        let stylesheet = sheet(
            r#"
            editor { color: #111111 }
            @media (prefers-color-scheme: dark) { editor { color: #eeeeee } }
            @media print { editor { color: #ff0000 } }
            "#,
        );
        let editor = [Part::new("window"), Part::new("editor")];
        let none = Variables::new();
        assert_eq!(
            hex(stylesheet.style(&editor, false, &none).color),
            "#111111"
        );
        assert_eq!(hex(stylesheet.style(&editor, true, &none).color), "#eeeeee");
        assert!(matches!(
            stylesheet.report().issues[..],
            [(_, Issue::AtRule(_))]
        ));
    }

    #[test]
    fn variables_inherit_and_settings_win() {
        let stylesheet = sheet(
            r#"
            window { --accent: #5e81ac; --line: var(--accent) }
            sidebar { --accent: #a3be8c }
            tree-item { color: var(--accent); border: 1px solid var(--line); background: var(--missing, #010203) }
            heading { color: var(--nothing) }
            tab { color: var(--loop) ; --loop: var(--loop) }
            "#,
        );
        assert!(stylesheet.report().is_empty(), "{:?}", stylesheet.report());
        let none = Variables::new();
        let style = stylesheet.style(&tree_item(States::NONE), false, &none);
        // The nearest ancestor's value.
        assert_eq!(hex(style.color), "#a3be8c");
        // `--line` was resolved where it is declared: the window's accent.
        assert_eq!(hex(style.border_color), "#5e81ac");
        assert_eq!(style.background, Some(Background::Color(rgb(1, 2, 3))));
        // A setting's value takes precedence.
        let settings =
            Variables::new().with_settings([("--accent".to_owned(), "#ff0000".to_owned())]);
        assert_eq!(
            hex(stylesheet
                .style(&tree_item(States::NONE), false, &settings)
                .color),
            "#ff0000"
        );
        // An undefined variable without a fallback, and a cycle, do nothing.
        let heading = [Part::new("content"), Part::new("heading")];
        assert!(stylesheet.style(&heading, false, &none).color.is_none());
        assert!(
            stylesheet
                .style(&[Part::new("tab")], false, &none)
                .color
                .is_none()
        );
    }

    /// Variables that refer to each other many times over cannot make
    /// substitution take unbounded time or memory.
    #[test]
    fn substitution_has_a_budget() {
        let mut variables = HashMap::new();
        for depth in 0..15 {
            let uses: Vec<String> = (depth + 1..=15)
                .map(|next| format!("var(--v{next})"))
                .collect();
            variables.insert(format!("--v{depth}"), uses.join(" "));
        }
        variables.insert("--v15".to_owned(), "x".repeat(4000));
        let started = std::time::Instant::now();
        assert_eq!(
            substitute("var(--v0)", &variables, &mut Budget::new()),
            None
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        // An ordinary chain resolves.
        let mut ordinary = HashMap::new();
        ordinary.insert("--a".to_owned(), "var(--b) var(--b)".to_owned());
        ordinary.insert("--b".to_owned(), "1px".to_owned());
        assert_eq!(
            substitute("var(--a)", &ordinary, &mut Budget::new()).as_deref(),
            Some("1px 1px")
        );
        // And in a stylesheet, the variable is invalid, so its fallback is
        // used, as in CSS.
        let mut css = String::from("window {");
        for (name, value) in &variables {
            css.push_str(&format!(" {name}: {value};"));
        }
        css.push_str(" } tab { color: var(--v0, red) }");
        let stylesheet = sheet(&css);
        let started = std::time::Instant::now();
        let style = stylesheet.style(
            &[Part::new("window"), Part::new("tab")],
            false,
            &Variables::new(),
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(hex(style.color), "#ff0000");
    }

    fn rgb(r: u8, g: u8, b: u8) -> Hsla {
        Hsla::from(Rgba {
            r: r as f32 / 255.,
            g: g as f32 / 255.,
            b: b as f32 / 255.,
            a: 1.,
        })
    }

    #[test]
    fn unsupported_and_unknown_parts_are_ignored_and_reported() {
        let stylesheet = sheet(
            r#"
            * { color: red }
            tab + tab { color: red }
            tab ~ tab { color: red }
            tab::before { color: red }
            tab:not(:hover) { color: red }
            .class { color: red }
            #id { color: red }
            tab[kind^="x"] { color: red }
            sidebar, :hover { color: red }
            toolbar { color: red }
            sidebar { float: left; transform: none; z-index: 2; color: #123456; font-size: 99px; display: none; color: bogus }
            sidebar { tab { color: red } }
            @import url("x.css");
            @font-face { font-family: X }
            "#,
        );
        let report = stylesheet.report();
        assert_eq!(report.unknown_names, BTreeSet::from(["toolbar".to_owned()]));
        let count = |predicate: fn(&Issue) -> bool| {
            report
                .issues
                .iter()
                .filter(|(_, issue)| predicate(issue))
                .count()
        };
        assert_eq!(
            count(|issue| matches!(issue, Issue::Selector(_))),
            9,
            "{report:?}"
        );
        assert_eq!(
            count(|issue| matches!(issue, Issue::Property(_))),
            3,
            "{report:?}"
        );
        assert_eq!(
            count(|issue| matches!(issue, Issue::AtRule(_))),
            2,
            "{report:?}"
        );
        assert!(
            count(|issue| matches!(issue, Issue::Value(_))) >= 1,
            "{report:?}"
        );
        // Only the supported declarations of the last rules remain.
        let none = Variables::new();
        let style = stylesheet.style(&[Part::new("window"), Part::new("sidebar")], false, &none);
        assert_eq!(hex(style.color), "#123456");
        // Taken as written, layout included.
        assert_eq!(style.font_size, Some(99.));
        assert_eq!(style.display, Some(Display::None));
        assert!(
            stylesheet
                .style(&[Part::new("tab")], false, &none)
                .is_empty()
        );
    }

    #[test]
    fn plugin_views_have_their_own_names_and_more_names_can_be_added() {
        let text = r#"
            plugin-view[id="org.example.kanban"] lane-title:hover { color: #010101 }
            plugin-view card[variant="badge"] { border-radius: 8px }
            lane-title { color: #020202 }
        "#;
        let stylesheet = sheet(text);
        // Outside a plugin view, a plugin's name is unknown.
        assert_eq!(
            stylesheet.report().unknown_names,
            BTreeSet::from(["lane-title".to_owned()])
        );
        let plugin = [("id", "org.example.kanban")];
        let badge = [("variant", "badge")];
        let none = Variables::new();
        let title = [
            Part::new("window"),
            Part::new("pane"),
            Part::new(PLUGIN_VIEW).attributes(&plugin),
            Part::new("lane-title").states(States::HOVER),
        ];
        assert_eq!(hex(stylesheet.style(&title, false, &none).color), "#010101");
        let other = [("id", "org.example.other")];
        let elsewhere = [
            Part::new(PLUGIN_VIEW).attributes(&other),
            Part::new("lane-title").states(States::HOVER),
        ];
        assert!(stylesheet.style(&elsewhere, false, &none).color.is_none());
        let card = [
            Part::new(PLUGIN_VIEW).attributes(&plugin),
            Part::new("card").attributes(&badge),
        ];
        assert_eq!(
            stylesheet.style(&card, false, &none).border_radius,
            Some([8.; 4])
        );
    }

    #[test]
    fn design_tokens_are_variables_that_rules_can_override() {
        let mut theme = Theme::default();
        theme.colors.primary = rgb(0x12, 0x34, 0x56);
        theme.colors.border = rgb(0x65, 0x43, 0x21);
        let variables = Variables::from_theme(&theme);
        let stylesheet = sheet(
            r#"
            tab { color: var(--primary-background); border: 1px solid var(--border); font-family: var(--font-family); border-radius: var(--radius) }
            sidebar { --border: #0a0b0c }
            "#,
        );
        assert!(stylesheet.report().is_empty(), "{:?}", stylesheet.report());
        let style = stylesheet.style(&[Part::new("window"), Part::new("tab")], false, &variables);
        assert_eq!(hex(style.color), "#123456");
        assert_eq!(hex(style.border_color), "#654321");
        assert_eq!(
            style.font_family,
            Some(vec![FontFamily::Named(theme.font_family.to_string())])
        );
        assert_eq!(style.border_radius, Some([f32::from(theme.radius); 4]));
        // A rule's custom property overrides a token below it.
        let inside = [Part::new("sidebar"), Part::new("tab")];
        assert_eq!(
            hex(stylesheet.style(&inside, false, &variables).border_color),
            "#0a0b0c"
        );
        // Every color token of the theme format has a variable.
        assert!(COLOR_TOKENS.len() > 100);
        assert!(variables.tokens.contains_key("--muted-foreground"));
        assert!(variables.tokens.contains_key("--base-red-light"));
    }

    #[test]
    fn plugin_stylesheets_style_only_their_own_views() {
        let text = r#"
            .card { color: #010101 }
            li > .title { color: #020202 }
            #entries [draggable] { color: #030303 }
            .card:first-child { padding: 1em }
            @media (min-width: 600px) { .side { display: flex } }
            @media (max-width: 599px) and (prefers-color-scheme: dark) { .side { display: none } }
        "#;
        let stylesheet =
            Stylesheet::parse_for_plugin(text, &Vocabulary::version(1), "org.example.kanban");
        assert!(
            stylesheet.report().issues.is_empty(),
            "{:?}",
            stylesheet.report()
        );
        let none = Variables::new();
        let own = [("id", "org.example.kanban")];
        let card_class = [("class", "card done")];
        let view = Part::new("plugin-view").attributes(&own);
        let card = [view, Part::new("div").attributes(&card_class)];
        assert_eq!(hex(stylesheet.style(&card, false, &none).color), "#010101");
        // Outside the plugin's views, and in another plugin's, nothing.
        assert!(stylesheet.style(&card[1..], false, &none).is_empty());
        let other = [("id", "org.example.other")];
        let foreign = [Part::new("plugin-view").attributes(&other), card[1]];
        assert!(stylesheet.style(&foreign, false, &none).is_empty());
        // Children, identifiers, attributes, and structural states.
        let title_class = [("class", "title")];
        let title = [
            view,
            Part::new("li"),
            Part::new("span").attributes(&title_class),
        ];
        assert_eq!(hex(stylesheet.style(&title, false, &none).color), "#020202");
        let entries = [("id", "entries")];
        let dragged = [("draggable", "true")];
        let item = [
            view,
            Part::new("ul").attributes(&entries),
            Part::new("li").attributes(&dragged),
        ];
        assert_eq!(hex(stylesheet.style(&item, false, &none).color), "#030303");
        let first = [
            view,
            Part::new("div")
                .attributes(&card_class)
                .states(States::FIRST_CHILD),
        ];
        assert_eq!(
            stylesheet.style(&first, false, &none).padding[0],
            Some(Length::Em(1.))
        );
        // Media queries on the view's width.
        let side_class = [("class", "side")];
        let side = [view, Part::new("aside").attributes(&side_class)];
        assert_eq!(
            stylesheet.style_at(&side, false, Some(800.), &none).display,
            Some(Display::Flex)
        );
        assert_eq!(
            stylesheet.style_at(&side, false, Some(400.), &none).display,
            None
        );
        assert_eq!(
            stylesheet.style_at(&side, true, Some(400.), &none).display,
            Some(Display::None)
        );
        // Themes take no relative lengths or width queries.
        let theme =
            sheet("sidebar { padding: 1em } @media (min-width: 600px) { sidebar { color: red } }");
        assert!(
            theme
                .style(&[Part::new("sidebar")], false, &none)
                .is_empty()
        );
        assert_eq!(theme.report().issues.len(), 2, "{:?}", theme.report());
    }

    #[test]
    fn later_origins_overlay_earlier_ones() {
        let plugin = sheet("tab { color: #000001; padding: 2px }");
        let theme = sheet("tab { color: #000002 }");
        let none = Variables::new();
        let chain = [Part::new("tab")];
        let mut style = plugin.style(&chain, false, &none);
        style.overlay(&theme.style(&chain, false, &none));
        assert_eq!(hex(style.color), "#000002");
        assert_eq!(style.padding, [Some(Length::Px(2.)); 4]);
    }

    #[test]
    fn document_parts_with_attributes() {
        let stylesheet = sheet(
            r#"
            content heading[level="2"] { font-size: 24px; font-weight: 700 }
            editor[mode=preview] content { line-height: 1.8 }
            task:checked { text-decoration: line-through }
            "#,
        );
        let level = [("level", "2")];
        let preview = [("mode", "preview")];
        let none = Variables::new();
        let heading = [
            Part::new("editor").attributes(&preview),
            Part::new("content"),
            Part::new("heading").attributes(&level),
        ];
        assert_eq!(
            stylesheet.style(&heading, false, &none).font_size,
            Some(24.)
        );
        assert_eq!(
            stylesheet.style(&heading[..2], false, &none).line_height,
            Some(LineHeight::Multiple(1.8))
        );
        let task = [
            Part::new("content"),
            Part::new("task").states(States::CHECKED),
        ];
        assert_eq!(
            stylesheet.style(&task, false, &none).text_decoration,
            Some(TextDecoration::LineThrough)
        );
    }

    #[test]
    fn selector_backtracking_is_polynomial() {
        // Adversarial 15-compound descendant chain that fails at the outermost
        // compound on a 40-deep matching chain: exponential without memoization.
        let stylesheet = Stylesheet::parse_for_plugin(
            "article div div div div div div div div div div div div div span { color: #ff0000 }",
            &Vocabulary::version(1),
            "org.example.dos",
        );
        let own = [("id", "org.example.dos")];
        let mut chain = vec![
            Part::new("window"),
            Part::new("plugin-view").attributes(&own),
        ];
        for _ in 0..40 {
            chain.push(Part::new("div"));
        }
        chain.push(Part::new("span"));
        let start = std::time::Instant::now();
        let style = stylesheet.style(&chain, false, &Variables::new());
        assert!(style.is_empty());
        assert!(
            start.elapsed() < std::time::Duration::from_millis(100),
            "selector matching took {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn part_style_overlay_preserves_font_size_em_and_list_style() {
        let mut base = PartStyle {
            font_size: Some(14.),
            list_style: Some(ListStyle::Disc),
            ..PartStyle::default()
        };
        let over = PartStyle {
            font_size_em: Some(1.5),
            list_style: Some(ListStyle::Decimal),
            ..PartStyle::default()
        };
        base.overlay(&over);
        assert_eq!(base.font_size, None);
        assert_eq!(base.font_size_em, Some(1.5));
        assert_eq!(base.list_style, Some(ListStyle::Decimal));
    }

    #[test]
    fn plugin_selector_attributes_excludes_synthetic_plugin_view_id() {
        let without_id = Stylesheet::parse_for_plugin(
            ".card { padding: 8px } button:hover { opacity: 0.8 }",
            &Vocabulary::version(1),
            "org.example.journal",
        );
        assert!(!without_id.selector_attributes().contains("id"));
        let with_id = Stylesheet::parse_for_plugin(
            "#composer { padding: 8px }",
            &Vocabulary::version(1),
            "org.example.journal",
        );
        assert!(with_id.selector_attributes().contains("id"));
    }

    #[test]
    fn plugin_root_and_inline_style_share_custom_properties() {
        let stylesheet = Stylesheet::parse_for_plugin(
            ":root { --accent: #ff0000 } .card { padding: 4px }",
            &Vocabulary::version(1),
            "org.example.theme",
        );
        let inline = InlineStyle::parse("color: var(--accent)");
        let own = [("id", "org.example.theme")];
        let cls = [("class", "card")];
        let chain = [
            Part::new("window"),
            Part::new("plugin-view").attributes(&own),
            Part::new("div").attributes(&cls),
        ];
        let style = stylesheet.style_at_with_inline(
            &chain,
            false,
            Some(800.),
            &Variables::new(),
            Some(&inline),
        );
        assert_eq!(hex(style.color), "#ff0000");
        assert_eq!(style.padding, [Some(Length::Px(4.)); 4]);
    }

    #[test]
    fn theme_stylesheet_plugin_view_id_does_not_pollute_selector_attributes() {
        let theme = Stylesheet::parse(
            r#"plugin-view[id="org.example.kanban"] .card { padding: 4px }"#,
            &Vocabulary::version(1),
        );
        assert!(!theme.selector_attributes().contains("id"));
    }
}
