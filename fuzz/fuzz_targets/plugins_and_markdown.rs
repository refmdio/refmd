#![no_main]

use std::collections::BTreeMap;

use libfuzzer_sys::fuzz_target;
use refmd_markdown::{front_matter, media, outline, references};
use refmd_model::{fuzzy, theme_package, util};
use refmd_plugins::{browser, capability::Capability, catalog, manifest::Manifest, pack, sanitize};

fn assert_svg_invariants(clean: &str) {
    // Re-sanitizing already sanitized SVG must succeed.
    assert!(sanitize::sanitize_svg(clean).is_ok());

    if !clean.contains("<![CDATA[") {
        let lower = clean.to_ascii_lowercase();
        for forbidden in [
            "<script",
            "<foreignobject",
            "<iframe",
            "<object",
            "<embed",
            "<audio",
            "<video",
            "<handler",
            "<listener",
            "<!doctype",
            "<?",
        ] {
            assert!(
                !lower.contains(forbidden),
                "sanitized SVG still contains forbidden token {forbidden}"
            );
        }
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((&mode, payload)) = data.split_first() else {
        return;
    };

    match mode % 13 {
        // Plugin SVG sanitizer + security invariants + dimension/data-URL parsers.
        0 => {
            if let Ok(svg) = std::str::from_utf8(payload) {
                if let Ok(clean) = sanitize::sanitize_svg(svg) {
                    assert_svg_invariants(&clean);
                }
                let _ = sanitize::svg_dimensions(svg);
                let _ = sanitize::decode_data_url(svg);
            }
        }
        // Raster header dimension sniffing (PNG/JPEG/GIF/WebP).
        1 => {
            let _ = sanitize::raster_size(payload);
            let _ = theme_package::is_theme_font_signature(payload);
        }
        // WASM custom-section plugin module inspector & manifest extraction.
        2 => {
            let _ = pack::inspect_module(payload);
            let _ = Manifest::from_module(payload);
        }
        // Plugin manifest & signed catalog JSON parsers.
        3 => {
            let _ = Manifest::from_json(payload);
            if let Ok(json) = std::str::from_utf8(payload) {
                let _ = catalog::parse_catalog(json);
            }
        }
        // Markdown YAML front matter parsers, split/mask/of & structured model parser.
        4 => {
            if let Ok(text) = std::str::from_utf8(payload) {
                let _ = front_matter::parse(text);
                let _ = front_matter::parse_model(text, &BTreeMap::new());
                let _ = front_matter::split(text);
                let _ = front_matter::mask(text);
                let _ = front_matter::of(text);
            }
        }
        // Markdown wiki links, embeds, images, tags, block IDs, and size specs.
        5 => {
            if let Ok(text) = std::str::from_utf8(payload) {
                let _ = references::parse_wiki_target(text);
                let _ = references::parse_embed_line(text);
                let _ = references::parse_image_line(text);
                let _ = references::parse_size_spec(text);
                let _ = references::split_alt_size(text);
                let _ = references::inline_tag_spans(text);
                let _ = references::embeds(text);
                let _ = references::block_ids(text);
            }
        }
        // Markdown outline / heading / task extraction & media MIME sniffing.
        6 => {
            if let Ok(text) = std::str::from_utf8(payload) {
                let _ = outline::headings(text);
                let _ = outline::tasks(text);
                let _ = media::media_type(text);
            }
        }
        // Fuzzy search query parser, matching, and highlight ranges.
        7 => {
            if let Ok(text) = std::str::from_utf8(payload) {
                let (query_text, haystack) = text.split_once('\0').unwrap_or((text, text));
                let q = fuzzy::Query::parse(query_text);
                if let Some(m) = q.match_text(haystack) {
                    let _ = fuzzy::highlight_ranges(haystack, &m.positions);
                }
                let _ = q.match_fields(&[(haystack, 10), (query_text, 1)]);

                let qi = fuzzy::Query::parse_case_insensitive(query_text);
                if let Some(m) = qi.match_text(haystack) {
                    let _ = fuzzy::highlight_ranges(haystack, &m.positions);
                }
                let _ = qi.match_fields(&[(haystack, 10), (query_text, 1)]);
            }
        }
        // Theme package entry classification & refmd-model util helpers.
        8 => {
            let _ = util::is_valid_server_name(payload);
            if let Ok(text) = std::str::from_utf8(payload) {
                let _ = theme_package::classify_theme_entry(text);
                let _ = theme_package::is_valid_theme_id(text);
                let _ = util::decode_id(text);
                let _ = util::decode_bytes(text);
                let _ = util::sanitize_export_name(text);
                let _ = util::sanitize_file_name(text, "Untitled");
                let _ = util::is_password_protected_share_url(text);
                let _ = util::is_valid_handle_localpart(text);
                let _ = util::is_valid_handle_localpart_input(text);
                let _ = util::is_federated_handle(text);
                let (old, new) = text.split_once('\0').unwrap_or((text, ""));
                let _ = util::splice(old, new);
            }
        }
        // Full HTML publication renderer (comrak + syntect).
        9 => {
            if let Ok(text) = std::str::from_utf8(payload) {
                let _ = refmd_markdown::render_publication(text);
            }
        }
        // Browser WASM memory limiter & redirect check.
        10 => {
            let _ = browser::limit_memory(payload);
            if let Ok(text) = std::str::from_utf8(payload) {
                let (req, final_url) = text.split_once('\0').unwrap_or((text, text));
                let _ = browser::redirected_away(req, final_url);
            }
        }
        // Plugin capability URL & user origin parsing.
        11 => {
            if let Ok(text) = std::str::from_utf8(payload) {
                let _ = Capability::network_for(text);
                let _ = Capability::user_origin(text);
            }
        }
        // Plugin catalog SHA-384, P-384 signature, package verification, and semver comparison.
        _ => {
            if let Ok(text) = std::str::from_utf8(payload) {
                let parts: Vec<&str> = text.splitn(3, '\0').collect();
                let a = parts.first().copied().unwrap_or_default();
                let b = parts.get(1).copied().unwrap_or_default();
                let c = parts.get(2).copied().unwrap_or_default();
                let _ = catalog::verify_sha384(a.as_bytes(), b);
                let _ = catalog::verify_p384_signature(a.as_bytes(), b, c);
                let _ = catalog::is_newer_version(a, b);
                if let Ok(cat) = catalog::parse_catalog(a)
                    && let Some(entry) = cat.plugins.first()
                {
                    let _ = catalog::verify_plugin_package(
                        b.as_bytes(),
                        entry,
                        (!c.is_empty()).then_some(c),
                    );
                }
            }
        }
    }
});
