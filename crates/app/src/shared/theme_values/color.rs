use cssparser::{ParseError, Parser, Token};
use gpui_kit::{Hsla, Rgba};

use super::Fail;
use super::parse::parse_value;
use super::types::{Longhand, Property};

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
pub(super) fn color(input: &mut Parser) -> Result<Hsla, Fail> {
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

pub(super) fn rgb8(r: u8, g: u8, b: u8, a: f32) -> Hsla {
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
