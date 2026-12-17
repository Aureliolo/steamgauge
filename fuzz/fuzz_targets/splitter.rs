#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    steamgauge_fuzz::splitter(&String::from_utf8_lossy(data));
});
