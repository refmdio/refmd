#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((&mode, payload)) = data.split_first() else {
        return;
    };

    match mode % 13 {
        0 => {
            if let Ok(svg) = std::str::from_utf8(payload) {
                refmd_plugins::fuzz::fuzz_svg(svg);
            }
        }
        1 => {
            refmd_plugins::fuzz::fuzz_raster(payload);
            refmd_model::fuzz::fuzz_util_and_theme(payload);
        }
        2 | 10 => {
            refmd_plugins::fuzz::fuzz_wasm_module(payload);
            if let Ok(text) = std::str::from_utf8(payload) {
                refmd_plugins::fuzz::fuzz_browser_and_capability(text);
            }
        }
        3 => refmd_plugins::fuzz::fuzz_manifest_and_catalog(payload),
        4 => {
            if let Ok(text) = std::str::from_utf8(payload) {
                refmd_markdown::fuzz::fuzz_front_matter(text);
            }
        }
        5 => {
            if let Ok(text) = std::str::from_utf8(payload) {
                refmd_markdown::fuzz::fuzz_references(text, text.len() / 2);
            }
        }
        6 => {
            if let Ok(text) = std::str::from_utf8(payload) {
                refmd_markdown::fuzz::fuzz_outline_and_syntax(text, 3);
            }
        }
        7 => {
            if let Ok(text) = std::str::from_utf8(payload) {
                refmd_model::fuzz::fuzz_fuzzy_text(text);
            }
        }
        8 => refmd_model::fuzz::fuzz_util_and_theme(payload),
        9 => {
            if let Ok(text) = std::str::from_utf8(payload) {
                refmd_markdown::fuzz::fuzz_render_publication(text);
            }
        }
        11 => {
            if let Ok(text) = std::str::from_utf8(payload) {
                refmd_plugins::fuzz::fuzz_browser_and_capability(text);
            }
        }
        _ => {
            if let Ok(text) = std::str::from_utf8(payload) {
                refmd_plugins::fuzz::fuzz_catalog_crypto(text);
            }
        }
    }
});
