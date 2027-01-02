//! Desktop system CJK font discovery for PDF export fallback embedding.

use std::path::{Path, PathBuf};

use base64ct::{Base64, Encoding as _};
use serde_json::{Value, json};

/// Maximum single system font file read on Desktop for PDF fallback embedding (24 MiB).
const MAX_DESKTOP_FONT_BYTES: u64 = 24 * 1024 * 1024;

/// Preferred CJK script for selecting a desktop PDF fallback font.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CjkScript {
    Japanese,
    Korean,
    SimplifiedChinese,
}

/// Returns base64-encoded CJK fallback font entries when `text` contains
/// characters outside the bundled Latin-Extended-B range.
pub(crate) fn pdf_fallback_fonts(text: &str) -> Vec<Value> {
    if !needs_cjk_fallback(text) {
        return Vec::new();
    }
    let script = detect_cjk_script(text, crate::i18n::current().tag());
    find_desktop_cjk_fonts(script)
}

fn needs_cjk_fallback(text: &str) -> bool {
    text.chars().any(|c| (c as u32) > 0x024F)
}

fn detect_cjk_script(text: &str, locale_tag: &str) -> CjkScript {
    let has_hangul = text.chars().any(|c| {
        matches!(
            c as u32,
            0xAC00..=0xD7A3 | 0x1100..=0x11FF | 0x3130..=0x318F
        )
    });
    if has_hangul {
        return CjkScript::Korean;
    }
    let has_kana = text
        .chars()
        .any(|c| matches!(c as u32, 0x3040..=0x30FF | 0x31F0..=0x31FF));
    if has_kana {
        return CjkScript::Japanese;
    }
    match locale_tag {
        "ko" => CjkScript::Korean,
        "zh-CN" => CjkScript::SimplifiedChinese,
        _ => CjkScript::Japanese,
    }
}

