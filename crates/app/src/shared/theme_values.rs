//! The values of the theme stylesheet's properties (themes section 4.2):
//! each property is parsed into the longhands it sets, with values outside
//! the allowed ranges clamped. A value that is not understood leaves the
//! declaration out.

use cssparser::{ParseError, Parser, Token};
use gpui_kit::{Hsla, Rgba};

/// A property the stylesheet supports.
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
    Border,
    BorderWidth,
    BorderColor,
    BorderStyle,
    BorderRadius,
    BoxShadow,
    Padding,
    Gap,
    Opacity,
}

impl Property {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "background" | "background-color" => Self::Background,
            "color" => Self::Color,
            "font-family" => Self::FontFamily,
            "font-size" => Self::FontSize,
            "font-weight" => Self::FontWeight,
            "font-style" => Self::FontStyle,
            "line-height" => Self::LineHeight,
            "text-decoration" | "text-decoration-line" => Self::TextDecoration,
            "border" => Self::Border,
            "border-width" => Self::BorderWidth,
            "border-color" => Self::BorderColor,
            "border-style" => Self::BorderStyle,
            "border-radius" => Self::BorderRadius,
            "box-shadow" => Self::BoxShadow,
            "padding" => Self::Padding,
            "gap" => Self::Gap,
            "opacity" => Self::Opacity,
            _ => return None,
        })
    }
}

/// Font sizes, in pixels (before the user's zoom).
pub const FONT_SIZE: (f32, f32) = (10., 40.);
pub const FONT_WEIGHT: (f32, f32) = (100., 900.);
pub const LINE_HEIGHT: (f32, f32) = (1., 3.);
pub const BORDER_WIDTH: (f32, f32) = (0., 4.);
pub const BORDER_RADIUS: (f32, f32) = (0., 24.);
pub const SPACING: (f32, f32) = (0., 32.);
pub const OPACITY: (f32, f32) = (0.4, 1.);
/// Shadows: offsets and spread, and blur.
pub const SHADOW_OFFSET: (f32, f32) = (-32., 32.);
pub const SHADOW_BLUR: (f32, f32) = (0., 64.);
pub const MAX_SHADOWS: usize = 3;
/// Pixels per `rem`.
const REM: f32 = 16.;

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

/// One value a declaration sets.
#[derive(Clone, Debug, PartialEq)]
pub enum Longhand {
    Background(Background),
    Color(Hsla),
    FontFamily(Vec<FontFamily>),
    FontSize(f32),
    FontWeight(f32),
    Italic(bool),
    LineHeight(f32),
    TextDecoration(TextDecoration),
    BorderWidth(f32),
    BorderColor(Hsla),
    BorderStyle(BorderStyle),
    /// Top left, top right, bottom right, bottom left.
    BorderRadius([f32; 4]),
    BoxShadow(Vec<Shadow>),
    /// Top, right, bottom, left.
    Padding([f32; 4]),
    Gap(f32),
    Opacity(f32),
}

/// A parsed value: its longhands, and whether a value was clamped.
#[derive(Debug, PartialEq)]
pub struct Parsed {
    pub longhands: Vec<Longhand>,
    pub clamped: bool,
}

type Fail = ();

/// A value that is not understood.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Invalid;

/// Parses the value of `property` from `text`, which is complete: anything
/// left over fails it. `!important` is accepted and has no effect.
pub fn parse_value(property: Property, text: &str) -> Result<Parsed, Invalid> {
    let mut parser = Parser::new(text);
    let mut clamped = false;
    let longhands = parse_longhands(property, &mut parser, &mut clamped).map_err(|()| Invalid)?;
    let _ = parser.try_parse(cssparser::parse_important);
    if !parser.is_exhausted() {
        return Err(Invalid);
    }
    Ok(Parsed { longhands, clamped })
}

fn clamp(value: f32, (low, high): (f32, f32), clamped: &mut bool) -> f32 {
    if !value.is_finite() {
        *clamped = true;
        return low;
    }
    if value < low || value > high {
        *clamped = true;
    }
    value.clamp(low, high)
}

