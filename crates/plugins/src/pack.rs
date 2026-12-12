//! Language-agnostic WebAssembly plugin packer.
//!
//! Embeds RefMD's custom sections (`refmd-plugin`, `refmd-templates`,
//! `refmd-style`, `refmd-locales`) into any WebAssembly core module (built by
//! Rust, Go, TypeScript/QuickJS, Zig, C/C++, Lua, etc.) while replacing any
//! pre-existing `refmd-*` custom sections and validating the output with
//! [`crate::manifest::Manifest::from_module`].

use std::collections::BTreeMap;

use wasmparser::{Parser, Payload};

use crate::PluginError;
use crate::manifest::Manifest;

const REFMD_SECTIONS: [&str; 5] = [
    "refmd-plugin",
    "refmd-templates",
    "refmd-style",
    "refmd-locales",
    "refmd-script",
];

/// Inputs packed into a WebAssembly core module as RefMD custom sections.
#[derive(Clone, Debug)]
pub struct PackInput {
    /// Raw UTF-8 JSON of `manifest.json`.
    pub manifest_json: String,
    /// Optional map of template name -> HTML template source.
    pub templates: BTreeMap<String, String>,
    /// Optional plugin CSS stylesheet.
    pub style: Option<String>,
    /// Optional map of BCP-47 language tag -> JSON object of message key -> text.
    pub locales: BTreeMap<String, serde_json::Value>,
    /// Optional embedded script source (`refmd-script`) for script-engine runtimes.
    pub script: Option<String>,
}

/// Packs `input` into `wasm_bytes` as standard WebAssembly custom sections and
/// validates the resulting plugin module.
pub fn pack_module(wasm_bytes: &[u8], input: &PackInput) -> Result<Vec<u8>, PluginError> {
    if wasm_bytes.len() < 8 || &wasm_bytes[..4] != b"\0asm" {
        return Err(PluginError::invalid("input is not a WebAssembly module"));
    }

    // Collect byte ranges of existing `refmd-*` custom sections to strip before
    // appending the newly packed sections so repacking is idempotent.
    let mut strip_ranges: Vec<std::ops::Range<usize>> = Vec::new();
    for payload in Parser::new(0).parse_all(wasm_bytes) {
        let payload = payload.map_err(|e| PluginError::invalid(format!("invalid wasm: {e}")))?;
        if let Payload::CustomSection(section) = payload
            && REFMD_SECTIONS.contains(&section.name())
        {
            // Walk back from `section.range().start` (payload start) to the
            // section header byte `0x00` + LEB128 section size.
            if let (Ok(start), Ok(end)) = (
                usize::try_from(section.range().start),
                usize::try_from(section.range().end),
            ) && let Some(full_range) = find_custom_section_bounds(wasm_bytes, start, end)
            {
                strip_ranges.push(full_range);
            }
        }
    }

    let mut out = Vec::with_capacity(wasm_bytes.len() + input.manifest_json.len() + 1024);
    let mut cursor = 0usize;
    for range in strip_ranges {
        if range.start >= cursor && range.end <= wasm_bytes.len() {
            out.extend_from_slice(&wasm_bytes[cursor..range.start]);
            cursor = range.end;
        }
    }
    out.extend_from_slice(&wasm_bytes[cursor..]);

    append_custom_section(&mut out, "refmd-plugin", input.manifest_json.as_bytes());
    if !input.templates.is_empty() {
        let json = serde_json::to_vec(&input.templates)
            .map_err(|e| PluginError::invalid(format!("templates JSON error: {e}")))?;
        append_custom_section(&mut out, "refmd-templates", &json);
    }
    if let Some(style) = &input.style
        && !style.is_empty()
    {
        append_custom_section(&mut out, "refmd-style", style.as_bytes());
    }
    if !input.locales.is_empty() {
        let json = serde_json::to_vec(&input.locales)
            .map_err(|e| PluginError::invalid(format!("locales JSON error: {e}")))?;
        append_custom_section(&mut out, "refmd-locales", &json);
    }
    if let Some(script) = &input.script
        && !script.is_empty()
    {
        append_custom_section(&mut out, "refmd-script", script.as_bytes());
    }

    // Validate the packed module through the exact same parser RefMD clients use.
    let _ = Manifest::from_module(&out)?;
    Ok(out)
}

/// Summary of imports and exports found in a WebAssembly plugin module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleInspection {
    pub import_modules: Vec<String>,
    pub uses_micro_wasi: bool,
    pub has_reactor_initialize: bool,
    pub has_script: bool,
}

