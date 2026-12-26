use cssparser::{Parser, Token};

use super::Fail;
use super::color::color;
use super::shorthands::{background, border, flex, font_family, shadows};
use super::types::{
    Align, BorderStyle, Cursor, Display, FlexDirection, FlexWrap, Invalid, Length, LineHeight,
    ListStyle, Longhand, Overflow, Parsed, Position, Property, REM, SIDES, Side, TextAlign,
    TextDecoration,
};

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

pub(super) fn keyword<T: Copy>(input: &mut Parser, table: &[(&str, T)]) -> Result<T, Fail> {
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

pub(super) fn non_negative(input: &mut Parser) -> Result<f32, Fail> {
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
pub(super) fn absolute(input: &mut Parser) -> Result<f32, Fail> {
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
pub(super) fn size(input: &mut Parser) -> Result<Length, Fail> {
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