fn parse_longhands(
    property: Property,
    input: &mut Parser,
    clamped: &mut bool,
) -> Result<Vec<Longhand>, Fail> {
    Ok(match property {
        Property::Background => vec![Longhand::Background(background(input)?)],
        Property::Color => vec![Longhand::Color(color(input)?)],
        Property::FontFamily => vec![Longhand::FontFamily(font_family(input)?)],
        Property::FontSize => vec![Longhand::FontSize(clamp(
            length(input)?,
            FONT_SIZE,
            clamped,
        ))],
        Property::FontWeight => {
            let weight = match input.next().map_err(drop)?.clone() {
                Token::Number { value, .. } => value,
                Token::Ident(name) if name.eq_ignore_ascii_case("normal") => 400.,
                Token::Ident(name) if name.eq_ignore_ascii_case("bold") => 700.,
                _ => return Err(()),
            };
            vec![Longhand::FontWeight(clamp(weight, FONT_WEIGHT, clamped))]
        }
        Property::FontStyle => {
            let name = input.expect_ident_cloned().map_err(drop)?;
            let italic = match &*name.to_ascii_lowercase() {
                "normal" => false,
                "italic" | "oblique" => true,
                _ => return Err(()),
            };
            vec![Longhand::Italic(italic)]
        }
        Property::LineHeight => {
            let value = match input.next().map_err(drop)?.clone() {
                Token::Number { value, .. } => value,
                Token::Percentage { unit_value, .. } => unit_value,
                Token::Ident(name) if name.eq_ignore_ascii_case("normal") => 1.4,
                _ => return Err(()),
            };
            vec![Longhand::LineHeight(clamp(value, LINE_HEIGHT, clamped))]
        }
        Property::TextDecoration => {
            let name = input.expect_ident_cloned().map_err(drop)?;
            vec![Longhand::TextDecoration(
                match &*name.to_ascii_lowercase() {
                    "none" => TextDecoration::None,
                    "underline" => TextDecoration::Underline,
                    "line-through" => TextDecoration::LineThrough,
                    _ => return Err(()),
                },
            )]
        }
        Property::Border => border(input, clamped)?,
        Property::BorderWidth => vec![Longhand::BorderWidth(clamp(
            length(input)?,
            BORDER_WIDTH,
            clamped,
        ))],
        Property::BorderColor => vec![Longhand::BorderColor(color(input)?)],
        Property::BorderStyle => {
            let name = input.expect_ident_cloned().map_err(drop)?;
            match &*name.to_ascii_lowercase() {
                "solid" => vec![Longhand::BorderStyle(BorderStyle::Solid)],
                "dashed" => vec![Longhand::BorderStyle(BorderStyle::Dashed)],
                "none" => vec![Longhand::BorderWidth(0.)],
                _ => return Err(()),
            }
        }
        Property::BorderRadius => {
            let [a, b, c, d] = sides(input, BORDER_RADIUS, clamped)?;
            // Corners in the order top left, top right, bottom right, bottom
            // left, which the sides' shorthand order gives as well.
            vec![Longhand::BorderRadius([a, b, c, d])]
        }
        Property::BoxShadow => vec![Longhand::BoxShadow(shadows(input, clamped)?)],
        Property::Padding => vec![Longhand::Padding(sides(input, SPACING, clamped)?)],
        Property::Gap => vec![Longhand::Gap(clamp(length(input)?, SPACING, clamped))],
        Property::Opacity => {
            let value = match input.next().map_err(drop)?.clone() {
                Token::Number { value, .. } => value,
                Token::Percentage { unit_value, .. } => unit_value,
                _ => return Err(()),
            };
            vec![Longhand::Opacity(clamp(value, OPACITY, clamped))]
        }
    })
}

