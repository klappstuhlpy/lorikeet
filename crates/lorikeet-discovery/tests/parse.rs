use lorikeet_discovery::*;
use std::{collections::HashMap, net::IpAddr};

// Fixture captured from a real Apple TV 4K (AppleTV14,1, tvOS 27.2.1) via mDNS on the LAN.
fn fixture() -> HashMap<String, String> {
    serde_json::from_str(include_str!("fixtures/appletv_txt.json")).unwrap()
}
fn ip(s: &str) -> IpAddr {
    s.parse().unwrap()
}

#[test]
fn parses_appletv() {
    let r = parse_airplay_txt("Living Room", 7000, &[ip("192.168.1.5")], &fixture()).unwrap();
    assert_eq!(r.id, "02:11:22:33:44:55");
    assert_eq!(r.model, "AppleTV14,1");
    assert_eq!(r.features, 0x3C177FDE_4A7FDFD5);
    assert!(!r.requires_pin);
}

#[test]
fn single_features_value_is_low() {
    let mut t = fixture();
    t.insert("features".into(), "0x1F".into());
    assert_eq!(parse_airplay_txt("x", 1, &[], &t).unwrap().features, 0x1F);
}

#[test]
fn pin_hints() {
    let mut t = fixture();
    t.insert("flags".into(), "0x8".into());
    assert!(parse_airplay_txt("x", 1, &[], &t).unwrap().requires_pin);
    let mut t = fixture();
    t.insert("pw".into(), "true".into());
    assert!(parse_airplay_txt("x", 1, &[], &t).unwrap().requires_pin);
}

#[test]
fn missing_deviceid_errs() {
    let mut t = fixture();
    t.remove("deviceid");
    assert!(parse_airplay_txt("x", 1, &[], &t).is_err());
}

#[test]
fn hostile_input_errs_not_panics() {
    let mut t = fixture();
    t.insert("features".into(), "0xZZ,,0x1,0x2".into());
    assert!(parse_airplay_txt("x", 1, &[], &t).is_err());
}

#[test]
fn merge_same_id_ipv4_first() {
    let a = parse_airplay_txt("A", 7000, &[ip("fe80::1")], &fixture()).unwrap();
    let b = parse_airplay_txt("A", 7000, &[ip("192.168.1.5"), ip("fe80::1")], &fixture()).unwrap();
    let m = merge(vec![a, b]);
    assert_eq!(m.len(), 1);
    assert_eq!(m[0].addrs, vec![ip("192.168.1.5"), ip("fe80::1")]);
}

#[test]
fn pin_key_and_pw_one() {
    let mut t = fixture();
    t.insert("pin".into(), "0".into());
    assert!(parse_airplay_txt("x", 1, &[], &t).unwrap().requires_pin);
    let mut t = fixture();
    t.insert("pw".into(), "1".into());
    assert!(parse_airplay_txt("x", 1, &[], &t).unwrap().requires_pin);
}

#[test]
fn strings_sanitised_and_capped() {
    let mut t = fixture();
    t.insert("model".into(), "M\x1b[2J".repeat(40));
    let r = parse_airplay_txt("\x1b[31mevil\r\n", 1, &[], &t).unwrap();
    assert!(!r.name.chars().any(char::is_control) && r.name.contains("evil"));
    assert!(!r.model.chars().any(char::is_control) && r.model.chars().count() <= 32);
    let long = parse_airplay_txt(&"a".repeat(200), 1, &[], &fixture()).unwrap();
    assert_eq!(long.name.chars().count(), 64);
}
