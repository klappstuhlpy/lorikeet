#![no_main]
use std::collections::HashMap;
libfuzzer_sys::fuzz_target!(|i: (String, u16, HashMap<String, String>)| {
    let _ = lorikeet_discovery::parse_airplay_txt(&i.0, i.1, &[], &i.2);
});
