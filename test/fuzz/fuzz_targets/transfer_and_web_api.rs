#![no_main]

use libfuzzer_sys::fuzz_target;
use refmd_engine::fuzz::{fuzz_transfer_filenames, fuzz_transfer_markdown};
use refmd_engine::transfer::{TreeSource, zip::ZipSource};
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
                fuzz_transfer_markdown(text);
            }
        }
        2 => {
            if let Ok(text) = std::str::from_utf8(payload) {
                fuzz_transfer_filenames(text);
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
