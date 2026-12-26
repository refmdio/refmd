//! Property-based, structural-mutation, and BVA tests for `refmd-plugins`.

use proptest::prelude::*;
use refmd_plugins::catalog::{CatalogEntry, verify_plugin_package};
use refmd_plugins::fuzz::{
    assert_svg_safe, fuzz_browser_and_capability, fuzz_catalog_crypto, fuzz_manifest_and_catalog,
    fuzz_raster, fuzz_svg, fuzz_wasm_module,
};
use refmd_plugins::sanitize::{MAX_SVG_DEPTH, sanitize_svg};

fn mutate_bytes(seed: &[u8], op: u8, pos: usize, extra: &[u8]) -> Vec<u8> {
    let mut out = seed.to_vec();
    if out.is_empty() {
        out.extend_from_slice(extra);
        return out;
    }
    let idx = pos % out.len();
    match op % 5 {
        0 => out[idx] ^= 1u8 << ((op >> 3) & 7),
        1 => out.truncate(idx),
        2 => out.extend_from_slice(if extra.is_empty() { &[0x00] } else { extra }),
        3 => {
            let end = (idx + 1 + (extra.len() % 12)).min(out.len());
            out.drain(idx..end);
        }
        _ => {
            for (i, &b) in extra.iter().enumerate() {
                if idx + i < out.len() {
                    out[idx + i] = b;
                }
            }
        }
    }
    out
}

