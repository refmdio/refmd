//! In-memory host, font/media asset decoding, MIME detection, and filename helpers.

use std::collections::BTreeMap;
use std::io;

use base64ct::{Base64, Encoding as _};
use refmd_sdk::Error;
use serde_json::Value;
use weavon_core::{Host, is_safe_media_segment};

/// Maximum decoded bytes accepted for a single font or media asset (32 MiB).
pub(crate) const MAX_ASSET_BYTES: usize = 32 << 20;
/// Maximum total decoded bytes across all fonts and media in one request (64 MiB).
pub(crate) const MAX_TOTAL_ASSET_BYTES: usize = 64 << 20;
/// Maximum output bytes returned by an export (32 MiB).
pub(crate) const MAX_OUTPUT_BYTES: usize = 32 << 20;
/// Maximum fallback font faces accepted in a single export request.
const MAX_FALLBACK_FONTS: usize = 64;

/// Strictly in-memory host for `weavon` / `weavon-pdf`: serves only the fonts
/// and virtual stylesheets explicitly provided in the current export request.
/// Never reads OS files, environment variables, or the network.
#[derive(Default)]
pub(crate) struct MemoryHost {
    pub(crate) fonts: BTreeMap<String, Vec<u8>>,
    pub(crate) files: BTreeMap<String, Vec<u8>>,
}

impl Host for MemoryHost {
    fn is_sandboxed(&self) -> bool {
        // Keep `false` so EPUB stylesheets and embedded PDF font loaders can
        // read from our strictly bounded in-memory maps while every OS-level
        // Host method (env, read_dir, etc.) stays unsupported/no-op.
        false
    }

    fn read_file(&mut self, path: &str) -> io::Result<Vec<u8>> {
        self.files
            .get(path)
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("not found: {path}")))
    }

    fn read_font(&mut self, path: &str, max_bytes: usize) -> io::Result<Vec<u8>> {
        let Some(bytes) = self.fonts.get(path) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("font not found: {path}"),
            ));
        };
        if bytes.len() > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                format!("font larger than {max_bytes} bytes"),
            ));
        }
        Ok(bytes.clone())
    }

    fn file_exists(&mut self, path: &str) -> bool {
        self.files.contains_key(path) || self.fonts.contains_key(path)
    }
}

pub(crate) struct ParsedFonts {
    pub(crate) main: Option<String>,
    pub(crate) mono: Option<String>,
    pub(crate) fallbacks: Vec<String>,
    pub(crate) host_fonts: BTreeMap<String, Vec<u8>>,
}

pub(crate) fn parse_fonts(params: &Value, budget: &mut usize) -> Result<ParsedFonts, Error> {
    let mut parsed = ParsedFonts {
        main: None,
        mono: None,
        fallbacks: Vec::new(),
        host_fonts: BTreeMap::new(),
    };
    let fonts_val = &params["fonts"];
    if !fonts_val.is_object() {
        return Ok(parsed);
    }

    let mut add_font = |slot: &Value, prefix: &str| -> Result<Option<String>, Error> {
        if !slot.is_object() {
            return Ok(None);
        }
        let Some(b64) = slot["content"].as_str() else {
            return Ok(None);
        };
        if b64.is_empty() {
            return Ok(None);
        }
        let raw_name = slot["name"].as_str().unwrap_or(prefix);
        let ext = font_extension(raw_name).unwrap_or("ttf");
        let face_suffix = slot["face_index"]
            .as_u64()
            .map(|i| format!("#{i}"))
            .unwrap_or_default();
        let bytes = Base64::decode_vec(b64)
            .map_err(|_| Error::invalid(format!("invalid base64 font data for {raw_name}")))?;
        if bytes.len() > MAX_ASSET_BYTES || bytes.len() > *budget {
            return Err(Error::invalid("font data exceeds size limit"));
        }
        *budget -= bytes.len();
        let virtual_path = format!("{prefix}.{ext}");
        parsed.host_fonts.insert(virtual_path.clone(), bytes);
        Ok(Some(format!("{virtual_path}{face_suffix}")))
    };

    parsed.main = add_font(&fonts_val["main"], "refmd-main")?;
    parsed.mono = add_font(&fonts_val["mono"], "refmd-mono")?;
    if let Some(arr) = fonts_val["fallbacks"].as_array() {
        for (idx, item) in arr.iter().take(MAX_FALLBACK_FONTS).enumerate() {
            if let Some(path) = add_font(item, &format!("refmd-fallback-{idx}"))? {
                parsed.fallbacks.push(path);
            }
        }
    }
    Ok(parsed)
}

fn font_extension(name: &str) -> Option<&'static str> {
    let base = name.split('#').next().unwrap_or(name);
    let ext = base.rsplit_once('.')?.1.to_ascii_lowercase();
    match ext.as_str() {
        "ttf" => Some("ttf"),
        "otf" => Some("otf"),
        "ttc" => Some("ttc"),
        "otc" => Some("otc"),
        _ => None,
    }
}

pub(crate) fn load_media(
    params: &Value,
    budget: &mut usize,
) -> Result<BTreeMap<String, (String, Vec<u8>)>, Error> {
    let mut out = BTreeMap::new();
    let Some(map) = params["media"].as_object() else {
        return Ok(out);
    };
    for (raw_path, val) in map {
        let Some(b64) = val.as_str() else {
            continue;
        };
        if !is_safe_media_path(raw_path) {
            continue;
        }
        let bytes = Base64::decode_vec(b64)
            .map_err(|_| Error::invalid(format!("invalid base64 media for {raw_path}")))?;
        if bytes.len() > MAX_ASSET_BYTES || bytes.len() > *budget {
            return Err(Error::invalid("embedded media exceeds size limit"));
        }
        *budget -= bytes.len();
        let mime = guess_mime(raw_path, &bytes).to_owned();
        out.insert(raw_path.clone(), (mime, bytes));
    }
    Ok(out)
}

fn is_safe_media_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && path.split('/').all(is_safe_media_segment)
}

pub(crate) fn guess_mime(path: &str, bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return "image/png";
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "image/jpeg";
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return "image/gif";
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "image/webp";
    }
    match path
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        Some("avif") => "image/avif",
        _ => "application/octet-stream",
    }
}

pub(crate) fn normalize_media_key(path: &str) -> String {
    let trimmed = path.trim().replace('\\', "/");
    trimmed
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_owned()
}

pub(crate) fn decode_data_uri(url: &str) -> Option<(String, Vec<u8>)> {
    let rest = url.strip_prefix("data:")?;
    let (header, data) = rest.split_once(',')?;
    if !header.ends_with(";base64") {
        return None;
    }
    let mime = header
        .strip_suffix(";base64")
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim();
    let mime = if mime.is_empty() {
        "application/octet-stream"
    } else {
        mime
    };
    let clean: String = data.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = Base64::decode_vec(&clean).ok()?;
    Some((mime.to_owned(), bytes))
}

pub(crate) fn extension_for_mime(mime: &str) -> &'static str {
    match mime.to_ascii_lowercase().as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "image/bmp" => "bmp",
        "image/avif" => "avif",
        "application/pdf" => "pdf",
        _ => "bin",
    }
}

pub(crate) fn stem_of(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let stem = base.rsplit_once('.').map(|(s, _)| s).unwrap_or(base).trim();
    if stem.is_empty() {
        "Imported document".to_owned()
    } else {
        stem.to_owned()
    }
}

pub(crate) fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "document".to_owned()
    } else {
        trimmed.chars().take(180).collect()
    }
}
