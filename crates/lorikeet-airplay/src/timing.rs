// SPDX-License-Identifier: GPL-3.0-or-later
//! Sender clock, pts rebasing and the NTP-style timing responder.
//!
//! Protocol behaviour follows research/rustplay crates/tx/src/clock.rs and research/doubletake
//! mirror.go (both GPL-3.0 lineage): the receiver measures our clock by sending 32-byte timing
//! requests (`0x80 0xD2`) to the `timingPort` we advertise in SETUP; we answer `0x80 0xD3` with
//! the request's transmit time as origin and our boot clock (+ NTP epoch) as receive/transmit.
//! Video headers carry the same boot clock in 32.32 fixed point but without the epoch.
use std::net::{IpAddr, SocketAddr, UdpSocket as StdUdp};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use tokio::net::UdpSocket;
use tokio::task::JoinHandle;

pub const NTP_EPOCH_OFFSET: u64 = 2_208_988_800;
pub const TIMING_PACKET_LEN: usize = 32;

static ORIGIN: OnceLock<Instant> = OnceLock::new();

/// Monotonic sender clock: time since the first call in this process.
pub fn boot_now() -> Duration {
    ORIGIN.get_or_init(Instant::now).elapsed()
}

/// 32.32 fixed-point seconds.
pub fn compact(d: Duration) -> u64 {
    let frac = (u128::from(d.subsec_nanos()) << 32) / 1_000_000_000;
    (d.as_secs() << 32) | frac as u64
}

/// Boot clock as an NTP timestamp (timing replies, audio sync packets).
pub fn ntp_at(boot: Duration) -> u64 {
    compact(boot).wrapping_add(NTP_EPOCH_OFFSET << 32)
}

/// Answer to one timing request, or `None` for anything that is not a request.
pub fn timing_reply(req: &[u8], now: u64) -> Option<[u8; TIMING_PACKET_LEN]> {
    if req.len() < TIMING_PACKET_LEN || req[0] >> 6 != 2 || req[1] & 0x7f != 0x52 {
        return None;
    }
    let mut out = [0u8; TIMING_PACKET_LEN];
    out[..8].copy_from_slice(&req[..8]);
    out[1] = 0xd3;
    out[8..16].copy_from_slice(&req[24..32]);
    out[16..24].copy_from_slice(&now.to_be_bytes());
    out[24..32].copy_from_slice(&now.to_be_bytes());
    Some(out)
}

/// Maps caller pts (any origin, e.g. capture SystemRelativeTime) onto the boot clock: the
/// first pts seen is anchored at the moment it is first used.
#[derive(Default)]
pub struct Rebase(Option<(Duration, Duration)>);

impl Rebase {
    pub fn boot_time(&mut self, pts: Duration) -> Duration {
        let (pts0, boot0) = *self.0.get_or_insert_with(|| (pts, boot_now()));
        boot0 + pts.saturating_sub(pts0)
    }
}

/// Answers timing requests until the socket fails.
pub fn spawn_responder(sock: Arc<UdpSocket>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut buf = [0u8; 128];
        loop {
            let (n, from) = match sock.recv_from(&mut buf).await {
                Ok(r) => r,
                // Windows reports an earlier ICMP port-unreachable as a recv error.
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => continue,
                Err(_) => return,
            };
            if let Some(reply) = timing_reply(&buf[..n], ntp_at(boot_now())) {
                let _ = sock.send_to(&reply, from).await;
            }
        }
    })
}

/// Three timing requests to the receiver's timing port, so a host firewall lets its own
/// requests (and our replies) through (doubletake sendNTPTimingProbes).
pub fn spawn_probes(sock: Arc<UdpSocket>, to: SocketAddr) -> JoinHandle<()> {
    tokio::spawn(async move {
        for seq in 1u16..=3 {
            let mut req = [0u8; TIMING_PACKET_LEN];
            req[0] = 0x80;
            req[1] = 0xd2;
            req[2..4].copy_from_slice(&seq.to_be_bytes());
            req[24..32].copy_from_slice(&ntp_at(boot_now()).to_be_bytes());
            if sock.send_to(&req, to).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
}

/// `n` UDP sockets on consecutive ports (timing, audio control, audio data), as senders do.
pub fn consecutive_udp(local: IpAddr, n: u16) -> std::io::Result<Vec<UdpSocket>> {
    for _ in 0..20 {
        let first = StdUdp::bind((local, 0))?;
        let base = first.local_addr()?.port();
        let mut socks = vec![first];
        for i in 1..n {
            match base.checked_add(i).map(|p| StdUdp::bind((local, p))) {
                Some(Ok(s)) => socks.push(s),
                _ => break,
            }
        }
        if socks.len() == n as usize {
            return socks
                .into_iter()
                .map(|s| {
                    s.set_nonblocking(true)?;
                    UdpSocket::from_std(s)
                })
                .collect();
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AddrInUse,
        "no consecutive UDP ports",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_is_32_32_fixed_point() {
        assert_eq!(compact(Duration::from_secs(3)), 3 << 32);
        assert_eq!(compact(Duration::from_millis(1500)), (1 << 32) | (1 << 31));
    }

    #[test]
    fn reply_echoes_transmit_time_and_ignores_non_requests() {
        let mut req = [0u8; 32];
        req[..4].copy_from_slice(&[0x80, 0xd2, 0, 9]);
        req[24..32].copy_from_slice(&0x1122_3344_5566_7788u64.to_be_bytes());
        let r = timing_reply(&req, 42).unwrap();
        assert_eq!(r[..4], [0x80, 0xd3, 0, 9]);
        assert_eq!(r[8..16], 0x1122_3344_5566_7788u64.to_be_bytes());
        assert_eq!(r[16..24], 42u64.to_be_bytes());
        req[1] = 0xd3;
        assert!(timing_reply(&req, 0).is_none());
        assert!(timing_reply(&req[..10], 0).is_none());
    }

    #[test]
    fn rebase_anchors_first_pts() {
        let mut r = Rebase::default();
        let a = r.boot_time(Duration::from_secs(1000));
        assert_eq!(
            r.boot_time(Duration::from_millis(1_000_500)),
            a + Duration::from_millis(500)
        );
        assert_eq!(r.boot_time(Duration::from_secs(1)), a); // backwards pts clamps
    }

    #[test]
    fn consecutive_ports() {
        let s = consecutive_udp_blocking();
        let p: Vec<u16> = s.iter().map(|s| s.local_addr().unwrap().port()).collect();
        assert_eq!((p[1], p[2]), (p[0] + 1, p[0] + 2));
    }

    fn consecutive_udp_blocking() -> Vec<UdpSocket> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .unwrap();
        rt.block_on(async { consecutive_udp(std::net::Ipv4Addr::LOCALHOST.into(), 3).unwrap() })
    }
}
