#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    refmd_protocol::fuzz::fuzz_wire_structures(data);
});
