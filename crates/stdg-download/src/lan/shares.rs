//! The versions this machine offers to its LAN, and where their chunks are.

use std::collections::HashMap;
use std::fs::File;
use std::os::unix::fs::FileExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use serde::{Deserialize, Serialize};
use stdg_depot::{ChunkRef, Id, Manifest};

use crate::Error;

/// What a machine announces about one version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmState {
    /// The version's manifest.
    pub manifest: Id,
    /// Distinct chunks it has.
    pub have: u32,
    /// Distinct chunks in the version.
    pub total: u32,
}

impl SwarmState {
    /// Has every chunk.
    pub fn complete(&self) -> bool {
        self.have == self.total
    }
}

/// One version's files on this machine.
#[derive(Debug)]
pub struct Share {
    id: Id,
    total: u32,
    locate: HashMap<Id, (PathBuf, u64, ChunkRef)>,
}

impl Share {
    /// An installed version: `manifest` under `root`.
    pub fn complete(id: Id, manifest: &Manifest, root: &Path) -> Self {
        let mut locate = HashMap::new();
        for f in &manifest.files {
            let mut offset = 0;
            for c in &f.chunks {
                locate
                    .entry(c.id)
                    .or_insert_with(|| (root.join(&f.path), offset, *c));
                offset += u64::from(c.size);
            }
        }
        Self {
            id,
            total: u32::try_from(locate.len()).unwrap_or(u32::MAX),
            locate,
        }
    }

    /// The chunk's content, checked; `None` if not part of this version or changed on disk.
    pub fn read(&self, chunk: &Id) -> Option<Vec<u8>> {
        let (path, offset, c) = self.locate.get(chunk)?;
        let mut raw = vec![0; c.size as usize];
        File::open(path)
            .and_then(|f| f.read_exact_at(&mut raw, *offset))
            .ok()?;
        match stdg_depot::verify(c, &raw) {
            Ok(()) => Some(raw),
            Err(e) => {
                tracing::warn!("{}: {e}; not sharing it", path.display());
                None
            }
        }
    }

    fn state(&self) -> SwarmState {
        SwarmState {
            manifest: self.id,
            have: self.total,
            total: self.total,
        }
    }
}

/// The versions offered, shared between the announcer and the peer server.
#[derive(Debug, Clone, Default)]
pub struct Shares(Arc<RwLock<HashMap<Id, Arc<Share>>>>);

impl Shares {
    /// Offers `share`.
    pub fn add(&self, share: Share) {
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(share.id, Arc::new(share));
    }

    /// The share of `manifest`.
    pub fn get(&self, manifest: &Id) -> Option<Arc<Share>> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(manifest)
            .cloned()
    }

    /// What to announce.
    pub fn states(&self) -> Vec<SwarmState> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .map(|s| s.state())
            .collect()
    }

    /// Offers exactly the current version of each game installed under `dir`.
    pub fn sync_installed(&self, dir: &Path) -> Result<(), Error> {
        let mut found = HashMap::new();
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(Error::io(dir)(e)),
        };
        for entry in entries {
            let entry = entry.map_err(Error::io(dir))?;
            let Some(game) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if let Ok(Some(i)) = crate::installed(dir, &game) {
                found.insert(i.id, i);
            }
        }
        let mut map = self.0.write().unwrap_or_else(PoisonError::into_inner);
        map.retain(|id, _| found.contains_key(id));
        for (id, i) in found {
            map.entry(id)
                .or_insert_with(|| Arc::new(Share::complete(id, &i.manifest, &i.dir)));
        }
        Ok(())
    }
}
