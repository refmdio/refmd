//! Official document converter plugin powered by `weavon` (Pure Safe Rust,
//! WebAssembly sandboxed). Exports single Markdown documents to HTML, PDF
//! (with Unicode/CJK font embedding and RefMD theme styling), DOCX, EPUB,
//! LaTeX, Typst, ODT, reStructuredText, and plain text, and imports
//! non-Markdown formats back into Markdown.

mod assets;
mod export;
mod import;
mod pdf_bg;
mod theme;

#[cfg(test)]
mod tests;

use refmd_sdk::{Error, Plugin};
use serde_json::Value;

#[derive(Default)]
pub struct Converter;

impl Plugin for Converter {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        let result = match method {
            "plugin.activate" | "plugin.deactivate" => Ok(Value::Null),
            "process.export" => export::handle_export(&params),
            "process.import" => import::handle_import(&params),
            _ => Err(Error::new("not_found", format!("unknown method: {method}"))),
        };
        if let Err(err) = &result {
            let processor = params["processor"].as_str().unwrap_or("-");
            refmd_sdk::log!(
                "[converter] {method} ({processor}) failed ({}): {}",
                err.code,
                err.message
            );
        }
        result
    }
}

refmd_sdk::manifest!(include_str!("../manifest.json"));

refmd_sdk::locales! {
    "en" => include_str!("../locales/en.json"),
    "ja" => include_str!("../locales/ja.json"),
    "de" => include_str!("../locales/de.json"),
    "fr" => include_str!("../locales/fr.json"),
    "ko" => include_str!("../locales/ko.json"),
    "zh-CN" => include_str!("../locales/zh-CN.json"),
}
refmd_sdk::plugin!(crate::Converter);
