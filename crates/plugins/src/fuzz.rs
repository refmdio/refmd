//! Single-source fuzz harnesses and unified security oracles for `refmd-plugins`.

use quick_xml::Reader;
use quick_xml::events::Event;

use crate::browser::{limit_memory, redirected_away};
use crate::capability::Capability;
use crate::catalog::{
    is_newer_version, parse_catalog, verify_p384_signature, verify_plugin_package, verify_sha384,
};
use crate::manifest::Manifest;
use crate::pack::inspect_module;
use crate::sanitize::{decode_data_url, raster_size, sanitize_svg, svg_dimensions};

const FORBIDDEN_ELEMENTS: &[&str] = &[
    "script",
    "iframe",
    "object",
    "embed",
    "foreignobject",
    "audio",
    "video",
    "handler",
    "listener",
    "animate",
    "animatetransform",
    "animatemotion",
    "animatecolor",
    "set",
    "discard",
    "feimage",
    "feconvolvematrix",
    "fedisplacementmap",
];

fn strip_cdata_sections(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("<![CDATA[") {
        out.push_str(&rest[..start]);
        rest = &rest[start + 9..];
        if let Some(end) = rest.find("]]>") {
            rest = &rest[end + 3..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn compact_ascii_lower(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn is_allowed_embedded_raster_uri(compact_lower: &str) -> bool {
    compact_lower.starts_with("data:image/png;")
        || compact_lower.starts_with("data:image/jpeg;")
        || compact_lower.starts_with("data:image/gif;")
        || compact_lower.starts_with("data:image/webp;")
}

/// Strictest superset security oracle for [`sanitize_svg`] output:
/// 1. Idempotency: re-sanitizing `clean` succeeds and returns the exact same string.
/// 2. Zero forbidden XML constructs outside CDATA (`<script`, `<iframe`, `<object`,
///    `<embed`, `<foreignobject`, `<!doctype`, `<!entity`, `<?`, etc.).
/// 3. Zero forbidden elements, zero `on*` event handler attributes (any namespace),
///    and zero `javascript:`, `vbscript:`, or dangerous `data:` URI bypasses in
///    normalized/whitespace-obfuscated `href`/`src` attributes.
pub fn assert_svg_safe(clean: &str) {
    // 1. Idempotency.
    let second = sanitize_svg(clean).expect("sanitized SVG must re-sanitize cleanly");
    assert_eq!(
        second, clean,
        "sanitize_svg must be idempotent on sanitized output"
    );

    // 2. Raw string check outside CDATA sections.
    let without_cdata = strip_cdata_sections(clean);
    let lower = without_cdata.to_ascii_lowercase();
    for forbidden in [
        "<script",
        "<iframe",
        "<object",
        "<embed",
        "<foreignobject",
        "<audio",
        "<video",
        "<handler",
        "<listener",
        "<!doctype",
        "<!entity",
        "<?",
    ] {
        assert!(
            !lower.contains(forbidden),
            "sanitized SVG still contains forbidden token {forbidden}: {clean}"
        );
    }

    // 3. Structural XML event & attribute verification.
    let mut reader = Reader::from_str(clean);
    loop {
        match reader
            .read_event()
            .expect("sanitized SVG must parse as valid XML")
        {
            Event::Eof => break,
            Event::DocType(_) | Event::PI(_) | Event::Decl(_) => {
                panic!("sanitized SVG contained forbidden XML declaration/PI/DOCTYPE: {clean}");
            }
            Event::Start(tag) | Event::Empty(tag) => {
                let local_elem = tag.local_name().as_ref().to_ascii_lowercase();
                assert!(
                    !FORBIDDEN_ELEMENTS.contains(&local_elem.as_str()),
                    "sanitized SVG contained forbidden element <{local_elem}>: {clean}"
                );
                for attr in tag.attributes() {
                    let attr = attr.expect("sanitized SVG attribute must be valid");
                    let local_attr = attr.key.local_name().as_ref().to_ascii_lowercase();
                    assert!(
                        !local_attr.starts_with("on"),
                        "sanitized SVG contained event handler attribute {local_attr}: {clean}"
                    );
                    let val = attr
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .expect("sanitized SVG attribute value must normalize");
                    let compact = compact_ascii_lower(&val);
                    if local_attr == "href" || local_attr == "src" {
                        assert!(
                            !compact.starts_with("javascript:"),
                            "sanitized SVG contained javascript: URI in {local_attr}: {clean}"
                        );
                        assert!(
                            !compact.starts_with("vbscript:"),
                            "sanitized SVG contained vbscript: URI in {local_attr}: {clean}"
                        );
                        if compact.starts_with("data:") {
                            assert!(
                                local_elem == "image" && is_allowed_embedded_raster_uri(&compact),
                                "sanitized SVG contained disallowed data: URI on <{local_elem} {local_attr}>: {clean}"
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// Fuzzes SVG sanitization + security oracle, dimension parsing, and data URLs.
pub fn fuzz_svg(svg: &str) {
    if let Ok(clean) = sanitize_svg(svg) {
        assert_svg_safe(&clean);
    }
    let _ = svg_dimensions(svg);
    let _ = decode_data_url(svg);
}

/// Fuzzes raster header dimension sniffing (PNG/JPEG/GIF/WebP).
pub fn fuzz_raster(bytes: &[u8]) {
    let _ = raster_size(bytes);
}

/// Fuzzes WASM custom-section inspector, manifest extraction, and memory limiter.
pub fn fuzz_wasm_module(bytes: &[u8]) {
    let _ = inspect_module(bytes);
    let _ = Manifest::from_module(bytes);
    let _ = limit_memory(bytes);
}

/// Fuzzes plugin manifest JSON and signed catalog JSON parsers.
pub fn fuzz_manifest_and_catalog(bytes: &[u8]) {
    let _ = Manifest::from_json(bytes);
    if let Ok(json) = std::str::from_utf8(bytes) {
        let _ = parse_catalog(json);
    }
}

/// Fuzzes browser redirect checks and plugin capability URL/origin parsers.
pub fn fuzz_browser_and_capability(text: &str) {
    let (req, final_url) = text.split_once('\0').unwrap_or((text, text));
    let _ = redirected_away(req, final_url);
    let _ = Capability::network_for(req);
    let _ = Capability::user_origin(req);
}

/// Fuzzes catalog SHA-384, P-384 signature, semver comparison, and package verification.
pub fn fuzz_catalog_crypto(text: &str) {
    let parts: Vec<&str> = text.splitn(3, '\0').collect();
    let a = parts.first().copied().unwrap_or_default();
    let b = parts.get(1).copied().unwrap_or_default();
    let c = parts.get(2).copied().unwrap_or_default();
    let _ = verify_sha384(a.as_bytes(), b);
    let _ = verify_p384_signature(a.as_bytes(), b, c);
    let _ = is_newer_version(a, b);
    if let Ok(cat) = parse_catalog(a)
        && let Some(entry) = cat.plugins.first()
    {
        let _ = verify_plugin_package(b.as_bytes(), entry, (!c.is_empty()).then_some(c));
    }
}
