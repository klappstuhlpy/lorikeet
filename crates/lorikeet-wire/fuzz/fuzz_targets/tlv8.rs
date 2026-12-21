#![no_main]
libfuzzer_sys::fuzz_target!(|d: &[u8]| { let _ = lorikeet_wire::tlv8_decode(d); });
