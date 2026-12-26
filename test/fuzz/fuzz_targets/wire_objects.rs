#![no_main]

use libfuzzer_sys::fuzz_target;
use refmd_protocol::sync::{Object, ObjectType};

fuzz_target!(|data: &[u8]| {
    let Some((&tag, payload)) = data.split_first() else {
        return;
    };

    // Route either to a specific ObjectType (fast branch focus) or sweep all 43
    // types when the high bit is set.
    if tag & 0x80 == 0 {
        let object_type = ObjectType::ALL[(tag as usize) % ObjectType::ALL.len()];
        let object = Object {
            object_type,
            bytes: payload.to_vec(),
        };
        if let Ok(parsed) = object.parse() {
            let reencoded = parsed.to_object();
            assert_eq!(reencoded.object_type, object_type);
            assert_eq!(
                reencoded.bytes, payload,
                "non-canonical decode accepted for {object_type:?}"
            );
        }
    } else {
        for &object_type in ObjectType::ALL {
            let object = Object {
                object_type,
                bytes: payload.to_vec(),
            };
            if let Ok(parsed) = object.parse() {
                let reencoded = parsed.to_object();
                assert_eq!(reencoded.object_type, object_type);
                assert_eq!(
                    reencoded.bytes, payload,
                    "non-canonical decode accepted for {object_type:?}"
                );
            }
        }
    }
});
