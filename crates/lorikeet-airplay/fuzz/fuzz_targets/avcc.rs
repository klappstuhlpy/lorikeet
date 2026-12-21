#![no_main]
libfuzzer_sys::fuzz_target!(|d: &[u8]| { let _ = lorikeet_airplay::avcc_is_keyframe(d); });
