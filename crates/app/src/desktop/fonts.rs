//! Desktop system CJK font discovery for PDF export fallback embedding.

use std::path::{Path, PathBuf};

use base64ct::{Base64, Encoding as _};
use serde_json::{Value, json};

/// Maximum single system font file read on Desktop for PDF fallback embedding (24 MiB).
const MAX_DESKTOP_FONT_BYTES: u64 = 24 * 1024 * 1024;

/// Returns base64-encoded CJK fallback font entries when `text` contains
/// characters outside the bundled Latin-Extended-B range.
pub(crate) fn pdf_fallback_fonts(text: &str) -> Vec<Value> {
    if !needs_cjk_fallback(text) {
        return Vec::new();
    }
    find_desktop_cjk_fonts()
}

fn needs_cjk_fallback(text: &str) -> bool {
    text.chars().any(|c| (c as u32) > 0x024F)
}

/// Locates the best available Japanese/CJK vector font installed on the desktop OS.
fn find_desktop_cjk_fonts() -> Vec<Value> {
    let candidates = discover_cjk_font_candidates();
    for (path, face_index) in candidates {
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.len() == 0 || meta.len() > MAX_DESKTOP_FONT_BYTES {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&path) {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "cjk.otf".to_owned());
            let mut entry = json!({
                "name": name,
                "content": Base64::encode_string(&bytes),
            });
            if let Some(idx) = face_index {
                entry["face_index"] = json!(idx);
            }
            return vec![entry];
        }
    }
    Vec::new()
}

/// Returns prioritized `(path, optional_face_index)` candidates for CJK fonts.
fn discover_cjk_font_candidates() -> Vec<(PathBuf, Option<u64>)> {
    // 1. Fast direct paths for common Japanese/CJK system fonts on macOS/Windows/Linux.
    let mut direct: Vec<(PathBuf, Option<u64>)> = Vec::new();
    #[cfg(target_os = "macos")]
    {
        for (p, idx) in [
            ("/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc", Some(0)),
            ("/System/Library/Fonts/Hiragino Sans GB.ttc", Some(0)),
            (
                "/System/Library/Fonts/Supplemental/Hiragino Kaku Gothic ProN W3.ttc",
                Some(0),
            ),
            ("/Library/Fonts/Arial Unicode.ttf", None),
        ] {
            direct.push((PathBuf::from(p), idx));
        }
    }
    #[cfg(target_os = "windows")]
    {
        for (p, idx) in [
            ("C:\\Windows\\Fonts\\BIZ-UDGothicR.ttc", Some(0)),
            ("C:\\Windows\\Fonts\\YuGothR.ttc", Some(0)),
            ("C:\\Windows\\Fonts\\meiryo.ttc", Some(0)),
            ("C:\\Windows\\Fonts\\msgothic.ttc", Some(0)),
        ] {
            direct.push((PathBuf::from(p), idx));
        }
    }
    #[cfg(target_os = "linux")]
    {
        for (p, idx) in [
            ("/usr/share/fonts/noto-cjk/NotoSansCJKjp-Regular.otf", None),
            (
                "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
                Some(0),
            ),
            ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", Some(0)),
            (
                "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
                Some(0),
            ),
            (
                "/usr/share/fonts/google-noto-sans-jp-fonts/NotoSansJP-Regular.otf",
                None,
            ),
            ("/usr/share/fonts/TTF/NotoSansJP-Regular.ttf", None),
            ("/usr/share/fonts/OTF/IPAexGothic.ttf", None),
            ("/usr/share/fonts/ipa-ex-gothic/ipaexg.ttf", None),
            ("/usr/share/fonts/opentype/ipafont-gothic/ipag.ttf", None),
            (
                "/usr/share/fonts/truetype/takao-gothic/TakaoPGothic.ttf",
                None,
            ),
            ("/usr/share/fonts/droid/DroidSansFallbackFull.ttf", None),
        ] {
            direct.push((PathBuf::from(p), idx));
        }
    }

    let mut out: Vec<(PathBuf, Option<u64>)> =
        direct.into_iter().filter(|(p, _)| p.is_file()).collect();

    // 2. Bounded scan of OS font directories for any Japanese/CJK font by filename priority.
    let mut roots: Vec<PathBuf> = Vec::new();
    #[cfg(target_os = "linux")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            roots.push(PathBuf::from(home).join(".local/share/fonts"));
        }
        roots.push(PathBuf::from("/usr/share/fonts"));
        roots.push(PathBuf::from("/usr/local/share/fonts"));
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            roots.push(PathBuf::from(home).join("Library/Fonts"));
        }
        roots.push(PathBuf::from("/Library/Fonts"));
        roots.push(PathBuf::from("/System/Library/Fonts"));
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(windir) = std::env::var_os("WINDIR") {
            roots.push(PathBuf::from(windir).join("Fonts"));
        } else {
            roots.push(PathBuf::from("C:\\Windows\\Fonts"));
        }
    }

    let mut ranked: Vec<(u8, PathBuf, Option<u64>)> = Vec::new();
    let mut visited = 0usize;
    for root in roots {
        scan_font_dir(&root, 0, &mut visited, &mut ranked);
    }
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    for (_, path, idx) in ranked {
        if !out.iter().any(|(existing, _)| existing == &path) {
            out.push((path, idx));
        }
    }
    out
}