/// Locates the best available CJK vector font installed on the desktop OS for `script`.
fn find_desktop_cjk_fonts(script: CjkScript) -> Vec<Value> {
    let candidates = discover_cjk_font_candidates(script);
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

/// Standard TTC face index inside pan-CJK `NotoSansCJK-Regular.ttc`:
/// 0 = JP, 1 = KR, 2 = SC.
fn noto_cjk_ttc_index(script: CjkScript) -> u64 {
    match script {
        CjkScript::Japanese => 0,
        CjkScript::Korean => 1,
        CjkScript::SimplifiedChinese => 2,
    }
}

/// Returns prioritized `(path, optional_face_index)` candidates for CJK fonts.
fn discover_cjk_font_candidates(script: CjkScript) -> Vec<(PathBuf, Option<u64>)> {
    // 1. Fast direct paths for common CJK system fonts on macOS/Windows/Linux.
    let mut direct: Vec<(PathBuf, Option<u64>)> = Vec::new();
    #[cfg(target_os = "macos")]
    {
        let ordered: &[(&str, Option<u64>)] = match script {
            CjkScript::Korean => &[
                ("/System/Library/Fonts/AppleSDGothicNeo.ttc", Some(0)),
                ("/Library/Fonts/Arial Unicode.ttf", None),
                ("/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc", Some(0)),
            ],
            CjkScript::SimplifiedChinese => &[
                ("/System/Library/Fonts/PingFang.ttc", Some(0)),
                ("/System/Library/Fonts/STHeiti Light.ttc", Some(0)),
                ("/System/Library/Fonts/Hiragino Sans GB.ttc", Some(0)),
                ("/Library/Fonts/Arial Unicode.ttf", None),
            ],
            CjkScript::Japanese => &[
                ("/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc", Some(0)),
                ("/System/Library/Fonts/Hiragino Sans GB.ttc", Some(0)),
                (
                    "/System/Library/Fonts/Supplemental/Hiragino Kaku Gothic ProN W3.ttc",
                    Some(0),
                ),
                ("/Library/Fonts/Arial Unicode.ttf", None),
            ],
        };
        for &(p, idx) in ordered {
            direct.push((PathBuf::from(p), idx));
        }
    }
    #[cfg(target_os = "windows")]
    {
        let ordered: &[(&str, Option<u64>)] = match script {
            CjkScript::Korean => &[
                ("C:\\Windows\\Fonts\\malgun.ttf", None),
                ("C:\\Windows\\Fonts\\gulim.ttc", Some(0)),
                ("C:\\Windows\\Fonts\\BIZ-UDGothicR.ttc", Some(0)),
            ],
            CjkScript::SimplifiedChinese => &[
                ("C:\\Windows\\Fonts\\msyh.ttc", Some(0)),
                ("C:\\Windows\\Fonts\\simhei.ttf", None),
                ("C:\\Windows\\Fonts\\simsun.ttc", Some(0)),
            ],
            CjkScript::Japanese => &[
                ("C:\\Windows\\Fonts\\BIZ-UDGothicR.ttc", Some(0)),
                ("C:\\Windows\\Fonts\\YuGothR.ttc", Some(0)),
                ("C:\\Windows\\Fonts\\meiryo.ttc", Some(0)),
                ("C:\\Windows\\Fonts\\msgothic.ttc", Some(0)),
            ],
        };
        for &(p, idx) in ordered {
            direct.push((PathBuf::from(p), idx));
        }
    }
    #[cfg(target_os = "linux")]
    {
        let ttc_idx = Some(noto_cjk_ttc_index(script));
        let script_specific: &[(&str, Option<u64>)] = match script {
            CjkScript::Korean => &[
                ("/usr/share/fonts/noto-cjk/NotoSansCJKkr-Regular.otf", None),
                (
                    "/usr/share/fonts/google-noto-sans-kr-fonts/NotoSansKR-Regular.otf",
                    None,
                ),
                ("/usr/share/fonts/TTF/NotoSansKR-Regular.ttf", None),
                ("/usr/share/fonts/truetype/nanum/NanumGothic.ttf", None),
                ("/usr/share/fonts/nanum/NanumGothic.ttf", None),
            ],
            CjkScript::SimplifiedChinese => &[
                ("/usr/share/fonts/noto-cjk/NotoSansCJKsc-Regular.otf", None),
                (
                    "/usr/share/fonts/google-noto-sans-sc-fonts/NotoSansSC-Regular.otf",
                    None,
                ),
                ("/usr/share/fonts/TTF/NotoSansSC-Regular.ttf", None),
                (
                    "/usr/share/fonts/wenquanyi/wqy-zenhei/wqy-zenhei.ttc",
                    Some(0),
                ),
                ("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc", Some(0)),
                ("/usr/share/fonts/truetype/wqy/wqy-microhei.ttc", Some(0)),
            ],
            CjkScript::Japanese => &[
                ("/usr/share/fonts/noto-cjk/NotoSansCJKjp-Regular.otf", None),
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
            ],
        };
        for &(p, idx) in script_specific {
            direct.push((PathBuf::from(p), idx));
        }
        for (p, idx) in [
            (
                "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
                ttc_idx,
            ),
            ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", ttc_idx),
            (
                "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
                ttc_idx,
            ),
            ("/usr/share/fonts/droid/DroidSansFallbackFull.ttf", None),
        ] {
            direct.push((PathBuf::from(p), idx));
        }
    }

    let mut out: Vec<(PathBuf, Option<u64>)> =
        direct.into_iter().filter(|(p, _)| p.is_file()).collect();

    // 2. Bounded scan of OS font directories for any CJK font by filename priority.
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
        scan_font_dir(&root, script, 0, &mut visited, &mut ranked);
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
    script: CjkScript,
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
            scan_font_dir(&path, script, depth + 1, visited, out);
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
        if let Some(rank) = cjk_font_rank(&name, script) {
            let idx = if matches!(ext.as_str(), "ttc" | "otc") {
                if name.contains("notosanscjk") || name.contains("sourcehansans") {
                    Some(noto_cjk_ttc_index(script))
                } else {
                    Some(0)
                }
            } else {
                None
            };
            out.push((rank, path, idx));
        }
    }
}

