#![no_main]

use std::collections::BTreeSet;

use libfuzzer_sys::fuzz_target;
use refmd_engine::transfer::{self, TreeSource, markdown, zip::ZipSource};
use refmd_web_api::rpc::{
    BusMessage, Call, IncomingBusMessage, PresenceSender, Reply, Request, TabMessage, WorkerMessage,
};
use refmd_web_api::decode_wire;

fuzz_target!(|data: &[u8]| {
    let Some((&mode, payload)) = data.split_first() else {
        return;
    };

    match mode % 8 {
        // ZIP archive import source (Zip Slip / Zip Bomb / inflate / CRC-32).
        0 => {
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
        // Transfer Markdown rewriting, front matter tags/aliases, inline tags, percent codec.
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
        // Transfer filename sanitization, uniqueness, classification & item references.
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
        // Web API RPC `Request` JSON + postcard decoding.
        3 => {
            let _ = serde_json::from_slice::<Request>(payload);
            let _ = decode_wire::<Request>(payload);
        }
        // Web API RPC `Call` JSON + postcard decoding.
        4 => {
            let _ = serde_json::from_slice::<Call>(payload);
            let _ = decode_wire::<Call>(payload);
        }
        // Web API RPC `WorkerMessage` JSON + postcard decoding.
        5 => {
            let _ = serde_json::from_slice::<WorkerMessage>(payload);
            let _ = decode_wire::<WorkerMessage>(payload);
        }
        // Web API RPC `Reply` JSON + postcard decoding.
        6 => {
            let _ = serde_json::from_slice::<Reply>(payload);
            let _ = decode_wire::<Reply>(payload);
        }
        // Web API RPC `PresenceSender`, `BusMessage`, `IncomingBusMessage`, `TabMessage` decoding.
        _ => {
            let _ = serde_json::from_slice::<PresenceSender>(payload);
            let _ = decode_wire::<PresenceSender>(payload);
            let _ = decode_wire::<BusMessage>(payload);
            let _ = decode_wire::<IncomingBusMessage>(payload);
            let _ = decode_wire::<TabMessage>(payload);
        }
    }
});
