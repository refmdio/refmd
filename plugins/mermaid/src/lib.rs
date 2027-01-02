//! The official Mermaid renderer: turns ```mermaid code blocks into SVG with
//! Merman (docs/plugins.md, section 6.3). It needs no capability: the block's
//! source is its only input.

use merman::{OperationControl, RenderOutput, RenderRequest, Renderer, SvgRequest};
use refmd_sdk::{Error, Plugin, params};
use serde::Deserialize;
use serde_json::{Map, Value, json};

refmd_sdk::manifest!(include_str!("../manifest.json"));

refmd_sdk::locales! {
    "en" => include_str!("../locales/en.json"),
    "ja" => include_str!("../locales/ja.json"),
    "de" => include_str!("../locales/de.json"),
    "fr" => include_str!("../locales/fr.json"),
    "ko" => include_str!("../locales/ko.json"),
    "zh-CN" => include_str!("../locales/zh-CN.json"),
}

refmd_sdk::plugin!(crate::Mermaid);

#[derive(Default)]
pub struct Mermaid;

#[derive(Deserialize)]
struct RenderParams {
    source: String,
    /// The client's theme (docs/plugins.md, section 5.12), or the mode alone
    /// as clients before it sent it.
    #[serde(default)]
    theme: Value,
}

/// Whether a request's theme is dark: `{"mode": "dark", …}` or `"dark"`.
fn dark(theme: &Value) -> bool {
    theme == "dark" || theme["mode"] == "dark"
}

fn parse_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let hex = hex.trim().strip_prefix('#')?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        3 | 4 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            Some((r, g, b))
        }
        6 | 8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some((r, g, b))
        }
        _ => None,
    }
}

fn format_rgb((r, g, b): (u8, u8, u8)) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn mix(a: (u8, u8, u8), b: (u8, u8, u8), weight_b: f32) -> (u8, u8, u8) {
    let w = weight_b.clamp(0.0, 1.0);
    let blend = |x: u8, y: u8| -> u8 { ((x as f32) * (1.0 - w) + (y as f32) * w).round() as u8 };
    (blend(a.0, b.0), blend(a.1, b.1), blend(a.2, b.2))
}

