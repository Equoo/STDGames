//! Sharing installed games with the LAN: multicast discovery, a peer server,
//! and a chunk source that asks peers before the game server.

mod server;
mod shares;
mod source;

pub use shares::{Share, Shares, SwarmState};
pub use source::LanSource;

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use stdg_depot::Id;

use crate::Error;

const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 77, 77);
const ANNOUNCE_EVERY: Duration = Duration::from_secs(30);
const FORGET_AFTER: Duration = Duration::from_secs(95);
const QUERY_WAIT: Duration = Duration::from_millis(1500);

/// `[download.lan]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanConfig {
    /// UDP port for discovery, and the preferred TCP port for serving.
    pub port: u16,
    /// `host:port` peers asked directly, for networks without multicast.
    pub peers: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Packet {
    v: u8,
    node: u64,
    #[serde(default)]
    port: u16,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    swarms: Vec<SwarmState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    want: Option<Id>,
}

#[derive(Debug)]
struct Peer {
    addr: SocketAddr,
    swarms: Vec<SwarmState>,
    seen: Instant,
}

#[derive(Debug)]
struct Inner {
    node: u64,
    port: u16,
    serving: u16,
    sock: Option<UdpSocket>,
    shares: Shares,
    peers: Mutex<HashMap<u64, Peer>>,
    statics: Vec<String>,
    static_has: Mutex<HashMap<Id, Vec<SocketAddr>>>,
    stop: AtomicBool,
}

/// This machine on the LAN; stops its threads when dropped.
#[derive(Debug)]
pub struct Lan {
    inner: Arc<Inner>,
}

impl Drop for Lan {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::Relaxed);
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn multicast_socket(port: u16) -> std::io::Result<UdpSocket> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    sock.set_reuse_address(true)?;
    sock.set_reuse_port(true)?;
    sock.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port).into())?;
    sock.join_multicast_v4(&GROUP, &Ipv4Addr::UNSPECIFIED)?;
    sock.set_multicast_ttl_v4(1)?;
    sock.set_multicast_loop_v4(true)?;
    sock.set_read_timeout(Some(Duration::from_millis(500)))?;
    Ok(sock.into())
}

impl Lan {
    /// Joins the LAN; with `serve`, also offers `shares` to peers.
    pub fn start(config: &LanConfig, shares: Shares, serve: bool) -> Result<Self, Error> {
        let serving = if serve {
            server::start(config.port, &shares, 8)?
        } else {
            0
        };
        let sock = match multicast_socket(config.port) {
            Ok(s) => Some(s),
            Err(e) => {
                tracing::warn!("LAN discovery off (multicast on port {}: {e})", config.port);
                None
            }
        };
        let mut node = [0u8; 8];
        getrandom::fill(&mut node).map_err(|e| Error::Http(format!("random: {e}")))?;
        let inner = Arc::new(Inner {
            node: u64::from_le_bytes(node),
            port: config.port,
            serving,
            sock,
            shares,
            peers: Mutex::new(HashMap::new()),
            statics: config.peers.clone(),
            static_has: Mutex::new(HashMap::new()),
            stop: AtomicBool::new(false),
        });
        if inner.sock.is_some() {
            let recv = Arc::clone(&inner);
            std::thread::spawn(move || recv.receive());
            if serve {
                let announce = Arc::clone(&inner);
                std::thread::spawn(move || announce.announce_loop());
            }
        }
        Ok(Self { inner })
    }

    /// The TCP port peers download from, if serving.
    pub fn serving_port(&self) -> Option<u16> {
        (self.inner.serving != 0).then_some(self.inner.serving)
    }

    /// Asks the LAN who has `manifest`, waiting briefly for answers.
    pub fn query(&self, manifest: &Id) {
        let inner = &self.inner;
        inner.send(&Packet {
            v: 1,
            node: inner.node,
            port: inner.serving,
            swarms: Vec::new(),
            want: Some(*manifest),
        });
        let found: Vec<SocketAddr> = inner
            .statics
            .iter()
            .filter_map(|p| {
                let addr = std::net::ToSocketAddrs::to_socket_addrs(p).ok()?.next()?;
                source::peer_has(addr, manifest).then_some(addr)
            })
            .collect();
        lock(&inner.static_has).insert(*manifest, found);
        let start = Instant::now();
        while start.elapsed() < QUERY_WAIT && self.peers_with(manifest).is_empty() {
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Peers with every chunk of `manifest`.
    pub fn peers_with(&self, manifest: &Id) -> Vec<SocketAddr> {
        let inner = &self.inner;
        let mut out: Vec<SocketAddr> = lock(&inner.peers)
            .values()
            .filter(|p| p.seen.elapsed() < FORGET_AFTER)
            .filter(|p| {
                p.swarms
                    .iter()
                    .any(|s| s.manifest == *manifest && s.complete())
            })
            .map(|p| p.addr)
            .collect();
        for addr in lock(&inner.static_has).get(manifest).into_iter().flatten() {
            if !out.contains(addr) {
                out.push(*addr);
            }
        }
        out
    }
}

impl Inner {
    fn send(&self, packet: &Packet) {
        let Some(sock) = &self.sock else { return };
        let Ok(bytes) = serde_json::to_vec(packet) else {
            return;
        };
        if let Err(e) = sock.send_to(&bytes, SocketAddrV4::new(GROUP, self.port)) {
            tracing::debug!("LAN announce: {e}");
        }
    }

    fn announce(&self) {
        let swarms = self.shares.states();
        if self.serving != 0 && !swarms.is_empty() {
            self.send(&Packet {
                v: 1,
                node: self.node,
                port: self.serving,
                swarms,
                want: None,
            });
        }
    }

    fn announce_loop(&self) {
        let mut last: Option<Instant> = None;
        while !self.stop.load(Ordering::Relaxed) {
            if last.is_none_or(|t| t.elapsed() >= ANNOUNCE_EVERY) {
                self.announce();
                last = Some(Instant::now());
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    fn receive(&self) {
        let Some(sock) = &self.sock else { return };
        let mut buf = vec![0u8; 65_536];
        while !self.stop.load(Ordering::Relaxed) {
            let Ok((len, from)) = sock.recv_from(&mut buf) else {
                continue;
            };
            let Ok(packet) = serde_json::from_slice::<Packet>(&buf[..len]) else {
                continue;
            };
            if packet.v != 1 || packet.node == self.node {
                continue;
            }
            if let Some(want) = packet.want {
                if self.shares.get(&want).is_some() {
                    self.announce();
                }
                continue;
            }
            if packet.port == 0 {
                continue;
            }
            let addr = SocketAddr::new(from.ip(), packet.port);
            lock(&self.peers).insert(
                packet.node,
                Peer {
                    addr,
                    swarms: packet.swarms,
                    seen: Instant::now(),
                },
            );
        }
    }
}
