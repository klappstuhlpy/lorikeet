// SPDX-License-Identifier: GPL-3.0-or-later
//! AirPlay screen-mirroring receiver (H.264 video and AAC-ELD sound).
//!
//! Protocol behaviour follows UxPlay (GPL-3.0; lib/raop_handlers.h, pairing.c, dnssd.c,
//! raop_rtp_mirror.c): legacy pair-verify, FairPlay v3, NTP timing, AES-CTR H.264.
//!
//! Anyone on the local network can connect while the server runs: legacy pairing proves
//! nothing about who the sender is. Peers from outside the local network are refused, only
//! one may mirror at a time, and every length read from the wire is bounded.
#![forbid(unsafe_code)]

mod advert;
mod audio;
mod conn;
mod rtsp;

use std::net::IpAddr;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use ed25519_dalek::SigningKey;
use sha2::{Digest, Sha512};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio::task::{JoinHandle, JoinSet};

pub use advert::{advertise, Advert, AdvertError};

/// Connections held at once; an iPhone uses a few.
const MAX_CONNECTIONS: usize = 8;

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A device started mirroring; its name as it reports it.
    Connected(String),
    /// H.264 `avcC` record. Arrives before the first frame and again on rotation.
    Config(Vec<u8>),
    /// One access unit with 4-byte length prefixes (AVCC).
    Frame {
        keyframe: bool,
        data: Vec<u8>,
    },
    /// Interleaved stereo at 44.1 kHz.
    Audio(Vec<f32>),
    /// The sender's volume buttons, as a gain from 0 to 1.
    Volume(f32),
    Disconnected,
}

/// Who we are on the network. The same seed gives the same device id and key.
#[derive(Clone)]
pub struct Identity {
    name: String,
    key: SigningKey,
    id: [u8; 6],
}

impl Identity {
    pub fn new(name: &str, seed: [u8; 32]) -> Self {
        let key = SigningKey::from_bytes(&seed);
        let hash = Sha512::digest(key.verifying_key().as_bytes());
        let mut id: [u8; 6] = hash[..6].try_into().expect("SHA-512 is 64 bytes");
        id[0] = (id[0] | 0x02) & !0x01; // a locally administered, unicast "MAC address"
        Identity {
            name: clean(name, 40),
            key,
            id,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    fn device_id(&self) -> String {
        self.id.map(|b| format!("{b:02X}")).join(":")
    }
}

/// A name from the network or the system, made safe to show and to put into mDNS.
fn clean(s: &str, max: usize) -> String {
    s.chars()
        .filter(|c| !c.is_control() && *c != '.')
        .take(max)
        .collect()
}

fn is_local(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(a) => a.is_private() || a.is_loopback() || a.is_link_local(),
        IpAddr::V6(a) => a.is_loopback() || a.is_unique_local() || a.is_unicast_link_local(),
    }
}

type Emit = Arc<dyn Fn(Event) + Send + Sync>;

struct Shared {
    identity: Identity,
    emit: Emit,
    mirroring: AtomicBool,
}

/// A running receiver. Dropping it stops listening and closes every connection.
pub struct Server {
    drop_all: broadcast::Sender<()>,
    task: JoinHandle<()>,
}

impl Server {
    /// Ends the current mirroring; the receiver keeps listening.
    pub fn disconnect(&self) {
        let _ = self.drop_all.send(());
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort(); // drops the JoinSet, which aborts the connections
    }
}

/// Serves AirPlay on `listener`. `emit` is called from the runtime and must not block.
pub fn serve(
    listener: TcpListener,
    identity: Identity,
    emit: impl Fn(Event) + Send + Sync + 'static,
) -> Server {
    let shared = Arc::new(Shared {
        identity,
        emit: Arc::new(emit),
        mirroring: AtomicBool::new(false),
    });
    let (drop_all, _) = broadcast::channel(1);
    let signal = drop_all.clone();
    let task = tokio::spawn(async move {
        let mut conns = JoinSet::new();
        loop {
            let accepted = listener.accept().await;
            let Ok((stream, peer)) = accepted else {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                continue;
            };
            while conns.try_join_next().is_some() {}
            if !is_local(peer.ip()) || conns.len() >= MAX_CONNECTIONS {
                continue;
            }
            let (shared, mut stop) = (shared.clone(), signal.subscribe());
            conns.spawn(async move {
                tokio::select! {
                    _ = conn::run(shared, stream, peer.ip()) => {}
                    _ = stop.recv() => {}
                }
            });
        }
    });
    Server { drop_all, task }
}