/// Builds a single `%%{init: ...}%%` directive that disables HTML `foreignObject`
/// labels (which the client strips) and applies the client's theme palette.
fn init_directive(theme: &Value) -> String {
    let mut init = Map::new();
    init.insert("htmlLabels".into(), Value::Bool(false));
    init.insert("flowchart".into(), json!({ "htmlLabels": false }));

    let is_dark = dark(theme);
    let colors = &theme["colors"];
    if let (Some(bg), Some(fg)) = (
        colors["background"].as_str().and_then(parse_rgb),
        colors["foreground"].as_str().and_then(parse_rgb),
    ) {
        let accent = colors["accent"].as_str().and_then(parse_rgb).unwrap_or(fg);
        let muted = colors["muted"]
            .as_str()
            .and_then(parse_rgb)
            .unwrap_or_else(|| mix(bg, fg, 0.55));
        let border = colors["border"]
            .as_str()
            .and_then(parse_rgb)
            .unwrap_or_else(|| mix(bg, fg, 0.28));
        let warning = colors["warning"]
            .as_str()
            .and_then(parse_rgb)
            .unwrap_or(accent);

        let primary_fill = format_rgb(mix(bg, accent, if is_dark { 0.22 } else { 0.14 }));
        let secondary_fill = format_rgb(mix(bg, fg, if is_dark { 0.11 } else { 0.06 }));
        let tertiary_fill = format_rgb(mix(bg, fg, if is_dark { 0.06 } else { 0.03 }));
        let note_fill = format_rgb(mix(bg, warning, if is_dark { 0.20 } else { 0.14 }));
        let bg_hex = format_rgb(bg);
        let fg_hex = format_rgb(fg);
        let accent_hex = format_rgb(accent);
        let muted_hex = format_rgb(muted);
        let border_hex = format_rgb(border);

        let mut vars = Map::new();
        vars.insert("darkMode".into(), Value::Bool(is_dark));
        vars.insert("background".into(), Value::String(bg_hex.clone()));
        vars.insert("mainBkg".into(), Value::String(primary_fill.clone()));
        vars.insert("primaryColor".into(), Value::String(primary_fill.clone()));
        vars.insert("primaryTextColor".into(), Value::String(fg_hex.clone()));
        vars.insert(
            "primaryBorderColor".into(),
            Value::String(accent_hex.clone()),
        );
        vars.insert("nodeBorder".into(), Value::String(accent_hex.clone()));
        vars.insert(
            "secondaryColor".into(),
            Value::String(secondary_fill.clone()),
        );
        vars.insert("secondaryTextColor".into(), Value::String(fg_hex.clone()));
        vars.insert(
            "secondaryBorderColor".into(),
            Value::String(border_hex.clone()),
        );
        vars.insert("tertiaryColor".into(), Value::String(tertiary_fill.clone()));
        vars.insert("tertiaryTextColor".into(), Value::String(fg_hex.clone()));
        vars.insert(
            "tertiaryBorderColor".into(),
            Value::String(border_hex.clone()),
        );
        vars.insert("clusterBkg".into(), Value::String(tertiary_fill));
        vars.insert("clusterBorder".into(), Value::String(border_hex.clone()));
        vars.insert("lineColor".into(), Value::String(muted_hex.clone()));
        vars.insert("textColor".into(), Value::String(fg_hex.clone()));
        vars.insert("titleColor".into(), Value::String(fg_hex.clone()));
        vars.insert("edgeLabelBackground".into(), Value::String(bg_hex));
        vars.insert("actorBkg".into(), Value::String(primary_fill));
        vars.insert("actorBorder".into(), Value::String(accent_hex));
        vars.insert("actorTextColor".into(), Value::String(fg_hex.clone()));
        vars.insert("actorLineColor".into(), Value::String(muted_hex.clone()));
        vars.insert("signalColor".into(), Value::String(muted_hex));
        vars.insert("signalTextColor".into(), Value::String(fg_hex.clone()));
        vars.insert("noteBkgColor".into(), Value::String(note_fill));
        vars.insert("noteTextColor".into(), Value::String(fg_hex));
        vars.insert("noteBorderColor".into(), Value::String(border_hex));
        if let Some(font) = theme["fonts"]["text"]
            .as_str()
            .map(str::trim)
            .filter(|f| !f.is_empty() && !f.contains(['\n', '\r']))
        {
            vars.insert("fontFamily".into(), Value::String(font.to_owned()));
        }

        init.insert("theme".into(), Value::String("base".into()));
        init.insert("themeVariables".into(), Value::Object(vars));
    } else if is_dark {
        init.insert("theme".into(), Value::String("dark".into()));
    }

    format!("%%{{init: {}}}%%\n", Value::Object(init))
}

/// Inserts `directive` before the diagram body, preserving any leading YAML
/// frontmatter (`---\n...\n---\n`) so Mermaid parses frontmatter first.
fn prepend_directive(source: &str, directive: &str) -> String {
    let trimmed = source.trim_start_matches('\u{feff}');
    if let Some(rest) = trimmed
        .strip_prefix("---\n")
        .or_else(|| trimmed.strip_prefix("---\r\n"))
    {
        let mut offset = source.len() - rest.len();
        for line in rest.split_inclusive('\n') {
            offset += line.len();
            if line.trim() == "---" {
                let mut out = String::with_capacity(source.len() + directive.len());
                out.push_str(&source[..offset]);
                out.push_str(directive);
                out.push_str(&source[offset..]);
                return out;
            }
        }
    }
    format!("{directive}{source}")
}

