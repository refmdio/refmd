//! The official mathematics renderer: turns ```math code blocks and `$…$`
//! formulas into SVG with RaTeX (docs/plugins.md, section 6.3). Glyphs are
//! outlined from the embedded KaTeX fonts, so the image needs no fonts. It
//! needs no capability.

use std::collections::HashMap;
use std::fmt::Write;

use ab_glyph::{Font, FontRef, OutlineCurve};
use ratex_font::{FontId, katex_ttf_glyph_char};
use ratex_layout::{LayoutOptions, layout, to_display_list, validate_layout};
use ratex_parser::parser::parse;
use ratex_svg::{SvgColorSyntax, SvgOptions, render_to_svg_with_color_syntax};
use ratex_types::color::Color;
use ratex_types::display_item::{DisplayItem, DisplayList};
use refmd_sdk::{Error, Plugin, params};
use serde::Deserialize;
use serde_json::{Value, json};

refmd_sdk::manifest!(include_str!("../manifest.json"));

refmd_sdk::locales! {
    "en" => include_str!("../locales/en.json"),
    "ja" => include_str!("../locales/ja.json"),
    "de" => include_str!("../locales/de.json"),
    "fr" => include_str!("../locales/fr.json"),
    "ko" => include_str!("../locales/ko.json"),
    "zh-CN" => include_str!("../locales/zh-CN.json"),
}

refmd_sdk::plugin!(crate::Math);

#[derive(Default)]
pub struct Math {
    fonts: Fonts,
}

#[derive(Deserialize)]
struct RenderParams {
    source: String,
    /// The client's theme (docs/plugins.md, section 5.12), or the mode alone
    /// as clients before it sent it.
    #[serde(default)]
    theme: Value,
}

/// Default foreground color for dark themes when `colors.foreground` is absent.
const DARK_FALLBACK_HEX: &str = "#f4f4f5";

/// Resolves the formula's default ink color from the client's theme.
fn foreground_color(theme: &Value) -> Color {
    if let Some(hex) = theme["colors"]["foreground"].as_str()
        && let Some(color) = Color::from_hex(hex.trim())
    {
        return color;
    }
    if theme == "dark" || theme["mode"] == "dark" {
        Color::from_hex(DARK_FALLBACK_HEX).unwrap_or(Color::WHITE)
    } else {
        Color::BLACK
    }
}

impl Plugin for Math {
    fn handle(&mut self, method: &str, request: Value) -> Result<Value, Error> {
        match method {
            "plugin.activate" => Ok(Value::Null),
            "render" => {
                let request: RenderParams = params(request)?;
                let foreground = foreground_color(&request.theme);
                Ok(json!({ "svg": self.fonts.render_with_color(&request.source, foreground)? }))
            }
            other => Err(Error::new("not_found", other)),
        }
    }
}

const FONT_SIZE: f64 = 20.0;
const PADDING: f64 = 2.0;

/// The KaTeX fonts, parsed on first use.
#[derive(Default)]
pub struct Fonts {
    parsed: HashMap<FontId, Option<FontRef<'static>>>,
}

