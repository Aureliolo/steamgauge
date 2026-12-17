#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    steamgauge_fuzz::reader_window(&String::from_utf8_lossy(data));
});