impl Plugin for Mermaid {
    fn handle(&mut self, method: &str, request: Value) -> Result<Value, Error> {
        match method {
            "plugin.activate" => Ok(Value::Null),
            "render" => {
                let request: RenderParams = params(request)?;
                Ok(json!({ "svg": render_with_theme(&request.source, &request.theme)? }))
            }
            other => Err(Error::new("not_found", other)),
        }
    }
}

/// Renders a diagram to SVG with an optional `"dark"` mode string.
pub fn render(source: &str, theme: Option<&str>) -> Result<String, Error> {
    let value = match theme {
        Some(mode) => Value::String(mode.to_owned()),
        None => Value::Null,
    };
    render_with_theme(source, &value)
}

/// Renders a diagram to SVG using the client's full theme object or mode string.
pub fn render_with_theme(source: &str, theme: &Value) -> Result<String, Error> {
    let directive = init_directive(theme);
    let source = prepend_directive(source, &directive);
    match Renderer::new().render(RenderRequest::svg(
        &source,
        OperationControl::new(),
        SvgRequest::default(),
    )) {
        Ok(RenderOutput::Svg(Some(svg))) => Ok(svg.svg().to_string()),
        Ok(_) => Err(Error::failed("no diagram")),
        Err(error) => Err(Error::invalid(error.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flowcharts_render_with_text_labels() {
        let svg = render("flowchart LR\n  A[Start] --> B[End]", None).unwrap();
        assert!(svg.starts_with("<svg"));
        assert!(svg.contains("Start"));
        assert!(!svg.contains("foreignObject"));
        assert!(render("not a diagram ((", None).is_err());
    }

    #[test]
    fn the_theme_is_read_as_an_object_or_a_mode() {
        assert!(dark(&json!({ "mode": "dark", "colors": {} })));
        assert!(dark(&json!("dark")));
        assert!(!dark(&json!({ "mode": "light" })));
        assert!(!dark(&Value::Null));
        let mut mermaid = Mermaid;
        let svg = mermaid
            .handle(
                "render",
                json!({ "language": "mermaid", "source": "flowchart LR\n  A --> B", "theme": { "mode": "dark" } }),
            )
            .unwrap();
        assert!(svg["svg"].as_str().unwrap().starts_with("<svg"));
    }

    #[test]
    fn custom_theme_colors_apply_to_rendered_svg_and_preserve_frontmatter() {
        let mut mermaid = Mermaid;
        let custom_dark = mermaid
            .handle(
                "render",
                json!({
                    "language": "mermaid",
                    "source": "---\ntitle: Flow\n---\nflowchart LR\n  A[Start] --> B[End]",
                    "theme": {
                        "mode": "dark",
                        "colors": {
                            "background": "#1e1e2e",
                            "foreground": "#cdd6f4",
                            "muted": "#a6adc8",
                            "accent": "#89b4fa",
                            "border": "#45475a"
                        }
                    }
                }),
            )
            .unwrap()["svg"]
            .as_str()
            .unwrap()
            .to_owned();
        let custom_light = mermaid
            .handle(
                "render",
                json!({
                    "language": "mermaid",
                    "source": "---\ntitle: Flow\n---\nflowchart LR\n  A[Start] --> B[End]",
                    "theme": {
                        "mode": "light",
                        "colors": {
                            "background": "#eff1f5",
                            "foreground": "#4c4f69",
                            "muted": "#6c6f85",
                            "accent": "#1e66f5",
                            "border": "#ccd0da"
                        }
                    }
                }),
            )
            .unwrap()["svg"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(custom_dark.starts_with("<svg"));
        assert!(custom_light.starts_with("<svg"));
        assert_ne!(custom_dark, custom_light);
        assert!(
            custom_dark.contains("#cdd6f4") || custom_dark.contains("rgb(205, 214, 244)"),
            "expected custom dark foreground in SVG: {custom_dark}"
        );
        assert!(
            custom_light.contains("#4c4f69") || custom_light.contains("rgb(76, 79, 105)"),
            "expected custom light foreground in SVG: {custom_light}"
        );
    }
}
