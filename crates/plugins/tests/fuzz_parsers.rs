use proptest::prelude::*;
use refmd_plugins::browser::{limit_memory, redirected_away};
use refmd_plugins::capability::Capability;
use refmd_plugins::catalog::{
    CatalogEntry, is_newer_version, parse_catalog, verify_p384_signature, verify_plugin_package,
    verify_sha384,
};
use refmd_plugins::manifest::Manifest;
use refmd_plugins::pack::inspect_module;
use refmd_plugins::sanitize::{decode_data_url, raster_size, sanitize_svg, svg_dimensions};

/// Returns true if any XML start/empty tag in `svg` contains an `on*=` event handler attribute.
fn has_event_handler_attr(svg: &str) -> bool {
    let bytes = svg.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let start = i;
            while i < bytes.len() && bytes[i] != b'>' {
                i += 1;
            }
            let tag = &svg[start..i.min(bytes.len())].to_ascii_lowercase();
            // Skip comments / closing tags / processing instructions.
            if !tag.starts_with("</") && !tag.starts_with("<!--") && !tag.starts_with("<?") {
                for token in tag.split_whitespace().skip(1) {
                    if let Some((attr, _)) = token.split_once('=') {
                        let attr = attr.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
                        if attr.starts_with("on") && attr.len() > 2 {
                            return true;
                        }
                    }
                }
            }
        }
        i += 1;
    }
    false
}

fn assert_svg_safe(clean: &str) {
    let lower = clean.to_ascii_lowercase();
    assert!(
        !lower.contains("<script"),
        "sanitized SVG contained <script: {clean}"
    );
    assert!(
        !lower.contains("javascript:"),
        "sanitized SVG contained javascript:: {clean}"
    );
    assert!(
        !lower.contains("<foreignobject"),
        "sanitized SVG contained <foreignObject: {clean}"
    );
    assert!(
        !has_event_handler_attr(clean),
        "sanitized SVG contained event handler attribute: {clean}"
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn sanitize_svg_never_panics_and_preserves_security_invariants(
        raw in ".{0,512}",
        attr_val in "[a-zA-Z0-9_()/:; ]{0,48}",
    ) {
        let _ = svg_dimensions(&raw);
        if let Ok(clean) = sanitize_svg(&raw) {
            assert_svg_safe(&clean);
        }

        let adversarial = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" onload=\"{attr_val}\">\
             <script>{attr_val}</script>\
             <foreignObject><div>{attr_val}</div></foreignObject>\
             <a href=\"javascript:{attr_val}\"><rect onclick=\"{attr_val}\" width=\"10\" height=\"10\"/></a>\
             </svg>"
        );
        if let Ok(clean) = sanitize_svg(&adversarial) {
            assert_svg_safe(&clean);
        }
    }

    #[test]
    fn sanitize_data_url_and_raster_size_never_panic(
        url in ".{0,256}",
        bytes in proptest::collection::vec(any::<u8>(), 0..256),
    ) {
        let _ = decode_data_url(&url);
        let _ = raster_size(&bytes);
    }

    #[test]
    fn wasm_pack_manifest_and_memory_limit_never_panic(
        wasm in proptest::collection::vec(any::<u8>(), 0..512),
        json_bytes in proptest::collection::vec(any::<u8>(), 0..256),
    ) {
        let _ = inspect_module(&wasm);
        let _ = Manifest::from_module(&wasm);
        let _ = Manifest::from_json(&json_bytes);
        let _ = limit_memory(&wasm);

        // Also prefix with valid WASM magic + version header to reach section parsers.
        let mut prefixed = Vec::with_capacity(8 + wasm.len());
        prefixed.extend_from_slice(b"\0asm\x01\x00\x00\x00");
        prefixed.extend_from_slice(&wasm);
        let _ = inspect_module(&prefixed);
        let _ = Manifest::from_module(&prefixed);
        let _ = limit_memory(&prefixed);
    }

    #[test]
    fn catalog_and_crypto_verifiers_never_panic(
        json in ".{0,256}",
        payload in proptest::collection::vec(any::<u8>(), 0..128),
        hex_str in ".{0,128}",
        sig_b64 in ".{0,128}",
        pub_b64 in ".{0,128}",
        v1 in ".{0,32}",
        v2 in ".{0,32}",
    ) {
        let _ = parse_catalog(&json);
        let _ = verify_sha384(&payload, &hex_str);
        let _ = verify_p384_signature(&payload, &sig_b64, &pub_b64);
        let _ = is_newer_version(&v1, &v2);

        let entry = CatalogEntry {
            id: "test-plugin".into(),
            name: "Test".into(),
            version: v1,
            description: String::new(),
            download_url: "https://example.test/plugin.wasm".into(),
            sha384: hex_str,
            signature_p384: Some(sig_b64),
            min_host_version: None,
        };
        let _ = verify_plugin_package(&payload, &entry, Some(&pub_b64));
        let _ = verify_plugin_package(&payload, &entry, None);
    }

    #[test]
    fn browser_redirect_and_capability_parsers_never_panic(
        url1 in ".{0,128}",
        url2 in ".{0,128}",
    ) {
        let _ = redirected_away(&url1, &url2);
        let _ = Capability::network_for(&url1);
        let _ = Capability::user_origin(&url1);
    }
}
