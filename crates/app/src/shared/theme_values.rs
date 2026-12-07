//! The values of the theme stylesheet's properties (themes section 4.2):
//! each property is parsed into the longhands it sets, as CSS does. Values
//! are taken as written; a value that CSS would reject, or that is not
//! understood, leaves the declaration out.

use cssparser::{ParseError, Parser, Token};
use gpui_kit::{Hsla, Rgba};

/// A property the stylesheet supports: those GPUI can apply to a part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Property {
    Background,
    Color,
    FontFamily,
    FontSize,
    FontWeight,
    FontStyle,
    LineHeight,
    TextDecoration,
    TextAlign,
    WhiteSpace,
    TextOverflow,
    LineClamp,
    Border,
    BorderSide(Side),
    BorderWidth,
    BorderSideWidth(Side),
    BorderColor,
    BorderStyle,
    BorderRadius,
    BoxShadow,
    Padding,
    PaddingSide(Side),
    Margin,
    MarginSide(Side),
    Gap,
    RowGap,
    ColumnGap,
    Opacity,
    Display,
    Visibility,
    Overflow,
    OverflowX,
    OverflowY,
    Position,
    Inset,
    InsetSide(Side),
    Width,
    Height,
    MinWidth,
    MinHeight,
    MaxWidth,
    MaxHeight,
    AspectRatio,
    FlexDirection,
    FlexWrap,
    FlexGrow,
    FlexShrink,
    FlexBasis,
    Flex,
    AlignItems,
    AlignSelf,
    AlignContent,
    JustifyContent,
    Cursor,
    ListStyleType,
}

/// A side of a box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Top,
    Right,
    Bottom,
    Left,
}

impl Side {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "top" => Self::Top,
            "right" => Self::Right,
            "bottom" => Self::Bottom,
            "left" => Self::Left,
            _ => return None,
        })
    }

    /// The index of the side in top, right, bottom, left order.
    pub fn index(self) -> usize {
        match self {
            Self::Top => 0,
            Self::Right => 1,
            Self::Bottom => 2,
            Self::Left => 3,
        }
    }
}

impl Property {
    pub fn from_name(name: &str) -> Option<Self> {
        let sided = |prefix: &str, suffix: &str| {
            name.strip_prefix(prefix)
                .and_then(|rest| rest.strip_suffix(suffix))
                .and_then(Side::from_name)
        };
        if let Some(side) = sided("padding-", "") {
            return Some(Self::PaddingSide(side));
        }
        if let Some(side) = sided("margin-", "") {
            return Some(Self::MarginSide(side));
        }
        if let Some(side) = sided("border-", "-width") {
            return Some(Self::BorderSideWidth(side));
        }
        if let Some(side) = sided("border-", "") {
            return Some(Self::BorderSide(side));
        }
        if let Some(side) = Side::from_name(name) {
            return Some(Self::InsetSide(side));
        }
        Some(match name {
            "background" | "background-color" => Self::Background,
            "color" => Self::Color,
            "font-family" => Self::FontFamily,
            "font-size" => Self::FontSize,
            "font-weight" => Self::FontWeight,
            "font-style" => Self::FontStyle,
            "line-height" => Self::LineHeight,
            "text-decoration" | "text-decoration-line" => Self::TextDecoration,
            "text-align" => Self::TextAlign,
            "white-space" => Self::WhiteSpace,
            "text-overflow" => Self::TextOverflow,
            "line-clamp" | "-webkit-line-clamp" => Self::LineClamp,
            "border" => Self::Border,
            "border-width" => Self::BorderWidth,
            "border-color" => Self::BorderColor,
            "border-style" => Self::BorderStyle,
            "border-radius" => Self::BorderRadius,
            "box-shadow" => Self::BoxShadow,
            "padding" => Self::Padding,
            "margin" => Self::Margin,
            "gap" => Self::Gap,
            "row-gap" => Self::RowGap,
            "column-gap" => Self::ColumnGap,
            "opacity" => Self::Opacity,
            "display" => Self::Display,
            "visibility" => Self::Visibility,
            "overflow" => Self::Overflow,
            "overflow-x" => Self::OverflowX,
            "overflow-y" => Self::OverflowY,
            "position" => Self::Position,
            "inset" => Self::Inset,
            "width" => Self::Width,
            "height" => Self::Height,
            "min-width" => Self::MinWidth,
            "min-height" => Self::MinHeight,
            "max-width" => Self::MaxWidth,
            "max-height" => Self::MaxHeight,
            "aspect-ratio" => Self::AspectRatio,
            "flex-direction" => Self::FlexDirection,
            "flex-wrap" => Self::FlexWrap,
            "flex-grow" => Self::FlexGrow,
            "flex-shrink" => Self::FlexShrink,
            "flex-basis" => Self::FlexBasis,
            "flex" => Self::Flex,
            "align-items" => Self::AlignItems,
            "align-self" => Self::AlignSelf,
            "align-content" => Self::AlignContent,
            "justify-content" => Self::JustifyContent,
            "cursor" => Self::Cursor,
            "list-style-type" | "list-style" => Self::ListStyleType,
            _ => return None,
        })
    }
}

/// Pixels per `rem`.
const REM: f32 = 16.;

/// A length: pixels, a percentage of the parent's size, or automatic.
/// `rem` is taken as 16 pixels. Plugin views also take lengths relative to
/// the font size and to the view (plugins, section 5.6), which they resolve
/// where they draw.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Length {
    Px(f32),
    /// A fraction of the parent's size, from a percentage.
    Fraction(f32),
    Auto,
    /// Times the element's font size.
    Em(f32),
    /// Hundredths of the view's width.
    ViewWidth(f32),
    /// Hundredths of the view's height.
    ViewHeight(f32),
}

impl Length {
    /// Whether the length is relative to the font size or the view, which
    /// only plugin views resolve.
    pub fn is_relative(self) -> bool {
        matches!(self, Self::Em(_) | Self::ViewWidth(_) | Self::ViewHeight(_))
    }

    /// The length in pixels where the font size is `em` and the view is
    /// `view` large; percentages and `auto` stay as they are.
    pub fn resolve(self, em: f32, view: (f32, f32)) -> Self {
        match self {
            Self::Em(value) => Self::Px(value * em),
            Self::ViewWidth(value) => Self::Px(value / 100. * view.0),
            Self::ViewHeight(value) => Self::Px(value / 100. * view.1),
            other => other,
        }
    }
}

/// The marker of list items.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListStyle {
    None,
    Disc,
    Decimal,
}

/// How a background image fills its area (themes section 7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFit {
    Cover,
    Contain,
    Repeat,
}

/// A background.
#[derive(Clone, Debug, PartialEq)]
pub enum Background {
    Color(Hsla),
    /// A linear gradient of two stops: its angle in degrees, clockwise from
    /// the top, and each stop's color and position from 0 to 1.
    Gradient {
        angle: f32,
        from: (Hsla, f32),
        to: (Hsla, f32),
    },
    /// An image of the package, by its path, such as `images/back.webp`.
    Image {
        path: String,
        fit: ImageFit,
    },
}