impl Fonts {
    fn font(&mut self, id: FontId) -> Option<&FontRef<'static>> {
        self.parsed
            .entry(id)
            .or_insert_with(|| {
                let file = format!("KaTeX_{}.ttf", id.as_str());
                match ratex_katex_fonts::ttf_bytes(&file)? {
                    std::borrow::Cow::Borrowed(bytes) => FontRef::try_from_slice(bytes).ok(),
                    std::borrow::Cow::Owned(_) => None,
                }
            })
            .as_ref()
    }

    /// Renders a LaTeX formula to SVG using the default black ink.
    pub fn render(&mut self, source: &str) -> Result<String, Error> {
        self.render_with_color(source, Color::BLACK)
    }

    /// Renders a LaTeX formula to SVG using `foreground` as the default ink color.
    /// Explicit `\color{...}` commands in `source` override this color.
    pub fn render_with_color(&mut self, source: &str, foreground: Color) -> Result<String, Error> {
        let ast = parse(source).map_err(|error| Error::invalid(error.to_string()))?;
        let layout_options = LayoutOptions::default().with_color(foreground);
        let layout_box = layout(&ast, &layout_options);
        validate_layout(&layout_box).map_err(Error::invalid)?;
        let list = to_display_list(&layout_box);

        // Rules and paths are drawn by RaTeX; glyphs are outlined here.
        let (glyphs, others): (Vec<DisplayItem>, Vec<DisplayItem>) = list
            .items
            .iter()
            .cloned()
            .partition(|item| matches!(item, DisplayItem::GlyphPath { .. }));
        let options = SvgOptions {
            font_size: FONT_SIZE,
            padding: PADDING,
            ..SvgOptions::default()
        };
        let mut svg = render_to_svg_with_color_syntax(
            &DisplayList {
                items: others,
                ..list.clone()
            },
            &options,
            SvgColorSyntax::Rgb,
        );
        let mut paths = String::new();
        for glyph in glyphs {
            self.outline(&glyph, &mut paths);
        }
        let end = svg.rfind("</svg>").ok_or_else(|| Error::failed("no SVG"))?;
        svg.insert_str(end, &paths);
        Ok(svg)
    }

    fn outline(&mut self, item: &DisplayItem, out: &mut String) {
        let DisplayItem::GlyphPath {
            x,
            y,
            scale,
            font,
            char_code,
            color,
        } = item
        else {
            return;
        };
        let id = FontId::parse(font).unwrap_or(FontId::MainRegular);
        let character = katex_ttf_glyph_char(id, *char_code);
        let Some(font) = self.font(id) else {
            return;
        };
        let glyph = font.glyph_id(character);
        let Some(outline) = font.outline(glyph) else {
            return;
        };
        let units = font.units_per_em().unwrap_or(1000.0);
        let em = (*scale * FONT_SIZE) as f32;
        let factor = em / units;
        let (px, py) = (
            (*x * FONT_SIZE + PADDING) as f32,
            (*y * FONT_SIZE + PADDING) as f32,
        );
        let point = |p: ab_glyph::Point| (px + p.x * factor, py - p.y * factor);

        let mut d = String::new();
        let mut last: Option<(f32, f32)> = None;
        for curve in &outline.curves {
            let (start, end) = match curve {
                OutlineCurve::Line(a, b) => (point(*a), point(*b)),
                OutlineCurve::Quad(a, _, c) => (point(*a), point(*c)),
                OutlineCurve::Cubic(a, _, _, d) => (point(*a), point(*d)),
            };
            if last != Some(start) {
                if last.is_some() {
                    d.push('Z');
                }
                let _ = write!(d, "M{:.2} {:.2}", start.0, start.1);
            }
            match curve {
                OutlineCurve::Line(_, _) => {
                    let _ = write!(d, "L{:.2} {:.2}", end.0, end.1);
                }
                OutlineCurve::Quad(_, b, _) => {
                    let b = point(*b);
                    let _ = write!(d, "Q{:.2} {:.2} {:.2} {:.2}", b.0, b.1, end.0, end.1);
                }
                OutlineCurve::Cubic(_, b, c, _) => {
                    let (b, c) = (point(*b), point(*c));
                    let _ = write!(
                        d,
                        "C{:.2} {:.2} {:.2} {:.2} {:.2} {:.2}",
                        b.0, b.1, c.0, c.1, end.0, end.1
                    );
                }
            }
            last = Some(end);
        }
        if d.is_empty() {
            return;
        }
        d.push('Z');
        let fill = format!(
            "rgb({},{},{})",
            (color.r * 255.0).round() as u8,
            (color.g * 255.0).round() as u8,
            (color.b * 255.0).round() as u8
        );
        if color.a < 0.999 {
            let _ = write!(
                out,
                r#"<path d="{d}" fill="{fill}" fill-opacity="{:.3}"/>"#,
                color.a
            );
        } else {
            let _ = write!(out, r#"<path d="{d}" fill="{fill}"/>"#);
        }
    }
}

/// Renders a LaTeX formula to SVG.
#[cfg(test)]
pub fn render(source: &str) -> Result<String, Error> {
    Fonts::default().render(source)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formulas_render_as_outlines() {
        let svg = render(r"\frac{a}{b} + \sqrt{x^2 + y^2} = \sum_{i=0}^{n} i").unwrap();
        assert!(svg.contains("<svg"));
        assert!(svg.matches("<path").count() > 10, "{svg}");
        assert!(!svg.contains("<text"), "glyphs are outlines");
        assert!(render(r"\frac{a}{").is_err());
    }

    #[test]
    fn formulas_follow_light_dark_and_custom_theme_foreground() {
        let mut math = Math::default();
        let light = math
            .handle(
                "render",
                json!({
                    "language": "math",
                    "source": r"\frac{a}{b}",
                    "theme": { "mode": "light" }
                }),
            )
            .unwrap()["svg"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(light.contains("rgb(0,0,0)"), "{light}");

        let dark_fallback = math
            .handle(
                "render",
                json!({
                    "language": "math",
                    "source": r"\frac{a}{b}",
                    "theme": { "mode": "dark" }
                }),
            )
            .unwrap()["svg"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            dark_fallback.contains("rgb(244,244,245)"),
            "{dark_fallback}"
        );
        assert!(!dark_fallback.contains("rgb(0,0,0)"), "{dark_fallback}");

        let custom = math
            .handle(
                "render",
                json!({
                    "language": "math",
                    "source": r"\frac{a}{b} + \color{#ff0000}{x}",
                    "theme": {
                        "mode": "dark",
                        "colors": {
                            "background": "#1e1e2e",
                            "foreground": "#a6e3a1"
                        }
                    }
                }),
            )
            .unwrap()["svg"]
            .as_str()
            .unwrap()
            .to_owned();
        // Both outlined glyphs and fraction bar use the custom foreground.
        assert!(custom.contains("rgb(166,227,161)"), "{custom}");
        // Explicit \color override inside the formula is preserved.
        assert!(custom.contains("rgb(255,0,0)"), "{custom}");
    }
}
