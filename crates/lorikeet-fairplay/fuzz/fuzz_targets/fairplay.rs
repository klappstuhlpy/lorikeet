#![no_main]
use lorikeet_fairplay::*;
libfuzzer_sys::fuzz_target!(|d: &[u8]| {
    let (mut s, _) = fp_setup_phase1();
    let _ = decrypt_stream_key(&s, d);
    let _ = fp_confirm_m4(&s, d, d);
    if let Ok(m3) = fp_setup_phase2(&mut s, d) {
        let _ = fp_confirm_m4(&s, &m3, d);
        let _ = decrypt_stream_key(&s, d);
    }
});