fn nested_svg(depth: usize) -> String {
    let mut s = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg">"#);
    for _ in 1..depth {
        s.push_str("<g>");
    }
    s.push_str(r#"<rect width="1" height="1"/>"#);
    for _ in 1..depth {
        s.push_str("</g>");
    }
    s.push_str("</svg>");
    s
}

#[test]
fn bva_svg_depth_limits_and_adversarial_bypasses() {
    // 0B & 1B
    assert!(sanitize_svg("").is_err());
    assert!(sanitize_svg("<").is_err());

    // Exact nesting depth limits (MAX_SVG_DEPTH = 64):
    // <svg> (1) + 62 <g> (63) + <rect/> (64) -> Ok
    let at_limit = nested_svg(MAX_SVG_DEPTH - 1);
    let clean = sanitize_svg(&at_limit).expect("SVG at MAX_SVG_DEPTH must succeed");
    assert_svg_safe(&clean);

    // <svg> (1) + 63 <g> (64) + <rect/> (65) -> Err
    let over_limit = nested_svg(MAX_SVG_DEPTH);
    assert!(sanitize_svg(&over_limit).is_err());

    // Case-insensitive, whitespace-obfuscated, namespace-prefixed, and dangerous data: URI probes.
    let adversarial_samples = [
        "<svg xmlns=\"http://www.w3.org/2000/svg\" ONLOAD=\"alert(1)\"><ScRiPt>alert(2)</ScRiPt></svg>",
        "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:x=\"http://www.w3.org/1999/xlink\"><a x:href=\" \tJaVaScRiPt:alert(1)\"><rect width=\"10\" height=\"10\"/></a></svg>",
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><a href=\"vbscript:msgbox(1)\"><rect width=\"10\" height=\"10\"/></a></svg>",
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><image href=\"data:image/svg+xml;base64,PHN2Zz48c2NyaXB0Lz48L3N2Zz4=\"/><image href=\"data:text/html;base64,PHNjcmlwdD4=\"/></svg>",
        "<!DOCTYPE svg [<!ENTITY xxe SYSTEM \"file:///etc/passwd\">]><?xml-stylesheet href=\"evil.css\"?><svg xmlns=\"http://www.w3.org/2000/svg\"><foreignObject><iframe src=\"https://evil.test\"/></foreignObject><object data=\"x\"/><embed src=\"y\"/></svg>",
    ];
    for sample in adversarial_samples {
        fuzz_svg(sample);
    }
}

#[test]
fn bva_wasm_and_manifest_boundaries() {
    // 0B, 1B, exact 8B minimal valid WASM header, truncated-by-1, trailing-1-byte.
    let valid_wasm = b"\0asm\x01\x00\x00\x00";
    for slice in [
        &b""[..],
        &b"\0"[..],
        &valid_wasm[..7],
        &valid_wasm[..],
        b"\0asm\x01\x00\x00\x00\x00",
    ] {
        fuzz_wasm_module(slice);
    }

    let valid_manifest = br#"{"id":"sample","name":"Sample","version":"0.1.0","api":1,"scope":"personal","capabilities":["read_documents"]}"#;
    fuzz_manifest_and_catalog(valid_manifest);
    fuzz_manifest_and_catalog(&valid_manifest[..valid_manifest.len() - 1]);
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    // EC1 + EC2: Valid SVG trees & adversarial multiline injections + structural mutations.
    #[test]
    fn ec1_and_ec2_svg_sanitizer_oracle_multiline(
        raw in "(?s).{0,512}",
        attr_val in "[a-zA-Z0-9_()/:;\n\t ]{0,48}",
        op in any::<u8>(),
        pos in any::<usize>(),
    ) {
        fuzz_svg(&raw);

        let adversarial = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" onload=\"{attr_val}\">\n\
             <script>{attr_val}</script>\n\
             <foreignObject><div>{attr_val}</div></foreignObject>\n\
             <a href=\"java\tscript:{attr_val}\"><rect onclick=\"{attr_val}\" width=\"10\" height=\"10\"/></a>\n\
             <image href=\"data:text/html,{attr_val}\"/>\n\
             </svg>"
        );
        fuzz_svg(&adversarial);

        // EC2: structural mutation of a valid SVG.
        let valid_svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 40"><style>.a{fill:#333}</style><rect width="120" height="40"/><text x="10" y="25" class="a">Hi</text></svg>"#;
        let mutated = mutate_bytes(valid_svg, op, pos, attr_val.as_bytes());
        if let Ok(s) = std::str::from_utf8(&mutated) {
            fuzz_svg(s);
        }
    }

    // EC2 + EC4: WASM module & manifest JSON with valid header prefix + structural mutation.
    #[test]
    fn ec2_and_ec4_wasm_and_manifest_never_panic(
        wasm in prop::collection::vec(any::<u8>(), 0..512),
        json_bytes in prop::collection::vec(any::<u8>(), 0..256),
        op in any::<u8>(),
        pos in any::<usize>(),
    ) {
        fuzz_wasm_module(&wasm);
        fuzz_manifest_and_catalog(&json_bytes);
        fuzz_raster(&wasm);

        let mut prefixed = Vec::with_capacity(8 + wasm.len());
        prefixed.extend_from_slice(b"\0asm\x01\x00\x00\x00");
        prefixed.extend_from_slice(&wasm);
        fuzz_wasm_module(&prefixed);

        let valid_manifest = br#"{"id":"sample","name":"Sample","version":"0.1.0","api":1,"scope":"personal","capabilities":["read_documents"]}"#;
        fuzz_manifest_and_catalog(&mutate_bytes(valid_manifest, op, pos, &json_bytes[..json_bytes.len().min(16)]));
    }

    // EC4: Catalog, crypto verifiers, browser redirects, and capabilities (multi-line).
    #[test]
    fn ec4_catalog_crypto_and_capability_multiline_never_panic(
        json in "(?s).{0,256}",
        payload in prop::collection::vec(any::<u8>(), 0..128),
        hex_str in "(?s).{0,128}",
        sig_b64 in "(?s).{0,128}",
        pub_b64 in "(?s).{0,128}",
        v1 in "(?s).{0,32}",
        url1 in "(?s).{0,128}",
        url2 in "(?s).{0,128}",
    ) {
        fuzz_catalog_crypto(&format!("{json}\0{hex_str}\0{pub_b64}"));
        fuzz_browser_and_capability(&format!("{url1}\0{url2}"));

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
}
