#![forbid(unsafe_code)]
//! mDNS discovery of AirPlay receivers (`_airplay._tcp`).

use mdns_sd::{ServiceDaemon, ServiceEvent};
use std::{collections::HashMap, net::IpAddr, time::Duration};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receiver {
    pub id: String,
    pub name: String,
    pub model: String,
    pub addrs: Vec<IpAddr>,
    pub port: u16,
    pub features: u64,
    pub requires_pin: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum DiscoveryError {
    #[error("missing TXT key `{0}`")]
    MissingKey(&'static str),
    #[error("invalid `{0}` value: {1:?}")]
    BadValue(&'static str, String),
    #[error("mdns: {0}")]
    Mdns(String),
}

fn hex(s: &str) -> Option<u64> {
    u64::from_str_radix(
        s.trim().trim_start_matches("0x").trim_start_matches("0X"),
        16,
    )
    .ok()
}

/// `features` is "0xLOW,0xHIGH" (32-bit halves); a single value is just the low half.
fn parse_features(s: &str) -> Result<u64, DiscoveryError> {
    let bad = || DiscoveryError::BadValue("features", s.to_string());
    let half = |p: &str| hex(p).filter(|v| *v <= u32::MAX as u64).ok_or_else(bad);
    match s.split_once(',') {
        None => half(s),
        Some((lo, hi)) => Ok(half(hi)? << 32 | half(lo)?),
    }
}

fn clean(s: &str, max: usize) -> String {
    s.chars()
        .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
        .take(max)
        .collect()
}

/// PIN/password rule: `pw=true`, or any `pin` key present, or `flags` bit 0x8
/// (password required in the AirPlay status flags).
pub fn parse_airplay_txt(
    name: &str,
    port: u16,
    addrs: &[IpAddr],
    txt: &HashMap<String, String>,
) -> Result<Receiver, DiscoveryError> {
    let id = clean(
        txt.get("deviceid")
            .filter(|s| !s.is_empty())
            .ok_or(DiscoveryError::MissingKey("deviceid"))?,
        64,
    );
    let features = txt
        .get("features")
        .map(|s| parse_features(s))
        .transpose()?
        .unwrap_or(0);
    let flags = match txt.get("flags") {
        Some(f) => hex(f).ok_or_else(|| DiscoveryError::BadValue("flags", f.clone()))?,
        None => 0,
    };
    let requires_pin = flags & 0x8 != 0
        || txt
            .get("pw")
            .is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1")
        || txt.contains_key("pin");
    let mut addrs = addrs.to_vec();
    addrs.sort_by_key(|a| a.is_ipv6());
    Ok(Receiver {
        id,
        name: clean(name, 64),
        model: clean(txt.get("model").map_or("", |m| m), 32),
        addrs,
        port,
        features,
        requires_pin,
    })
}

/// Merge records sharing an `id` (multiple interfaces/addresses); IPv4 first.
pub fn merge(rs: Vec<Receiver>) -> Vec<Receiver> {
    let mut out: Vec<Receiver> = Vec::new();
    for r in rs {
        match out.iter_mut().find(|o| o.id == r.id) {
            Some(o) => {
                for a in r.addrs {
                    if !o.addrs.contains(&a) {
                        o.addrs.push(a);
                    }
                }
                o.addrs.sort_by_key(|a| a.is_ipv6()); // stable: keeps order within family
            }
            None => out.push(r),
        }
    }
    out
}

/// Browse `_airplay._tcp` for `timeout`, returning merged receivers.
pub async fn discover(timeout: Duration) -> Result<Vec<Receiver>, DiscoveryError> {
    tokio::task::spawn_blocking(move || {
        let e = |e: mdns_sd::Error| DiscoveryError::Mdns(e.to_string());
        let d = ServiceDaemon::new().map_err(e)?;
        let rx = d.browse("_airplay._tcp.local.").map_err(e)?;
        let deadline = std::time::Instant::now() + timeout;
        let mut found = Vec::new();
        while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
            let Ok(ev) = rx.recv_timeout(left) else { break };
            if let ServiceEvent::ServiceResolved(info) = ev {
                let txt: HashMap<String, String> = info
                    .get_properties()
                    .iter()
                    .map(|p| (p.key().to_string(), p.val_str().to_string()))
                    .collect();
                let name = info
                    .get_fullname()
                    .split("._airplay")
                    .next()
                    .unwrap_or("")
                    .to_string();
                let addrs: Vec<IpAddr> = info.get_addresses().iter().copied().collect();
                // Skip malformed records rather than failing the whole scan.
                if let Ok(r) = parse_airplay_txt(&name, info.get_port(), &addrs, &txt) {
                    found.push(r);
                }
            }
        }
        let _ = d.shutdown();
        Ok(merge(found))
    })
    .await
    .map_err(|e| DiscoveryError::Mdns(e.to_string()))?
}
