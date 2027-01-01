#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Err(reason) = utsushi_fuzz::targets::ipc_loudness_check(data) {
        panic!("{reason}");
    }
});