/// A font family.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FontFamily {
    /// A family by name: installed, or a font of the theme.
    Named(String),
    SansSerif,
    Serif,
    Monospace,
    SystemUi,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextDecoration {
    None,
    Underline,
    LineThrough,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BorderStyle {
    Solid,
    Dashed,
}

/// A line height: a multiple of the font size, or a length.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineHeight {
    Multiple(f32),
    Px(f32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Display {
    Block,
    Flex,
    Grid,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overflow {
    Visible,
    Hidden,
    Clip,
    Scroll,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Position {
    Relative,
    Absolute,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlexDirection {
    Row,
    Column,
    RowReverse,
    ColumnReverse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlexWrap {
    NoWrap,
    Wrap,
    WrapReverse,
}

/// The alignment keywords of `align-*` and `justify-content`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Start,
    End,
    FlexStart,
    FlexEnd,
    Center,
    Baseline,
    Stretch,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cursor {
    Default,
    Pointer,
    Text,
    Crosshair,
    Grab,
    Grabbing,
    NotAllowed,
    ColumnResize,
    RowResize,
    HorizontalResize,
    VerticalResize,
    ContextMenu,
    Copy,
    Alias,
}

/// A shadow. Without a color, the text color is used.
#[derive(Clone, Debug, PartialEq)]
pub struct Shadow {
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Option<Hsla>,
    pub inset: bool,
}

/// One value a declaration sets. Box values of four sides are in top,
/// right, bottom, left order; radii in top left, top right, bottom right,
/// bottom left order.
#[derive(Clone, Debug, PartialEq)]
pub enum Longhand {
    Background(Background),
    Color(Hsla),
    FontFamily(Vec<FontFamily>),
    FontSize(f32),
    /// A font size relative to the parent's, from `em`, in plugin views.
    FontSizeEm(f32),
    FontWeight(f32),
    Italic(bool),
    LineHeight(LineHeight),
    TextDecoration(TextDecoration),
    TextAlign(TextAlign),
    /// Whether text wraps.
    Wrap(bool),
    /// Whether text that does not fit ends with an ellipsis.
    Ellipsis(bool),
    /// The most lines of text, or `None` for any.
    LineClamp(Option<usize>),
    BorderWidth(Side, f32),
    BorderColor(Hsla),
    BorderStyle(BorderStyle),
    BorderRadius([f32; 4]),
    BoxShadow(Vec<Shadow>),
    Padding(Side, Length),
    Margin(Side, Length),
    /// Between columns (horizontal) and between rows (vertical).
    ColumnGap(Length),
    RowGap(Length),
    Opacity(f32),
    Display(Display),
    Visible(bool),
    OverflowX(Overflow),
    OverflowY(Overflow),
    Position(Position),
    Inset(Side, Length),
    Width(Length),
    Height(Length),
    MinWidth(Length),
    MinHeight(Length),
    MaxWidth(Length),
    MaxHeight(Length),
    AspectRatio(Option<f32>),
    FlexDirection(FlexDirection),
    FlexWrap(FlexWrap),
    FlexGrow(f32),
    FlexShrink(f32),
    FlexBasis(Length),
    AlignItems(Align),
    AlignSelf(Align),
    AlignContent(Align),
    JustifyContent(Align),
    Cursor(Cursor),
    ListStyle(ListStyle),
}

impl Longhand {
    /// Whether the longhand uses lengths relative to the font size or the
    /// view, which only plugin views resolve.
    pub fn is_relative(&self) -> bool {
        match self {
            Self::FontSizeEm(_) => true,
            Self::Padding(_, length)
            | Self::Margin(_, length)
            | Self::ColumnGap(length)
            | Self::RowGap(length)
            | Self::Inset(_, length)
            | Self::Width(length)
            | Self::Height(length)
            | Self::MinWidth(length)
            | Self::MinHeight(length)
            | Self::MaxWidth(length)
            | Self::MaxHeight(length)
            | Self::FlexBasis(length) => length.is_relative(),
            _ => false,
        }
    }
}

/// A parsed value: the longhands it sets.
#[derive(Debug, PartialEq)]
pub struct Parsed {
    pub longhands: Vec<Longhand>,
}

type Fail = ();

/// A value that is not understood.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Invalid;

/// Parses the value of `property` from `text`, which is complete: anything
/// left over fails it. `!important` is accepted and has no effect.
pub fn parse_value(property: Property, text: &str) -> Result<Parsed, Invalid> {
    let mut parser = Parser::new(text);
    let longhands = parse_longhands(property, &mut parser).map_err(|()| Invalid)?;
    let _ = parser.try_parse(cssparser::parse_important);
    if !parser.is_exhausted() {
        return Err(Invalid);
    }
    Ok(Parsed { longhands })
}

const SIDES: [Side; 4] = [Side::Top, Side::Right, Side::Bottom, Side::Left];

fn keyword<T: Copy>(input: &mut Parser, table: &[(&str, T)]) -> Result<T, Fail> {
    let name = input
        .expect_ident_cloned()
        .map_err(drop)?
        .to_ascii_lowercase();
    table
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, value)| *value)
        .ok_or(())
}

fn number(input: &mut Parser) -> Result<f32, Fail> {
    match input.next().map_err(drop)?.clone() {
        Token::Number { value, .. } => Ok(value),
        _ => Err(()),
    }
}

fn non_negative(input: &mut Parser) -> Result<f32, Fail> {
    number(input).and_then(|value| if value >= 0. { Ok(value) } else { Err(()) })
}

const ALIGN: &[(&str, Align)] = &[
    ("start", Align::Start),
    ("end", Align::End),
    ("flex-start", Align::FlexStart),
    ("flex-end", Align::FlexEnd),
    ("center", Align::Center),
    ("baseline", Align::Baseline),
    ("stretch", Align::Stretch),
    ("space-between", Align::SpaceBetween),
    ("space-around", Align::SpaceAround),
    ("space-evenly", Align::SpaceEvenly),
];

const OVERFLOW: &[(&str, Overflow)] = &[
    ("visible", Overflow::Visible),
    ("hidden", Overflow::Hidden),
    ("clip", Overflow::Clip),
    ("scroll", Overflow::Scroll),
    ("auto", Overflow::Scroll),
];

fn parse_longhands(property: Property, input: &mut Parser) -> Result<Vec<Longhand>, Fail> {
    let all = |make: &dyn Fn(Side) -> Longhand| SIDES.iter().map(|side| make(*side)).collect();
    Ok(match property {
        Property::Background => vec![Longhand::Background(background(input)?)],
        Property::Color => vec![Longhand::Color(color(input)?)],
        Property::FontFamily => vec![Longhand::FontFamily(font_family(input)?)],
        Property::FontSize => match length(input)? {
            Length::Em(em) if em >= 0. => vec![Longhand::FontSizeEm(em)],
            Length::Px(size) if size >= 0. => vec![Longhand::FontSize(size)],
            _ => return Err(()),
        },
        Property::FontWeight => {
            let weight = match input.next().map_err(drop)?.clone() {
                Token::Number { value, .. } if (1. ..=1000.).contains(&value) => value,
                Token::Ident(name) if name.eq_ignore_ascii_case("normal") => 400.,
                Token::Ident(name) if name.eq_ignore_ascii_case("bold") => 700.,
                _ => return Err(()),
            };
            vec![Longhand::FontWeight(weight)]
        }
        Property::FontStyle => vec![Longhand::Italic(keyword(
            input,
            &[("normal", false), ("italic", true), ("oblique", true)],
        )?)],
        Property::LineHeight => {
            let value = match input.next().map_err(drop)?.clone() {
                Token::Number { value, .. } if value >= 0. => LineHeight::Multiple(value),
                Token::Percentage { unit_value, .. } if unit_value >= 0. => {
                    LineHeight::Multiple(unit_value)
                }
                Token::Dimension { value, unit, .. } if value >= 0. => {
                    match &*unit.to_ascii_lowercase() {
                        "px" => LineHeight::Px(value),
                        "rem" => LineHeight::Px(value * REM),
                        _ => return Err(()),
                    }
                }
                Token::Ident(name) if name.eq_ignore_ascii_case("normal") => {
                    LineHeight::Multiple(1.4)
                }
                _ => return Err(()),
            };
            vec![Longhand::LineHeight(value)]
        }
        Property::TextDecoration => vec![Longhand::TextDecoration(keyword(
            input,
            &[
                ("none", TextDecoration::None),
                ("underline", TextDecoration::Underline),
                ("line-through", TextDecoration::LineThrough),
            ],
        )?)],
        Property::TextAlign => vec![Longhand::TextAlign(keyword(
            input,
            &[
                ("left", TextAlign::Left),
                ("start", TextAlign::Left),
                ("center", TextAlign::Center),
                ("right", TextAlign::Right),
                ("end", TextAlign::Right),
            ],
        )?)],
        Property::WhiteSpace => vec![Longhand::Wrap(keyword(
            input,
            &[("normal", true), ("nowrap", false), ("pre-wrap", true)],
        )?)],
        Property::TextOverflow => vec![Longhand::Ellipsis(keyword(
            input,
            &[("ellipsis", true), ("clip", false)],
        )?)],
        Property::LineClamp => {
            let lines = match input.next().map_err(drop)?.clone() {
                Token::Number {
                    int_value: Some(lines),
                    ..
                } if lines >= 1 => Some(lines as usize),
                Token::Ident(name) if name.eq_ignore_ascii_case("none") => None,
                _ => return Err(()),
            };
            vec![Longhand::LineClamp(lines)]
        }
        Property::Border => border(input, None)?,
        Property::BorderSide(side) => border(input, Some(side))?,
        Property::BorderWidth => {
            let widths = sides(input, &|input| {
                absolute(input).and_then(|width| if width >= 0. { Ok(width) } else { Err(()) })
            })?;
            SIDES
                .iter()
                .zip(widths)
                .map(|(side, width)| Longhand::BorderWidth(*side, width))
                .collect()
        }
        Property::BorderSideWidth(side) => {
            let width = absolute(input)?;
            if width < 0. {
                return Err(());
            }
            vec![Longhand::BorderWidth(side, width)]
        }
        Property::BorderColor => vec![Longhand::BorderColor(color(input)?)],
        Property::BorderStyle => {
            let name = input.expect_ident_cloned().map_err(drop)?;
            match &*name.to_ascii_lowercase() {
                "solid" => vec![Longhand::BorderStyle(BorderStyle::Solid)],
                "dashed" => vec![Longhand::BorderStyle(BorderStyle::Dashed)],
                "none" => all(&|side| Longhand::BorderWidth(side, 0.)),
                _ => return Err(()),
            }
        }
        Property::BorderRadius => {
            let [a, b, c, d] = sides(input, &|input| {
                absolute(input).and_then(|radius| if radius >= 0. { Ok(radius) } else { Err(()) })
            })?;
            vec![Longhand::BorderRadius([a, b, c, d])]
        }
        Property::BoxShadow => vec![Longhand::BoxShadow(shadows(input)?)],
        Property::Padding => {
            let values = sides(input, &definite_non_negative)?;
            SIDES
                .iter()
                .zip(values)
                .map(|(side, value)| Longhand::Padding(*side, value))
                .collect()
        }
        Property::PaddingSide(side) => vec![Longhand::Padding(side, definite_non_negative(input)?)],
        Property::Margin => {
            let values = sides(input, &length)?;
            SIDES
                .iter()
                .zip(values)
                .map(|(side, value)| Longhand::Margin(*side, value))
                .collect()
        }
        Property::MarginSide(side) => vec![Longhand::Margin(side, length(input)?)],
        Property::Gap => {
            let row = definite_non_negative(input)?;
            let column = input.try_parse(definite_non_negative).unwrap_or(row);
            vec![Longhand::RowGap(row), Longhand::ColumnGap(column)]
        }
        Property::RowGap => vec![Longhand::RowGap(definite_non_negative(input)?)],
        Property::ColumnGap => vec![Longhand::ColumnGap(definite_non_negative(input)?)],
        Property::Opacity => {
            // As CSS does, values outside 0 to 1 are taken as the nearest.
            let value = match input.next().map_err(drop)?.clone() {
                Token::Number { value, .. } => value,
                Token::Percentage { unit_value, .. } => unit_value,
                _ => return Err(()),
            };
            vec![Longhand::Opacity(value.clamp(0., 1.))]
        }
        Property::Display => vec![Longhand::Display(keyword(
            input,
            &[
                ("block", Display::Block),
                ("flex", Display::Flex),
                ("grid", Display::Grid),
                ("none", Display::None),
            ],
        )?)],
        Property::Visibility => vec![Longhand::Visible(keyword(
            input,
            &[("visible", true), ("hidden", false), ("collapse", false)],
        )?)],
        Property::Overflow => {
            let x = keyword(input, OVERFLOW)?;
            let y = input
                .try_parse(|input| keyword(input, OVERFLOW))
                .unwrap_or(x);
            vec![Longhand::OverflowX(x), Longhand::OverflowY(y)]
        }
        Property::OverflowX => vec![Longhand::OverflowX(keyword(input, OVERFLOW)?)],
        Property::OverflowY => vec![Longhand::OverflowY(keyword(input, OVERFLOW)?)],
        Property::Position => vec![Longhand::Position(keyword(
            input,
            &[
                ("relative", Position::Relative),
                ("absolute", Position::Absolute),
            ],
        )?)],
        Property::Inset => {
            let values = sides(input, &length)?;
            SIDES
                .iter()
                .zip(values)
                .map(|(side, value)| Longhand::Inset(*side, value))
                .collect()
        }
        Property::InsetSide(side) => vec![Longhand::Inset(side, length(input)?)],
        Property::Width => vec![Longhand::Width(size(input)?)],
        Property::Height => vec![Longhand::Height(size(input)?)],
        Property::MinWidth => vec![Longhand::MinWidth(size(input)?)],
        Property::MinHeight => vec![Longhand::MinHeight(size(input)?)],
        Property::MaxWidth => vec![Longhand::MaxWidth(max_size(input)?)],
        Property::MaxHeight => vec![Longhand::MaxHeight(max_size(input)?)],
        Property::AspectRatio => {
            if input
                .try_parse(|input| input.expect_ident_matching("auto"))
                .is_ok()
            {
                vec![Longhand::AspectRatio(None)]
            } else {
                let width = non_negative(input)?;
                let height = input
                    .try_parse(|input| {
                        input.expect_delim('/').map_err(drop)?;
                        non_negative(input)
                    })
                    .unwrap_or(1.);
                if width <= 0. || height <= 0. {
                    return Err(());
                }
                vec![Longhand::AspectRatio(Some(width / height))]
            }
        }
        Property::FlexDirection => vec![Longhand::FlexDirection(keyword(
            input,
            &[
                ("row", FlexDirection::Row),
                ("column", FlexDirection::Column),
                ("row-reverse", FlexDirection::RowReverse),
                ("column-reverse", FlexDirection::ColumnReverse),
            ],
        )?)],
        Property::FlexWrap => vec![Longhand::FlexWrap(keyword(
            input,
            &[
                ("nowrap", FlexWrap::NoWrap),
                ("wrap", FlexWrap::Wrap),
                ("wrap-reverse", FlexWrap::WrapReverse),
            ],
        )?)],
        Property::FlexGrow => vec![Longhand::FlexGrow(non_negative(input)?)],
        Property::FlexShrink => vec![Longhand::FlexShrink(non_negative(input)?)],
        Property::FlexBasis => vec![Longhand::FlexBasis(size(input)?)],
        Property::Flex => flex(input)?,
        Property::AlignItems => vec![Longhand::AlignItems(keyword(input, ALIGN)?)],
        Property::AlignSelf => vec![Longhand::AlignSelf(keyword(input, ALIGN)?)],
        Property::AlignContent => vec![Longhand::AlignContent(keyword(input, ALIGN)?)],
        Property::JustifyContent => vec![Longhand::JustifyContent(keyword(input, ALIGN)?)],
        Property::Cursor => vec![Longhand::Cursor(keyword(
            input,
            &[
                ("auto", Cursor::Default),
                ("default", Cursor::Default),
                ("pointer", Cursor::Pointer),
                ("text", Cursor::Text),
                ("crosshair", Cursor::Crosshair),
                ("grab", Cursor::Grab),
                ("grabbing", Cursor::Grabbing),
                ("not-allowed", Cursor::NotAllowed),
                ("col-resize", Cursor::ColumnResize),
                ("row-resize", Cursor::RowResize),
                ("ew-resize", Cursor::HorizontalResize),
                ("ns-resize", Cursor::VerticalResize),
                ("context-menu", Cursor::ContextMenu),
                ("copy", Cursor::Copy),
                ("alias", Cursor::Alias),
            ],
        )?)],
        Property::ListStyleType => vec![Longhand::ListStyle(keyword(
            input,
            &[
                ("none", ListStyle::None),
                ("disc", ListStyle::Disc),
                ("decimal", ListStyle::Decimal),
            ],
        )?)],
    })
}

/// An absolute length in pixels: `px`, `rem`, or a unitless zero.
fn absolute(input: &mut Parser) -> Result<f32, Fail> {
    match input.next().map_err(drop)?.clone() {
        Token::Dimension { value, unit, .. } => match &*unit.to_ascii_lowercase() {
            "px" => Ok(value),
            "rem" => Ok(value * REM),
            _ => Err(()),
        },
        Token::Number { value: 0., .. } => Ok(0.),
        _ => Err(()),
    }
}

/// A length: absolute, a percentage, `auto`, or relative to the font size
/// or the view.
fn length(input: &mut Parser) -> Result<Length, Fail> {
    if let Ok(pixels) = input.try_parse(absolute) {
        return Ok(Length::Px(pixels));
    }
    match input.next().map_err(drop)?.clone() {
        Token::Percentage { unit_value, .. } => Ok(Length::Fraction(unit_value)),
        Token::Ident(name) if name.eq_ignore_ascii_case("auto") => Ok(Length::Auto),
        Token::Dimension { value, unit, .. } => match &*unit.to_ascii_lowercase() {
            "em" => Ok(Length::Em(value)),
            "vw" => Ok(Length::ViewWidth(value)),
            "vh" => Ok(Length::ViewHeight(value)),
            _ => Err(()),
        },
        _ => Err(()),
    }
}

/// A length that cannot be negative or automatic, as of padding and gaps.
fn definite_non_negative(input: &mut Parser) -> Result<Length, Fail> {
    match length(input)? {
        Length::Px(value)
        | Length::Fraction(value)
        | Length::Em(value)
        | Length::ViewWidth(value)
        | Length::ViewHeight(value)
            if value < 0. =>
        {
            Err(())
        }
        Length::Auto => Err(()),
        length => Ok(length),
    }
}

/// A size: a length that cannot be negative.
fn size(input: &mut Parser) -> Result<Length, Fail> {
    match length(input)? {
        Length::Px(value)
        | Length::Fraction(value)
        | Length::Em(value)
        | Length::ViewWidth(value)
        | Length::ViewHeight(value)
            if value < 0. =>
        {
            Err(())
        }
        length => Ok(length),
    }
}

/// A maximum size, which may also be `none`.
fn max_size(input: &mut Parser) -> Result<Length, Fail> {
    if input
        .try_parse(|input| input.expect_ident_matching("none"))
        .is_ok()
    {
        return Ok(Length::Auto);
    }
    size(input)
}

/// One to four values, expanded to four as for `padding`.
fn sides<T: Copy>(
    input: &mut Parser,
    one: &dyn Fn(&mut Parser) -> Result<T, Fail>,
) -> Result<[T; 4], Fail> {
    let mut values = Vec::new();
    while values.len() < 4 {
        match input.try_parse(|input| one(input)) {
            Ok(value) => values.push(value),
            Err(()) => break,
        }
    }
    Ok(match values[..] {
        [all] => [all; 4],
        [vertical, horizontal] => [vertical, horizontal, vertical, horizontal],
        [top, horizontal, bottom] => [top, horizontal, bottom, horizontal],
        [top, right, bottom, left] => [top, right, bottom, left],
        _ => return Err(()),
    })
}

/// `flex`: `none`, `auto`, or a grow factor, a shrink factor, and a basis.
fn flex(input: &mut Parser) -> Result<Vec<Longhand>, Fail> {
    let keyword = input.try_parse(|input| {
        let name = input
            .expect_ident_cloned()
            .map_err(drop)?
            .to_ascii_lowercase();
        match name.as_str() {
            "none" => Ok((0., 0., Length::Auto)),
            "auto" => Ok((1., 1., Length::Auto)),
            _ => Err(()),
        }
    });
    let (grow, shrink, basis) = match keyword {
        Ok(values) => values,
        Err(()) => {
            let grow = input.try_parse(non_negative).ok();
            let shrink = grow.and_then(|_| input.try_parse(non_negative).ok());
            let basis = input.try_parse(size).ok();
            match (grow, shrink, basis) {
                (None, _, None) => return Err(()),
                (grow, shrink, basis) => (
                    grow.unwrap_or(1.),
                    shrink.unwrap_or(1.),
                    basis.unwrap_or(Length::Fraction(0.)),
                ),
            }
        }
    };
    Ok(vec![
        Longhand::FlexGrow(grow),
        Longhand::FlexShrink(shrink),
        Longhand::FlexBasis(basis),
    ])
}

/// `border` or `border-{side}`: a width, a style, and a color in any order.
fn border(input: &mut Parser, side: Option<Side>) -> Result<Vec<Longhand>, Fail> {
    let mut width = None;
    let mut style = None;
    let mut color_value = None;
    while !input.is_exhausted() {
        if width.is_none()
            && let Ok(value) = input.try_parse(absolute)
        {
            if value < 0. {
                return Err(());
            }
            width = Some(value);
            continue;
        }
        if style.is_none()
            && let Ok(value) = input.try_parse(|input| {
                keyword(
                    input,
                    &[
                        ("solid", Some(BorderStyle::Solid)),
                        ("dashed", Some(BorderStyle::Dashed)),
                        ("none", None),
                    ],
                )
            })
        {
            style = Some(value);
            continue;
        }
        if color_value.is_none()
            && let Ok(value) = input.try_parse(color)
        {
            color_value = Some(value);
            continue;
        }
        if input.try_parse(cssparser::parse_important).is_ok() {
            break;
        }
        return Err(());
    }
    if width.is_none() && style.is_none() && color_value.is_none() {
        return Err(());
    }
    let width = match style {
        Some(None) => 0.,
        _ => width.unwrap_or(1.),
    };
    let sides: Vec<Side> = match side {
        Some(side) => vec![side],
        None => SIDES.to_vec(),
    };
    let mut longhands: Vec<Longhand> = sides
        .into_iter()
        .map(|side| Longhand::BorderWidth(side, width))
        .collect();
    if let Some(Some(style)) = style {
        longhands.push(Longhand::BorderStyle(style));
    }
    if let Some(color) = color_value {
        longhands.push(Longhand::BorderColor(color));
    }
    Ok(longhands)
}

fn shadows(input: &mut Parser) -> Result<Vec<Shadow>, Fail> {
    if input
        .try_parse(|input| input.expect_ident_matching("none"))
        .is_ok()
    {
        return Ok(Vec::new());
    }
    let mut shadows = Vec::new();
    loop {
        shadows.push(shadow(input)?);
        if input.try_parse(|input| input.expect_comma()).is_err() {
            break;
        }
    }
    Ok(shadows)
}

fn shadow(input: &mut Parser) -> Result<Shadow, Fail> {
    let mut inset = false;
    let mut lengths = Vec::new();
    let mut shadow_color = None;
    loop {
        if !inset
            && input
                .try_parse(|input| input.expect_ident_matching("inset"))
                .is_ok()
        {
            inset = true;
            continue;
        }
        if lengths.len() < 4
            && let Ok(value) = input.try_parse(absolute)
        {
            lengths.push(value);
            continue;
        }
        if shadow_color.is_none()
            && let Ok(value) = input.try_parse(color)
        {
            shadow_color = Some(value);
            continue;
        }
        break;
    }
    let (x, y, blur, spread) = match lengths[..] {
        [x, y] => (x, y, 0., 0.),
        [x, y, blur] => (x, y, blur, 0.),
        [x, y, blur, spread] => (x, y, blur, spread),
        _ => return Err(()),
    };
    if blur < 0. {
        return Err(());
    }
    Ok(Shadow {
        x,
        y,
        blur,
        spread,
        color: shadow_color,
        inset,
    })
}

fn font_family(input: &mut Parser) -> Result<Vec<FontFamily>, Fail> {
    let mut families = Vec::new();
    loop {
        let family = match input.next().map_err(drop)?.clone() {
            Token::QuotedString(name) => FontFamily::Named(name.to_string()),
            Token::Ident(first) => {
                let mut words = vec![first.to_string()];
                while let Ok(word) = input.try_parse(|input| input.expect_ident_cloned()) {
                    words.push(word.to_string());
                }
                if words.len() == 1 {
                    match &*words[0].to_ascii_lowercase() {
                        "sans-serif" => FontFamily::SansSerif,
                        "serif" => FontFamily::Serif,
                        "monospace" => FontFamily::Monospace,
                        "system-ui" => FontFamily::SystemUi,
                        _ => FontFamily::Named(words.remove(0)),
                    }
                } else {
                    FontFamily::Named(words.join(" "))
                }
            }
            _ => return Err(()),
        };
        if let FontFamily::Named(name) = &family
            && name.is_empty()
        {
            return Err(());
        }
        families.push(family);
        if input.try_parse(|input| input.expect_comma()).is_err() {
            break;
        }
    }
    Ok(families)
}

fn background(input: &mut Parser) -> Result<Background, Fail> {
    if let Ok(gradient) = input.try_parse(linear_gradient) {
        return Ok(gradient);
    }
    if let Ok(image) = input.try_parse(image) {
        return Ok(image);
    }
    if input
        .try_parse(|input| input.expect_ident_matching("none"))
        .is_ok()
    {
        return Ok(Background::Color(gpui_kit::transparent_black()));
    }
    color(input).map(Background::Color)
}

fn image(input: &mut Parser) -> Result<Background, Fail> {
    let path = input.expect_url_or_string().map_err(drop)?.to_string();
    // Only files of the package's images directory (themes section 7).
    let name = path.strip_prefix("images/").ok_or(())?;
    let plain = !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' '));
    if !plain {
        return Err(());
    }
    let fit = match input.try_parse(|input| input.expect_ident_cloned()) {
        Ok(name) => match &*name.to_ascii_lowercase() {
            "cover" => ImageFit::Cover,
            "contain" => ImageFit::Contain,
            "repeat" => ImageFit::Repeat,
            _ => return Err(()),
        },
        Err(_) => ImageFit::Cover,
    };
    Ok(Background::Image { path, fit })
}

fn linear_gradient(input: &mut Parser) -> Result<Background, Fail> {
    input
        .expect_function_matching("linear-gradient")
        .map_err(drop)?;
    input
        .parse_nested_block(|input| {
            let angle = input
                .try_parse(|input| {
                    let angle = gradient_angle(input)?;
                    input.expect_comma().map_err(drop)?;
                    Ok::<_, Fail>(angle)
                })
                .unwrap_or(180.);
            let stop = |input: &mut Parser, default: f32| -> Result<(Hsla, f32), Fail> {
                let stop_color = color(input)?;
                let position = input
                    .try_parse(|input| match input.next().map_err(drop)?.clone() {
                        Token::Percentage { unit_value, .. } => Ok(unit_value.clamp(0., 1.)),
                        _ => Err(()),
                    })
                    .unwrap_or(default);
                Ok((stop_color, position))
            };
            let custom = |_| ParseError::<()>::custom(());
            let from = stop(input, 0.).map_err(custom)?;
            input.expect_comma()?;
            let to = stop(input, 1.).map_err(custom)?;
            input.expect_exhausted()?;
            Ok::<_, ParseError<()>>(Background::Gradient { angle, from, to })
        })
        .map_err(drop)
}

fn gradient_angle(input: &mut Parser) -> Result<f32, Fail> {
    match input.next().map_err(drop)?.clone() {
        Token::Dimension { value, unit, .. } => match &*unit.to_ascii_lowercase() {
            "deg" => Ok(value.rem_euclid(360.)),
            "turn" => Ok((value * 360.).rem_euclid(360.)),
            "rad" => Ok(value.to_degrees().rem_euclid(360.)),
            "grad" => Ok((value * 0.9).rem_euclid(360.)),
            _ => Err(()),
        },
        Token::Number { value: 0., .. } => Ok(0.),
        Token::Ident(word) if word.eq_ignore_ascii_case("to") => {
            let first = input
                .expect_ident_cloned()
                .map_err(drop)?
                .to_ascii_lowercase();
            let second = input
                .try_parse(|input| input.expect_ident_cloned())
                .ok()
                .map(|word| word.to_ascii_lowercase());
            let mut sides = [first.as_str(), second.as_deref().unwrap_or("")];
            sides.sort_unstable();
            Ok(match sides {
                ["", "top"] => 0.,
                ["", "right"] => 90.,
                ["", "bottom"] => 180.,
                ["", "left"] => 270.,
                ["right", "top"] => 45.,
                ["bottom", "right"] => 135.,
                ["bottom", "left"] => 225.,
                ["left", "top"] => 315.,
                _ => return Err(()),
            })
        }
        _ => Err(()),
    }
}

/// A color in CSS text, if it is one.
pub fn parse_color(text: &str) -> Option<Hsla> {
    match parse_value(Property::Color, text)
        .ok()?
        .longhands
        .as_slice()
    {
        [Longhand::Color(color)] => Some(*color),
        _ => None,
    }
}

/// A color as CSS hexadecimal, `#rrggbbaa`.
pub fn css_hex(color: Hsla) -> String {
    let rgba = Rgba::from(color);
    let byte = |value: f32| (value.clamp(0., 1.) * 255.).round() as u8;
    format!(
        "#{:02x}{:02x}{:02x}{:02x}",
        byte(rgba.r),
        byte(rgba.g),
        byte(rgba.b),
        byte(rgba.a)
    )
}

/// A color: hexadecimal, `rgb()`, `rgba()`, `hsl()`, `hsla()`, a named
/// color, or `transparent`.
fn color(input: &mut Parser) -> Result<Hsla, Fail> {
    match input.next().map_err(drop)?.clone() {
        Token::Hash(hex) | Token::IDHash(hex) => hex_color(&hex).ok_or(()),
        Token::Ident(name) => named_color(&name.to_ascii_lowercase()).ok_or(()),
        Token::Function(name) => {
            let name = name.to_ascii_lowercase();
            input
                .parse_nested_block(|input| {
                    let components = components(input)?;
                    let result = match name.as_str() {
                        "rgb" | "rgba" => rgb_function(&components),
                        "hsl" | "hsla" => hsl_function(&components),
                        _ => None,
                    };
                    result.ok_or_else(|| ParseError::<()>::custom(()))
                })
                .map_err(drop)
        }
        _ => Err(()),
    }
}

#[derive(Clone, Copy, Debug)]
enum Component {
    Number(f32),
    /// A percentage from 0 to 1.
    Percentage(f32),
    /// An angle in degrees.
    Angle(f32),
    Slash,
}

fn components(input: &mut Parser) -> Result<Vec<Component>, ParseError<()>> {
    let mut components = Vec::new();
    while !input.is_exhausted() {
        let component = match input.next()?.clone() {
            Token::Number { value, .. } => Component::Number(value),
            Token::Percentage { unit_value, .. } => Component::Percentage(unit_value),
            Token::Dimension { value, unit, .. } => match &*unit.to_ascii_lowercase() {
                "deg" => Component::Angle(value),
                "turn" => Component::Angle(value * 360.),
                "rad" => Component::Angle(value.to_degrees()),
                "grad" => Component::Angle(value * 0.9),
                _ => return Err(ParseError::custom(())),
            },
            Token::Delim('/') => Component::Slash,
            Token::Comma => continue,
            _ => return Err(ParseError::custom(())),
        };
        components.push(component);
        if components.len() > 5 {
            return Err(ParseError::custom(()));
        }
    }
    Ok(components)
}

/// The components without a slash, and the alpha from 0 to 1.
fn split_alpha(components: &[Component]) -> Option<(Vec<Component>, f32)> {
    let mut values: Vec<Component> = components
        .iter()
        .copied()
        .filter(|component| !matches!(component, Component::Slash))
        .collect();
    let alpha = match values.len() {
        3 => 1.,
        4 => match values.pop()? {
            Component::Number(value) => value,
            Component::Percentage(value) => value,
            _ => return None,
        },
        _ => return None,
    };
    Some((values, alpha.clamp(0., 1.)))
}

fn rgb_function(components: &[Component]) -> Option<Hsla> {
    let (values, alpha) = split_alpha(components)?;
    let channel = |component: Component| match component {
        Component::Number(value) => Some((value / 255.).clamp(0., 1.)),
        Component::Percentage(value) => Some(value.clamp(0., 1.)),
        _ => None,
    };
    Some(Hsla::from(Rgba {
        r: channel(values[0])?,
        g: channel(values[1])?,
        b: channel(values[2])?,
        a: alpha,
    }))
}

fn hsl_function(components: &[Component]) -> Option<Hsla> {
    let (values, alpha) = split_alpha(components)?;
    let hue = match values[0] {
        Component::Number(value) | Component::Angle(value) => value.rem_euclid(360.) / 360.,
        _ => return None,
    };
    let fraction = |component: Component| match component {
        Component::Percentage(value) => Some(value.clamp(0., 1.)),
        Component::Number(value) => Some((value / 100.).clamp(0., 1.)),
        _ => None,
    };
    Some(Hsla {
        h: hue,
        s: fraction(values[1])?,
        l: fraction(values[2])?,
        a: alpha,
    })
}

fn hex_color(hex: &str) -> Option<Hsla> {
    let digits: Vec<u8> = hex
        .chars()
        .map(|c| c.to_digit(16).map(|digit| digit as u8))
        .collect::<Option<_>>()?;
    let (r, g, b, a) = match digits[..] {
        [r, g, b] => (r * 17, g * 17, b * 17, 255),
        [r, g, b, a] => (r * 17, g * 17, b * 17, a * 17),
        [r1, r2, g1, g2, b1, b2] => (r1 * 16 + r2, g1 * 16 + g2, b1 * 16 + b2, 255),
        [r1, r2, g1, g2, b1, b2, a1, a2] => {
            (r1 * 16 + r2, g1 * 16 + g2, b1 * 16 + b2, a1 * 16 + a2)
        }
        _ => return None,
    };
    Some(rgb8(r, g, b, a as f32 / 255.))
}

fn rgb8(r: u8, g: u8, b: u8, a: f32) -> Hsla {
    Hsla::from(Rgba {
        r: r as f32 / 255.,
        g: g as f32 / 255.,
        b: b as f32 / 255.,
        a,
    })
}

/// The named colors of CSS.
fn named_color(name: &str) -> Option<Hsla> {
    if name == "transparent" {
        return Some(gpui_kit::transparent_black());
    }
    const NAMED: &[(&str, u32)] = &[
        ("aliceblue", 0xf0f8ff),
        ("antiquewhite", 0xfaebd7),
        ("aqua", 0x00ffff),
        ("aquamarine", 0x7fffd4),
        ("azure", 0xf0ffff),
        ("beige", 0xf5f5dc),
        ("bisque", 0xffe4c4),
        ("black", 0x000000),
        ("blanchedalmond", 0xffebcd),
        ("blue", 0x0000ff),
        ("blueviolet", 0x8a2be2),
        ("brown", 0xa52a2a),
        ("burlywood", 0xdeb887),
        ("cadetblue", 0x5f9ea0),
        ("chartreuse", 0x7fff00),
        ("chocolate", 0xd2691e),
        ("coral", 0xff7f50),
        ("cornflowerblue", 0x6495ed),
        ("cornsilk", 0xfff8dc),
        ("crimson", 0xdc143c),
        ("cyan", 0x00ffff),
        ("darkblue", 0x00008b),
        ("darkcyan", 0x008b8b),
        ("darkgoldenrod", 0xb8860b),
        ("darkgray", 0xa9a9a9),
        ("darkgreen", 0x006400),
        ("darkgrey", 0xa9a9a9),
        ("darkkhaki", 0xbdb76b),
        ("darkmagenta", 0x8b008b),
        ("darkolivegreen", 0x556b2f),
        ("darkorange", 0xff8c00),
        ("darkorchid", 0x9932cc),
        ("darkred", 0x8b0000),
        ("darksalmon", 0xe9967a),
        ("darkseagreen", 0x8fbc8f),
        ("darkslateblue", 0x483d8b),
        ("darkslategray", 0x2f4f4f),
        ("darkslategrey", 0x2f4f4f),
        ("darkturquoise", 0x00ced1),
        ("darkviolet", 0x9400d3),
        ("deeppink", 0xff1493),
        ("deepskyblue", 0x00bfff),
        ("dimgray", 0x696969),
        ("dimgrey", 0x696969),
        ("dodgerblue", 0x1e90ff),
        ("firebrick", 0xb22222),
        ("floralwhite", 0xfffaf0),
        ("forestgreen", 0x228b22),
        ("fuchsia", 0xff00ff),
        ("gainsboro", 0xdcdcdc),
        ("ghostwhite", 0xf8f8ff),
        ("gold", 0xffd700),
        ("goldenrod", 0xdaa520),
        ("gray", 0x808080),
        ("green", 0x008000),
        ("greenyellow", 0xadff2f),
        ("grey", 0x808080),
        ("honeydew", 0xf0fff0),
        ("hotpink", 0xff69b4),
        ("indianred", 0xcd5c5c),
        ("indigo", 0x4b0082),
        ("ivory", 0xfffff0),
        ("khaki", 0xf0e68c),
        ("lavender", 0xe6e6fa),
        ("lavenderblush", 0xfff0f5),
        ("lawngreen", 0x7cfc00),
        ("lemonchiffon", 0xfffacd),
        ("lightblue", 0xadd8e6),
        ("lightcoral", 0xf08080),
        ("lightcyan", 0xe0ffff),
        ("lightgoldenrodyellow", 0xfafad2),
        ("lightgray", 0xd3d3d3),
        ("lightgreen", 0x90ee90),
        ("lightgrey", 0xd3d3d3),
        ("lightpink", 0xffb6c1),
        ("lightsalmon", 0xffa07a),
        ("lightseagreen", 0x20b2aa),
        ("lightskyblue", 0x87cefa),
        ("lightslategray", 0x778899),
        ("lightslategrey", 0x778899),
        ("lightsteelblue", 0xb0c4de),
        ("lightyellow", 0xffffe0),
        ("lime", 0x00ff00),
        ("limegreen", 0x32cd32),
        ("linen", 0xfaf0e6),
        ("magenta", 0xff00ff),
        ("maroon", 0x800000),
        ("mediumaquamarine", 0x66cdaa),
        ("mediumblue", 0x0000cd),
        ("mediumorchid", 0xba55d3),
        ("mediumpurple", 0x9370db),
        ("mediumseagreen", 0x3cb371),
        ("mediumslateblue", 0x7b68ee),
        ("mediumspringgreen", 0x00fa9a),
        ("mediumturquoise", 0x48d1cc),
        ("mediumvioletred", 0xc71585),
        ("midnightblue", 0x191970),
        ("mintcream", 0xf5fffa),
        ("mistyrose", 0xffe4e1),
        ("moccasin", 0xffe4b5),
        ("navajowhite", 0xffdead),
        ("navy", 0x000080),
        ("oldlace", 0xfdf5e6),
        ("olive", 0x808000),
        ("olivedrab", 0x6b8e23),
        ("orange", 0xffa500),
        ("orangered", 0xff4500),
        ("orchid", 0xda70d6),
        ("palegoldenrod", 0xeee8aa),
        ("palegreen", 0x98fb98),
        ("paleturquoise", 0xafeeee),
        ("palevioletred", 0xdb7093),
        ("papayawhip", 0xffefd5),
        ("peachpuff", 0xffdab9),
        ("peru", 0xcd853f),
        ("pink", 0xffc0cb),
        ("plum", 0xdda0dd),
        ("powderblue", 0xb0e0e6),
        ("purple", 0x800080),
        ("rebeccapurple", 0x663399),
        ("red", 0xff0000),
        ("rosybrown", 0xbc8f8f),
        ("royalblue", 0x4169e1),
        ("saddlebrown", 0x8b4513),
        ("salmon", 0xfa8072),
        ("sandybrown", 0xf4a460),
        ("seagreen", 0x2e8b57),
        ("seashell", 0xfff5ee),
        ("sienna", 0xa0522d),
        ("silver", 0xc0c0c0),
        ("skyblue", 0x87ceeb),
        ("slateblue", 0x6a5acd),
        ("slategray", 0x708090),
        ("slategrey", 0x708090),
        ("snow", 0xfffafa),
        ("springgreen", 0x00ff7f),
        ("steelblue", 0x4682b4),
        ("tan", 0xd2b48c),
        ("teal", 0x008080),
        ("thistle", 0xd8bfd8),
        ("tomato", 0xff6347),
        ("turquoise", 0x40e0d0),
        ("violet", 0xee82ee),
        ("wheat", 0xf5deb3),
        ("white", 0xffffff),
        ("whitesmoke", 0xf5f5f5),
        ("yellow", 0xffff00),
        ("yellowgreen", 0x9acd32),
    ];
    let value = NAMED
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, value)| *value)?;
    Some(rgb8(
        (value >> 16) as u8,
        (value >> 8) as u8,
        value as u8,
        1.,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(property: &str, text: &str) -> Result<Parsed, Invalid> {
        parse_value(Property::from_name(property).unwrap(), text)
    }

    fn rgba(color: Hsla) -> (u8, u8, u8, u8) {
        let rgba = Rgba::from(color);
        let byte = |value: f32| (value * 255.).round() as u8;
        (byte(rgba.r), byte(rgba.g), byte(rgba.b), byte(rgba.a))
    }

    fn one(property: &str, text: &str) -> Longhand {
        let parsed = parse(property, text).unwrap_or_else(|_| panic!("{property}: {text}"));
        assert_eq!(parsed.longhands.len(), 1, "{text}");
        parsed.longhands.into_iter().next().unwrap()
    }

    #[test]
    fn colors_in_every_notation() {
        let cases = [
            ("#5e81ac", (0x5e, 0x81, 0xac, 255)),
            ("#abc", (0xaa, 0xbb, 0xcc, 255)),
            ("#11223380", (0x11, 0x22, 0x33, 0x80)),
            ("rgb(94, 129, 172)", (94, 129, 172, 255)),
            ("rgb(94 129 172 / 50%)", (94, 129, 172, 128)),
            ("rgba(255,0,0,0.5)", (255, 0, 0, 128)),
            ("hsl(0, 100%, 50%)", (255, 0, 0, 255)),
            ("hsl(120deg 100% 25%)", (0, 128, 0, 255)),
            ("rebeccapurple", (0x66, 0x33, 0x99, 255)),
            ("transparent", (0, 0, 0, 0)),
        ];
        for (text, expected) in cases {
            let Longhand::Color(color) = one("color", text) else {
                panic!()
            };
            assert_eq!(rgba(color), expected, "{text}");
        }
        for text in [
            "#12",
            "#ggg",
            "rgb(1, 2)",
            "notacolor",
            "url(x)",
            "rgb(1,2,3) red",
        ] {
            assert!(parse("color", text).is_err(), "{text}");
        }
    }

    #[test]
    fn values_are_taken_as_written() {
        // Nothing is clamped: themes are free to choose.
        assert_eq!(one("font-size", "64px"), Longhand::FontSize(64.));
        assert_eq!(one("font-size", "1rem"), Longhand::FontSize(16.));
        assert_eq!(
            one("line-height", "5"),
            Longhand::LineHeight(LineHeight::Multiple(5.))
        );
        assert_eq!(
            one("line-height", "24px"),
            Longhand::LineHeight(LineHeight::Px(24.))
        );
        assert_eq!(one("font-weight", "1000"), Longhand::FontWeight(1000.));
        assert_eq!(one("opacity", "0"), Longhand::Opacity(0.));
        assert_eq!(
            one("border-radius", "40px"),
            Longhand::BorderRadius([40.; 4])
        );
        // What CSS rejects is left out: negative sizes and paddings, and
        // units the client does not resolve.
        for (property, text) in [
            ("font-size", "-1px"),
            ("padding", "-4px"),
            ("width", "-10px"),
            ("font-weight", "0"),
            ("font-size", "12pt"),
            ("padding", "1ex"),
        ] {
            assert!(parse(property, text).is_err(), "{property}: {text}");
        }
        // Opacity outside 0 to 1 is the nearest, as in CSS.
        assert_eq!(one("opacity", "1.5"), Longhand::Opacity(1.));
    }

    #[test]
    fn layout_properties() {
        assert_eq!(one("display", "none"), Longhand::Display(Display::None));
        assert_eq!(one("visibility", "hidden"), Longhand::Visible(false));
        assert_eq!(
            one("position", "absolute"),
            Longhand::Position(Position::Absolute)
        );
        assert_eq!(one("width", "50%"), Longhand::Width(Length::Fraction(0.5)));
        assert_eq!(one("max-width", "none"), Longhand::MaxWidth(Length::Auto));
        assert_eq!(
            one("left", "-8px"),
            Longhand::Inset(Side::Left, Length::Px(-8.))
        );
        assert_eq!(
            one("margin-top", "auto"),
            Longhand::Margin(Side::Top, Length::Auto)
        );
        assert_eq!(
            one("aspect-ratio", "16 / 9"),
            Longhand::AspectRatio(Some(16. / 9.))
        );
        assert_eq!(
            parse("padding", "4px 8px").unwrap().longhands,
            vec![
                Longhand::Padding(Side::Top, Length::Px(4.)),
                Longhand::Padding(Side::Right, Length::Px(8.)),
                Longhand::Padding(Side::Bottom, Length::Px(4.)),
                Longhand::Padding(Side::Left, Length::Px(8.)),
            ]
        );
        assert_eq!(
            parse("overflow", "hidden scroll").unwrap().longhands,
            vec![
                Longhand::OverflowX(Overflow::Hidden),
                Longhand::OverflowY(Overflow::Scroll)
            ]
        );
        assert_eq!(
            parse("flex", "1").unwrap().longhands,
            vec![
                Longhand::FlexGrow(1.),
                Longhand::FlexShrink(1.),
                Longhand::FlexBasis(Length::Fraction(0.))
            ]
        );
        assert_eq!(
            parse("flex", "none").unwrap().longhands,
            vec![
                Longhand::FlexGrow(0.),
                Longhand::FlexShrink(0.),
                Longhand::FlexBasis(Length::Auto)
            ]
        );
        assert_eq!(
            one("justify-content", "space-between"),
            Longhand::JustifyContent(Align::SpaceBetween)
        );
        assert_eq!(one("cursor", "pointer"), Longhand::Cursor(Cursor::Pointer));
        assert_eq!(
            one("text-align", "center"),
            Longhand::TextAlign(TextAlign::Center)
        );
        assert_eq!(one("white-space", "nowrap"), Longhand::Wrap(false));
        assert_eq!(one("text-overflow", "ellipsis"), Longhand::Ellipsis(true));
        assert_eq!(one("-webkit-line-clamp", "2"), Longhand::LineClamp(Some(2)));
        assert_eq!(
            parse("gap", "4px 12px").unwrap().longhands,
            vec![
                Longhand::RowGap(Length::Px(4.)),
                Longhand::ColumnGap(Length::Px(12.))
            ]
        );
    }

    #[test]
    fn shorthands_set_their_longhands() {
        let parsed = parse("border", "2px dashed #000").unwrap();
        assert!(
            parsed
                .longhands
                .contains(&Longhand::BorderWidth(Side::Left, 2.))
        );
        assert!(
            parsed
                .longhands
                .contains(&Longhand::BorderStyle(BorderStyle::Dashed))
        );
        assert_eq!(parse("border", "none").unwrap().longhands.len(), 4);
        let bottom = parse("border-bottom", "1px solid red").unwrap();
        assert!(
            bottom
                .longhands
                .contains(&Longhand::BorderWidth(Side::Bottom, 1.))
        );
        assert!(
            !bottom
                .longhands
                .contains(&Longhand::BorderWidth(Side::Top, 1.))
        );
        assert!(parse("border", "2px dotted red").is_err());
        let Longhand::BoxShadow(shadows) = one(
            "box-shadow",
            "0 1px 2px rgba(0,0,0,.2), inset 0 0 0 1px red, 1px 1px, 2px 2px",
        ) else {
            panic!()
        };
        assert_eq!(shadows.len(), 4);
        assert!(shadows[1].inset);
        assert_eq!(shadows[2].color, None);
        assert_eq!(one("box-shadow", "none"), Longhand::BoxShadow(Vec::new()));
    }

    #[test]
    fn backgrounds_fonts_and_important() {
        let Longhand::Background(Background::Gradient { angle, from, to }) =
            one("background", "linear-gradient(to right, #000, #fff 80%)")
        else {
            panic!()
        };
        assert_eq!(angle, 90.);
        assert_eq!(from.1, 0.);
        assert!((to.1 - 0.8).abs() < 1e-6);
        assert_eq!(
            one("background", r#"url("images/back.webp") contain"#),
            Longhand::Background(Background::Image {
                path: "images/back.webp".into(),
                fit: ImageFit::Contain
            })
        );
        // Only the package's images: never another file or the network.
        for text in [
            r#"url("../x.png")"#,
            r#"url("https://x/y.png")"#,
            r#"url("fonts/a.otf")"#,
        ] {
            assert!(parse("background", text).is_err(), "{text}");
        }
        assert_eq!(
            one("font-family", r#""Inter", IBM Plex Sans, sans-serif"#),
            Longhand::FontFamily(vec![
                FontFamily::Named("Inter".into()),
                FontFamily::Named("IBM Plex Sans".into()),
                FontFamily::SansSerif
            ])
        );
        assert_eq!(
            one("color", "red !important"),
            Longhand::Color(rgb8(255, 0, 0, 1.))
        );
        assert!(Property::from_name("float").is_none());
        assert!(Property::from_name("transform").is_none());
    }
}