fn cjk_font_rank(lower_filename: &str, script: CjkScript) -> Option<u8> {
    let is_regular_weight = !lower_filename.contains("bold")
        && !lower_filename.contains("black")
        && !lower_filename.contains("heavy")
        && !lower_filename.contains("thin")
        && !lower_filename.contains("light")
        && !lower_filename.contains("medium")
        && !lower_filename.contains("serif");
    let penalty = if is_regular_weight { 0 } else { 20 };

    match script {
        CjkScript::Korean => {
            if lower_filename.contains("notosanskr") || lower_filename.contains("notosanscjkkr") {
                return Some(1 + penalty);
            }
            if lower_filename.contains("sourcehansanskr")
                || lower_filename.contains("applesdgothicneo")
                || lower_filename.contains("malgun")
            {
                return Some(2 + penalty);
            }
            if lower_filename.contains("nanumgothic") || lower_filename.contains("gulim") {
                return Some(3 + penalty);
            }
        }
        CjkScript::SimplifiedChinese => {
            if lower_filename.contains("notosanssc") || lower_filename.contains("notosanscjksc") {
                return Some(1 + penalty);
            }
            if lower_filename.contains("sourcehansanssc")
                || lower_filename.contains("pingfang")
                || lower_filename.contains("msyh")
            {
                return Some(2 + penalty);
            }
            if lower_filename.contains("wqy")
                || lower_filename.contains("stheiti")
                || lower_filename.contains("simhei")
                || lower_filename.contains("simsun")
            {
                return Some(3 + penalty);
            }
        }
        CjkScript::Japanese => {
            if lower_filename.contains("notosansjp") || lower_filename.contains("notosanscjkjp") {
                return Some(1 + penalty);
            }
            if lower_filename.contains("sourcehansansjp") || lower_filename.contains("biz-udgothic")
            {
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
        }
    }

    if lower_filename.contains("notosanscjk") || lower_filename.contains("sourcehansans") {
        return Some(6 + penalty);
    }
    if lower_filename.contains("droidsansfallback") || lower_filename.contains("unifont") {
        return Some(10 + penalty);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{CjkScript, cjk_font_rank, detect_cjk_script};

    #[test]
    fn detects_cjk_script_from_text_and_locale() {
        assert_eq!(detect_cjk_script("안녕하세요", "en"), CjkScript::Korean);
        assert_eq!(detect_cjk_script("こんにちは", "ko"), CjkScript::Japanese);
        assert_eq!(
            detect_cjk_script("简体中文文档", "zh-CN"),
            CjkScript::SimplifiedChinese
        );
        assert_eq!(detect_cjk_script("漢字", "ko"), CjkScript::Korean);
        assert_eq!(detect_cjk_script("漢字", "ja"), CjkScript::Japanese);
    }

    #[test]
    fn ranks_script_matching_fonts_first() {
        assert!(
            cjk_font_rank("notosanskr-regular.otf", CjkScript::Korean)
                < cjk_font_rank("notosanscjk-regular.ttc", CjkScript::Korean)
        );
        assert_eq!(
            cjk_font_rank("notosansjp-regular.otf", CjkScript::Korean),
            None
        );
        assert!(
            cjk_font_rank("notosanssc-regular.otf", CjkScript::SimplifiedChinese)
                < cjk_font_rank("notosanscjk-regular.ttc", CjkScript::SimplifiedChinese)
        );
        assert!(
            cjk_font_rank("notosansjp-regular.otf", CjkScript::Japanese)
                < cjk_font_rank("notosanscjk-regular.ttc", CjkScript::Japanese)
        );
    }
}
