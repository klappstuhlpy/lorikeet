#![no_main]
libfuzzer_sys::fuzz_target!(|d: &[u8]| { let _ = lorikeet_wire::plist_from_bytes(d); });
