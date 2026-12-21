#![no_main]
libfuzzer_sys::fuzz_target!(|d: &[u8]| { let _ = lorikeet_wire::decode_response(d); });
