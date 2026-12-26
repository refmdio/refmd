#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    refmd_git::fuzz::fuzz_git_transport(data);
});
