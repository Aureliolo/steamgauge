#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    steamgauge_fuzz::stored_span(&String::from_utf8_lossy(data));
});