fn scan_font_dir(
    dir: &Path,
    depth: usize,
    visited: &mut usize,
    out: &mut Vec<(u8, PathBuf, Option<u64>)>,
) {
    const MAX_VISITED: usize = 2048;
    if depth > 4 || *visited >= MAX_VISITED {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if *visited >= MAX_VISITED {
            return;
        }
        *visited += 1;
        let path = entry.path();
        if path.is_dir() {
            scan_font_dir(&path, depth + 1, visited, out);
            continue;
        }
        let Some(ext) = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
        else {
            continue;
        };
        if !matches!(ext.as_str(), "ttf" | "otf" | "ttc" | "otc") {
            continue;
        }
        let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.to_ascii_lowercase())
        else {
            continue;
        };
        if let Some(rank) = cjk_font_rank(&name) {
            let idx = matches!(ext.as_str(), "ttc" | "otc").then_some(0);
            out.push((rank, path, idx));
        }
    }
}

fn cjk_font_rank(lower_filename: &str) -> Option<u8> {
    let is_regular_weight = !lower_filename.contains("bold")
        && !lower_filename.contains("black")
        && !lower_filename.contains("heavy")
        && !lower_filename.contains("thin")
        && !lower_filename.contains("light")
        && !lower_filename.contains("medium")
        && !lower_filename.contains("serif");
    let penalty = if is_regular_weight { 0 } else { 20 };

    if lower_filename.contains("notosansjp") || lower_filename.contains("notosanscjkjp") {
        return Some(1 + penalty);
    }
    if lower_filename.contains("sourcehansansjp") || lower_filename.contains("biz-udgothic") {
        return Some(2 + penalty);
    }
    if lower_filename.contains("hiragino") || lower_filename.contains("ヒラギノ") {
        return Some(3 + penalty);
    }
    if lower_filename.contains("yugoth") || lower_filename.contains("meiryo") {
        return Some(4 + penalty);
    }
    if lower_filename.contains("ipaexg")
        || lower_filename.contains("ipag")
        || lower_filename.contains("takaopgothic")
        || lower_filename.contains("vlgothic")
    {
        return Some(5 + penalty);
    }
    if lower_filename.contains("notosanscjk") || lower_filename.contains("sourcehansans") {
        return Some(6 + penalty);
    }
    if lower_filename.contains("droidsansfallback") || lower_filename.contains("unifont") {
        return Some(10 + penalty);
    }
    None
}
