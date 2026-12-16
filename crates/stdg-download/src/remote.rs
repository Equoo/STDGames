//! The game server's HTTP API.

use std::time::Duration;

use serde::Deserialize;
use stdg_depot::{ChunkRef, Id, Manifest};
use ureq::Agent;

use crate::Error;

const ATTEMPTS: u32 = 4;

/// A game's published versions.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GameIndex {
    /// The manifest to install.
    pub latest: Id,
    /// Every kept version, newest last.
    pub versions: Vec<Release>,
}

/// One published version.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Release {
    /// Its label.
    pub version: String,
    /// Its manifest.
    pub manifest: Id,
    /// Size of its files.
    pub size: u64,
}

/// Where manifests and chunks come from.
pub trait Source: Sync {
    /// A game's index.
    fn index(&self, game: &str) -> Result<GameIndex, Error>;
    /// A manifest's bytes, unchecked.
    fn manifest(&self, id: &Id) -> Result<Vec<u8>, Error>;
    /// A chunk's raw content, checked.
    fn chunk(&self, chunk: &ChunkRef) -> Result<Vec<u8>, Error>;
    /// Called once the version to fetch is known.
    fn want(&self, _manifest: &Id) {}
}

/// Timeout of one request to the game server (a chunk at most).
pub const TIMEOUT: Duration = Duration::from_secs(120);

/// The game server.
#[derive(Clone)]
pub struct Remote {
    server: String,
    agent: Agent,
}

impl std::fmt::Debug for Remote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Remote")
            .field("server", &self.server)
            .finish_non_exhaustive()
    }
}

impl Remote {
    /// The server at `server` (e.g. `https://games.example.org`),
    /// trusting Mozilla's roots only.
    pub fn new(server: &str) -> Self {
        Self::with_agent(server, stdg_net::http_agent(TIMEOUT, &[]))
    }

    /// [`Remote::new`] through `agent`, e.g. one trusting a LAN CA
    /// ([`stdg_net::http_agent`]).
    pub fn with_agent(server: &str, agent: Agent) -> Self {
        Self {
            server: server.trim_end_matches('/').to_string(),
            agent,
        }
    }

    fn get(&self, path: &str, what: &str) -> Result<Vec<u8>, Error> {
        let url = format!("{}{path}", self.server);
        let mut wait = Duration::from_millis(500);
        let mut attempt = 1;
        loop {
            match self.try_get(&url, what) {
                Err(Error::Http(e)) if attempt < ATTEMPTS => {
                    tracing::debug!("{e}; retrying");
                    std::thread::sleep(wait);
                    wait *= 2;
                    attempt += 1;
                }
                other => return other,
            }
        }
    }

    fn try_get(&self, url: &str, what: &str) -> Result<Vec<u8>, Error> {
        let mut resp = self
            .agent
            .get(url)
            .call()
            .map_err(|e| Error::Http(format!("{url}: {e}")))?;
        match resp.status().as_u16() {
            200 => resp
                .body_mut()
                .with_config()
                .limit(64 << 20)
                .read_to_vec()
                .map_err(|e| Error::Http(format!("{url}: {e}"))),
            403 => {
                // gamefetch answers with the address it saw; a proxy may not.
                let body = resp.body_mut().with_config().limit(1 << 10);
                let ip = body.read_to_string().ok();
                Err(Error::Forbidden(ip.and_then(|ip| ip.trim().parse().ok())))
            }
            404 => Err(Error::NotFound(what.to_string())),
            code => Err(Error::Http(format!("{url}: HTTP {code}"))),
        }
    }

    /// The games on the server: `(game, latest version, size)`.
    pub fn games(&self) -> Result<Vec<(String, String, u64)>, Error> {
        #[derive(Deserialize)]
        struct Entry {
            game: String,
            version: Option<String>,
            size: Option<u64>,
        }
        let bytes = self.get("/v1/games", "game list")?;
        let list: Vec<Entry> =
            serde_json::from_slice(&bytes).map_err(|e| Error::Http(format!("game list: {e}")))?;
        Ok(list
            .into_iter()
            .map(|e| (e.game, e.version.unwrap_or_default(), e.size.unwrap_or(0)))
            .collect())
    }
}

impl Source for Remote {
    fn index(&self, game: &str) -> Result<GameIndex, Error> {
        let bytes = self.get(&format!("/v1/games/{game}"), game)?;
        serde_json::from_slice(&bytes).map_err(|e| Error::Http(format!("{game}: {e}")))
    }

    fn manifest(&self, id: &Id) -> Result<Vec<u8>, Error> {
        self.get(&format!("/v1/manifests/{id}"), &format!("manifest {id}"))
    }

    fn chunk(&self, chunk: &ChunkRef) -> Result<Vec<u8>, Error> {
        let mut attempt = 1;
        loop {
            let packed = self.get(
                &format!("/v1/chunks/{}", chunk.id),
                &format!("chunk {}", chunk.id),
            )?;
            match stdg_depot::unpack(&packed, chunk) {
                Err(e) if attempt < ATTEMPTS => {
                    tracing::debug!("{e}; retrying");
                    attempt += 1;
                }
                other => return other.map_err(Error::from),
            }
        }
    }
}

/// Fetches and checks a manifest.
pub(crate) fn fetch_manifest(source: &dyn Source, id: &Id) -> Result<(Manifest, Vec<u8>), Error> {
    let bytes = source.manifest(id)?;
    Ok((Manifest::from_bytes(&bytes, id)?, bytes))
}