/// A length in pixels: `px`, `rem`, or a unitless zero.
fn length(input: &mut Parser) -> Result<f32, Fail> {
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

/// One to four lengths, expanded to four as for `padding`.
fn sides(input: &mut Parser, range: (f32, f32), clamped: &mut bool) -> Result<[f32; 4], Fail> {
    let mut values = Vec::new();
    while values.len() < 4 {
        match input.try_parse(length) {
            Ok(value) => values.push(clamp(value, range, clamped)),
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

fn border(input: &mut Parser, clamped: &mut bool) -> Result<Vec<Longhand>, Fail> {
    let mut width = None;
    let mut style = None;
    let mut color_value = None;
    while !input.is_exhausted() {
        if width.is_none()
            && let Ok(value) = input.try_parse(length)
        {
            width = Some(clamp(value, BORDER_WIDTH, clamped));
            continue;
        }
        if style.is_none()
            && let Ok(value) = input.try_parse(|input| {
                let name = input.expect_ident_cloned().map_err(drop)?;
                match &*name.to_ascii_lowercase() {
                    "solid" => Ok(Some(BorderStyle::Solid)),
                    "dashed" => Ok(Some(BorderStyle::Dashed)),
                    "none" => Ok(None),
                    _ => Err(()),
                }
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
    let mut longhands = Vec::new();
    match style {
        // `border: none` removes the border.
        Some(None) => longhands.push(Longhand::BorderWidth(0.)),
        Some(Some(style)) => {
            longhands.push(Longhand::BorderStyle(style));
            longhands.push(Longhand::BorderWidth(width.unwrap_or(1.)));
        }
        None => longhands.push(Longhand::BorderWidth(width.unwrap_or(1.))),
    }
    if let Some(color) = color_value {
        longhands.push(Longhand::BorderColor(color));
    }
    Ok(longhands)
}

fn shadows(input: &mut Parser, clamped: &mut bool) -> Result<Vec<Shadow>, Fail> {
    if input
        .try_parse(|input| input.expect_ident_matching("none"))
        .is_ok()
    {
        return Ok(Vec::new());
    }
    let mut shadows = Vec::new();
    loop {
        let shadow = shadow(input, clamped)?;
        if shadows.len() < MAX_SHADOWS {
            shadows.push(shadow);
        } else {
            *clamped = true;
        }
        if input.try_parse(|input| input.expect_comma()).is_err() {
            break;
        }
    }
    Ok(shadows)
}

fn shadow(input: &mut Parser, clamped: &mut bool) -> Result<Shadow, Fail> {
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
            && let Ok(value) = input.try_parse(length)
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
    Ok(Shadow {
        x: clamp(x, SHADOW_OFFSET, clamped),
        y: clamp(y, SHADOW_OFFSET, clamped),
        blur: clamp(blur, SHADOW_BLUR, clamped),
        spread: clamp(spread, SHADOW_OFFSET, clamped),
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
            && (name.is_empty() || name.len() > 128)
        {
            return Err(());
        }
        families.push(family);
        if families.len() > 8 {
            return Err(());
        }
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
    fn values_outside_their_range_are_clamped() {
        let parsed = parse("font-size", "64px").unwrap();
        assert_eq!(parsed.longhands, vec![Longhand::FontSize(40.)]);
        assert!(parsed.clamped);
        let parsed = parse("font-size", "1rem").unwrap();
        assert_eq!(parsed.longhands, vec![Longhand::FontSize(16.)]);
        assert!(!parsed.clamped);
        assert_eq!(one("opacity", "0.1"), Longhand::Opacity(0.4));
        assert_eq!(one("line-height", "5"), Longhand::LineHeight(3.));
        assert_eq!(one("font-weight", "bold"), Longhand::FontWeight(700.));
        assert_eq!(one("font-weight", "1000"), Longhand::FontWeight(900.));
        assert_eq!(
            one("border-radius", "40px"),
            Longhand::BorderRadius([24.; 4])
        );
        assert_eq!(
            one("padding", "4px 48px"),
            Longhand::Padding([4., 32., 4., 32.])
        );
        // Units other than px and rem are not understood.
        assert!(parse("font-size", "12pt").is_err());
        assert!(parse("padding", "1em").is_err());
        assert!(parse("gap", "-4px").unwrap().clamped);
    }

    #[test]
    fn shorthands_set_their_longhands() {
        let parsed = parse("border", "2px dashed #000").unwrap();
        assert_eq!(parsed.longhands.len(), 3);
        assert!(parsed.longhands.contains(&Longhand::BorderWidth(2.)));
        assert!(
            parsed
                .longhands
                .contains(&Longhand::BorderStyle(BorderStyle::Dashed))
        );
        assert_eq!(
            parse("border", "none").unwrap().longhands,
            vec![Longhand::BorderWidth(0.)]
        );
        assert!(parse("border", "2px dotted red").is_err());
        let Longhand::BoxShadow(shadows) = one(
            "box-shadow",
            "0 1px 2px rgba(0,0,0,.2), inset 0 0 0 1px red, 1px 1px, 2px 2px",
        ) else {
            panic!()
        };
        assert_eq!(shadows.len(), 3);
        assert!(shadows[1].inset);
        assert_eq!(shadows[2].color, None);
        assert!(
            parse("box-shadow", "1px 1px, 1px 1px, 1px 1px, 1px 1px")
                .unwrap()
                .clamped
        );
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
        assert!(Property::from_name("display").is_none());
        assert!(Property::from_name("margin").is_none());
    }
}
