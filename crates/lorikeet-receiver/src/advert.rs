//! mDNS: what makes the PC show up under "Screen Mirroring" on an iPhone or iPad.
use mdns_sd::{IfKind, ServiceDaemon, ServiceInfo};

use crate::Identity;

/// Legacy pairing (bit 27) on, the set UxPlay announces and iOS accepts.
pub(crate) const FEATURES: u64 = 0x5A7F_FEE6;
pub(crate) const MODEL: &str = "AppleTV3,2";
pub(crate) const VERSION: &str = "220.68";

#[derive(Debug, thiserror::Error)]
#[error("mdns: {0}")]
pub struct AdvertError(#[from] mdns_sd::Error);

/// Announced until dropped.
pub struct Advert(ServiceDaemon);

impl Drop for Advert {
    fn drop(&mut self) {
        let _ = self.0.shutdown(); // sends the goodbye records
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// The `_airplay._tcp` TXT entries.
pub(crate) fn airplay_txt(id: &Identity) -> Vec<(&'static str, String)> {
    let h = hex(&id.id);
    vec![
        ("deviceid", id.device_id()),
        ("features", format!("0x{FEATURES:X},0x0")),
        ("flags", "0x4".into()),
        ("pw", "false".into()),
        ("model", MODEL.into()),
        ("pk", hex(id.key.verifying_key().as_bytes())),
        ("pi", format!("2e388006-13ba-4041-9a67-{h}")),
        ("srcvers", VERSION.into()),
        ("vv", "2".into()),
    ]
}

fn raop_txt(id: &Identity) -> Vec<(&'static str, String)> {
    let mut txt: Vec<(&'static str, String)> = [
        ("ch", "2"),
        ("cn", "0,1,2,3"),
        ("da", "true"),
        ("et", "0,3,5"),
        ("vv", "2"),
        ("am", MODEL),
        ("md", "0,1,2"),
        ("rhd", "5.6.0.0"),
        ("pw", "false"),
        ("sf", "0x4"),
        ("sr", "44100"),
        ("ss", "16"),
        ("sv", "false"),
        ("tp", "UDP"),
        ("txtvers", "1"),
        ("vs", VERSION),
        ("vn", "65537"),
    ]
    .map(|(k, v)| (k, v.to_string()))
    .to_vec();
    txt.push(("ft", format!("0x{FEATURES:X},0x0")));
    txt.push(("pk", hex(id.key.verifying_key().as_bytes())));
    txt
}

/// Announces the receiver listening on `port` (IPv4).
pub fn advertise(id: &Identity, port: u16) -> Result<Advert, AdvertError> {
    let daemon = ServiceDaemon::new()?;
    daemon.disable_interface(IfKind::IPv6)?; // the listener is IPv4
    let device = hex(&id.id).to_uppercase();
    let host = format!("lorikeet-{device}.local.");
    let services = [
        ("_airplay._tcp.local.", id.name.clone(), airplay_txt(id)),
        (
            "_raop._tcp.local.",
            format!("{device}@{}", id.name),
            raop_txt(id),
        ),
    ];
    for (kind, instance, txt) in services {
        let props: std::collections::HashMap<String, String> =
            txt.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        let info = ServiceInfo::new(kind, &instance, &host, "", port, props)?.enable_addr_auto();
        daemon.register(info)?;
    }
    Ok(Advert(daemon))
}
