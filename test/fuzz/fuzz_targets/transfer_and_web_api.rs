#![no_main]

use std::collections::BTreeSet;

use libfuzzer_sys::fuzz_target;
use refmd_engine::transfer::{self, TreeSource, markdown, zip::ZipSource};
use refmd_model::fuzz::{Deserialize, RpcDeserializer, fuzz_rpc_postcard, fuzz_rpc_with, fuzz_zip};

struct JsonRpc;
impl RpcDeserializer for JsonRpc {
    fn decode<'a, T: Deserialize<'a>>(&self, bytes: &'a [u8]) {
        let _ = serde_json::from_slice::<T>(bytes);
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((&mode, payload)) = data.split_first() else {
        return;
    };

    match mode % 6 {
        0 => {
            fuzz_zip(payload);
            if let Ok(mut source) = ZipSource::from_bytes(payload.to_vec()) {
                let paths = source.paths();
                for path in paths.iter().take(64) {
                    for segment in path {
                        assert!(!segment.is_empty());
                        assert_ne!(segment, ".");
                        assert_ne!(segment, "..");
                        assert!(!segment.contains('/'));
                        assert!(!segment.contains('\\'));
                    }
                    let _ = source.read(path);
                }
                let _ = source.skipped();
            }
        }
        1 => {
            if let Ok(text) = std::str::from_utf8(payload) {
                let _ = markdown::rewrite_links(text, |_| None);
                let _ = markdown::rewrite_links(text, |link| match link {
                    markdown::Link::Wiki { target, .. } => Some(format!("refmd://wiki/{target}")),
                    markdown::Link::Markdown { url, .. } => Some(format!("refmd://md/{url}")),
                });
                let (front, body) = markdown::split_front_matter(text);
                if let Some(front) = front {
                    let _ = markdown::take_front_matter_tags(front);
                    let _ = markdown::front_matter_aliases(front);
                }
                let _ = markdown::take_front_matter_tags(text);
                let _ = markdown::front_matter_aliases(text);
                let _ = markdown::normalize_tag(text);
                let _ = markdown::inline_tags(body);
                let decoded = markdown::percent_decode(text);
                let _ = markdown::percent_encode_path(&decoded);
            }
        }
        2 => {
            if let Ok(text) = std::str::from_utf8(payload) {
                let name = transfer::file_name(text);
                let mut used = BTreeSet::new();
                let _ = transfer::unique(name.clone(), &mut used);
                let _ = transfer::unique(name, &mut used);
                let _ = transfer::unique_file(text.to_owned(), "md", &mut used);
                let _ = transfer::is_markdown(text);
                let _ = transfer::is_zip(text);
                let _ = transfer::is_hidden(text);
                let _ = transfer::item_reference(text);
            }
        }
        3 => fuzz_rpc_with(payload, &JsonRpc),
        4 => fuzz_rpc_postcard(payload),
        _ => {
            fuzz_rpc_with(payload, &JsonRpc);
            fuzz_rpc_postcard(payload);
        }
    }
});