/// Inspects a WebAssembly core module's import modules and reactor exports.
pub fn inspect_module(wasm_bytes: &[u8]) -> Result<ModuleInspection, PluginError> {
    let mut import_modules = std::collections::BTreeSet::new();
    let mut has_reactor_initialize = false;
    let mut has_script = false;
    for payload in Parser::new(0).parse_all(wasm_bytes) {
        let payload = payload.map_err(|e| PluginError::invalid(format!("invalid wasm: {e}")))?;
        match payload {
            Payload::CustomSection(section) => {
                if section.name() == "refmd-script" {
                    has_script = true;
                }
            }
            Payload::ImportSection(reader) => {
                for group in reader {
                    let group =
                        group.map_err(|e| PluginError::invalid(format!("invalid imports: {e}")))?;
                    for imp in group {
                        let (_, imp) =
                            imp.map_err(|e| PluginError::invalid(format!("invalid import: {e}")))?;
                        import_modules.insert(imp.module.to_owned());
                    }
                }
            }
            Payload::ExportSection(reader) => {
                for exp in reader {
                    let exp =
                        exp.map_err(|e| PluginError::invalid(format!("invalid export: {e}")))?;
                    if exp.name == "_initialize" {
                        has_reactor_initialize = true;
                    }
                }
            }
            _ => {}
        }
    }
    let uses_micro_wasi = import_modules.contains("wasi_snapshot_preview1");
    Ok(ModuleInspection {
        import_modules: import_modules.into_iter().collect(),
        uses_micro_wasi,
        has_reactor_initialize,
        has_script,
    })
}

/// Finds the full `[section_id_byte .. payload_end]` range of a custom section
/// given its payload start/end offsets.
fn find_custom_section_bounds(
    wasm: &[u8],
    payload_start: usize,
    payload_end: usize,
) -> Option<std::ops::Range<usize>> {
    // Walk sections from byte 8 to match `payload_end` exactly (avoids any
    // ambiguity in backward LEB128 scanning).
    let mut pos = 8usize;
    while pos < wasm.len() {
        let section_start = pos;
        let id = wasm[pos];
        pos += 1;
        let size = read_leb_u32(wasm, &mut pos)? as usize;
        let body_start = pos;
        let body_end = body_start.checked_add(size)?;
        if body_end > wasm.len() {
            return None;
        }
        if id == 0
            && body_end == payload_end
            && payload_start >= body_start
            && payload_start <= body_end
        {
            return Some(section_start..body_end);
        }
        pos = body_end;
    }
    None
}

fn read_leb_u32(bytes: &[u8], pos: &mut usize) -> Option<u32> {
    let mut value = 0u32;
    let mut shift = 0u32;
    for _ in 0..5 {
        let byte = *bytes.get(*pos)?;
        *pos += 1;
        value |= u32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
    }
    None
}

fn write_leb_u32(out: &mut Vec<u8>, mut value: u32) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn append_custom_section(out: &mut Vec<u8>, name: &str, data: &[u8]) {
    let mut name_len_buf = Vec::new();
    write_leb_u32(&mut name_len_buf, name.len() as u32);
    let payload_len = name_len_buf.len() + name.len() + data.len();
    out.push(0x00); // Custom section ID
    write_leb_u32(out, payload_len as u32);
    out.extend_from_slice(&name_len_buf);
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(data);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_and_repacks_custom_sections_idempotently() {
        let bare = wat::parse_str(
            r#"(module
                (memory (export "memory") 1)
                (func (export "refmd_alloc") (param i32) (result i32) i32.const 0)
                (func (export "refmd_dealloc") (param i32 i32))
                (func (export "refmd_handle") (param i32 i32) (result i64) i64.const 0)
            )"#,
        )
        .unwrap();
        let mut templates = BTreeMap::new();
        templates.insert("main".into(), "<div>{{title}}</div>".into());
        let mut locales = BTreeMap::new();
        locales.insert("ja".into(), serde_json::json!({ "title": "こんにちは" }));
        let input = PackInput {
            manifest_json: serde_json::json!({
                "id": "com.example.hello",
                "name": "Hello",
                "version": "0.1.0",
                "publisher": "Example",
                "description": "Test plugin",
                "format": 1
            })
            .to_string(),
            templates,
            style: Some(".box { color: red; }".into()),
            locales,
            script: Some("globalThis.__refmd_handle = () => null;".into()),
        };
        let packed1 = pack_module(&bare, &input).expect("pack 1");
        let manifest1 = Manifest::from_module(&packed1).expect("parse 1");
        assert_eq!(manifest1.id, "com.example.hello");
        assert_eq!(
            manifest1.templates.get("main").map(String::as_str),
            Some("<div>{{title}}</div>")
        );
        assert_eq!(manifest1.style.as_deref(), Some(".box { color: red; }"));
        assert_eq!(
            manifest1.script.as_deref(),
            Some("globalThis.__refmd_handle = () => null;")
        );
        assert!(inspect_module(&packed1).expect("inspect").has_script);

        // Repacking with updated version replaces the old custom section cleanly.
        let mut input2 = input;
        input2.manifest_json = serde_json::json!({
            "id": "com.example.hello",
            "name": "Hello v2",
            "version": "0.2.0",
            "publisher": "Example",
            "description": "Updated",
            "format": 1
        })
        .to_string();
        let packed2 = pack_module(&packed1, &input2).expect("pack 2");
        let manifest2 = Manifest::from_module(&packed2).expect("parse 2");
        assert_eq!(manifest2.version, "0.2.0");
        assert!(
            packed2.len() <= packed1.len() + 32,
            "old section was stripped"
        );
    }
}
