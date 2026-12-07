//! The official Mermaid renderer: turns ```mermaid code blocks into SVG with
//! Merman (docs/plugins.md, section 6.3). It needs no capability: the block's
//! source is its only input.

use merman::{OperationControl, RenderOutput, RenderRequest, Renderer, SvgRequest};
use refmd_plugin_sdk::{Error, Plugin, params};
use serde::Deserialize;
use serde_json::{Value, json};

refmd_plugin_sdk::manifest!(
    r#"{"id":"org.refmd.mermaid","name":{"en":"Mermaid","ja":"Mermaid"},"version":"0.1.0","publisher":"RefMD","description":{"en":"Renders Mermaid diagrams.","ja":"Mermaid の図を描画します。"},"format":1,"contributes":{"renderers":[{"language":"mermaid"}]}}"#
);

refmd_plugin_sdk::plugin!(crate::Mermaid);

/// Labels as SVG text, which every SVG renderer draws, rather than HTML in
/// `foreignObject`, which the client removes.
const SVG_TEXT: &str =
    "%%{init: {\"htmlLabels\": false, \"flowchart\": {\"htmlLabels\": false}}}%%\n";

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

impl Plugin for Mermaid {
    fn handle(&mut self, method: &str, request: Value) -> Result<Value, Error> {
        match method {
            "plugin.activate" => Ok(Value::Null),
            "render" => {
                let request: RenderParams = params(request)?;
                let theme = dark(&request.theme).then_some("dark");
                Ok(json!({ "svg": render(&request.source, theme)? }))
            }
            other => Err(Error::new("not_found", other)),
        }
    }
}

/// Renders a diagram to SVG.
pub fn render(source: &str, theme: Option<&str>) -> Result<String, Error> {
    let theme = match theme {
        Some("dark") => "%%{init: {\"theme\": \"dark\"}}%%\n",
        _ => "",
    };
    let source = format!("{SVG_TEXT}{theme}{source}");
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
}
