use gpui_kit::Hsla;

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
pub(super) const REM: f32 = 16.;

pub(super) const SIDES: [Side; 4] = [Side::Top, Side::Right, Side::Bottom, Side::Left];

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

/// A value that is not understood.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Invalid;
