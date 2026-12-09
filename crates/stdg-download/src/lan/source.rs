//! Chunks from LAN peers first, the game server when no peer can give them.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use stdg_depot::{ChunkRef, Id};
use ureq::Agent;

use super::Lan;
use crate::{Error, GameIndex, Source};

fn agent() -> &'static Agent {
    static AGENT: OnceLock<Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(2)))
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .build()
            .into()
    })
}

/// Whether the peer at `addr` has all of `manifest`.
pub(crate) fn peer_has(addr: SocketAddr, manifest: &Id) -> bool {
    agent()
        .get(format!("http://{addr}/v1/has/{manifest}"))
        .call()
        .is_ok_and(|r| r.status() == 200)
}

fn fetch(addr: SocketAddr, manifest: &Id, chunk: &ChunkRef) -> Result<Vec<u8>, String> {
    let mut resp = agent()
        .get(format!("http://{addr}/v1/chunks/{manifest}/{}", chunk.id))
        .call()
        .map_err(|e| e.to_string())?;
    if resp.status() != 200 {
        return Err(format!("HTTP {}", resp.status()));
    }
    let raw = resp
        .body_mut()
        .with_config()
        .limit(u64::from(chunk.size) + 1)
        .read_to_vec()
        .map_err(|e| e.to_string())?;
    stdg_depot::verify(chunk, &raw).map_err(|e| e.to_string())?;
    Ok(raw)
}

/// A source asking LAN peers before `server`.
#[derive(Debug)]
pub struct LanSource<'a, S> {
    lan: &'a Lan,
    server: &'a S,
    manifest: Mutex<Option<Id>>,
    bad: Mutex<HashSet<SocketAddr>>,
    next: AtomicUsize,
    /// Bytes from peers.
    pub from_lan: AtomicU64,
    /// Bytes from the game server.
    pub from_server: AtomicU64,
}

impl<'a, S: Source> LanSource<'a, S> {
    /// Peers of `lan`, then `server`.
    pub fn new(lan: &'a Lan, server: &'a S) -> Self {
        Self {
            lan,
            server,
            manifest: Mutex::new(None),
            bad: Mutex::new(HashSet::new()),
            next: AtomicUsize::new(0),
            from_lan: AtomicU64::new(0),
            from_server: AtomicU64::new(0),
        }
    }

    fn ask_peers(&self, manifest: &Id, chunk: &ChunkRef) -> Option<Vec<u8>> {
        let peers: Vec<SocketAddr> = {
            let bad = self.bad.lock().unwrap_or_else(PoisonError::into_inner);
            self.lan
                .peers_with(manifest)
                .into_iter()
                .filter(|p| !bad.contains(p))
                .collect()
        };
        let start = self.next.fetch_add(1, Ordering::Relaxed);
        for i in 0..peers.len() {
            let peer = peers[(start + i) % peers.len()];
            match fetch(peer, manifest, chunk) {
                Ok(raw) => return Some(raw),
                Err(e) => {
                    tracing::info!("LAN peer {peer}: {e}; not asking it again");
                    self.bad
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(peer);
                }
            }
        }
        None
    }
}

impl<S: Source> Source for LanSource<'_, S> {
    fn index(&self, game: &str) -> Result<GameIndex, Error> {
        self.server.index(game)
    }

    fn manifest(&self, id: &Id) -> Result<Vec<u8>, Error> {
        self.server.manifest(id)
    }

    fn want(&self, manifest: &Id) {
        *self.manifest.lock().unwrap_or_else(PoisonError::into_inner) = Some(*manifest);
        self.lan.query(manifest);
    }

    fn chunk(&self, chunk: &ChunkRef) -> Result<Vec<u8>, Error> {
        let manifest = *self.manifest.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(m) = manifest
            && let Some(raw) = self.ask_peers(&m, chunk)
        {
            self.from_lan.fetch_add(raw.len() as u64, Ordering::Relaxed);
            return Ok(raw);
        }
        let raw = self.server.chunk(chunk)?;
        self.from_server
            .fetch_add(raw.len() as u64, Ordering::Relaxed);
        Ok(raw)
    }
}
