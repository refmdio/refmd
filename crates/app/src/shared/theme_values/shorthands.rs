use cssparser::{ParseError, Parser, Token};
use gpui_kit::Hsla;

use super::Fail;
use super::color::color;
use super::parse::{absolute, keyword, non_negative, size};
use super::types::{
    Background, BorderStyle, FontFamily, ImageFit, Length, Longhand, SIDES, Shadow, Side,
};

/// `flex`: `none`, `auto`, or a grow factor, a shrink factor, and a basis.
pub(super) fn flex(input: &mut Parser) -> Result<Vec<Longhand>, Fail> {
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
pub(super) fn border(input: &mut Parser, side: Option<Side>) -> Result<Vec<Longhand>, Fail> {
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

pub(super) fn shadows(input: &mut Parser) -> Result<Vec<Shadow>, Fail> {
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

pub(super) fn font_family(input: &mut Parser) -> Result<Vec<FontFamily>, Fail> {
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

pub(super) fn background(input: &mut Parser) -> Result<Background, Fail> {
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
