//! The published games on disk: plain files any web server could serve.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, bail};
use serde::{Deserialize, Serialize};
use stdg_depot::{Id, Manifest};

/// A game's published versions, newest last.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameIndex {
    /// The game's id.
    pub game: String,
    /// The manifest to install.
    pub latest: Id,
    /// Every kept version.
    pub versions: Vec<Release>,
}

/// One published version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    /// Its label.
    pub version: String,
    /// Its manifest.
    pub manifest: Id,
    /// When it was published, in Unix seconds.
    pub published: u64,
    /// Size of its files.
    pub size: u64,
}

/// What `publish` did.
#[derive(Debug)]
pub struct Published {
    /// The new manifest.
    pub manifest: Id,
    /// The game's size.
    pub size: u64,
    /// Chunks added to the library.
    pub new_chunks: u64,
    /// Their compressed size.
    pub new_bytes: u64,
    /// The same content was already the latest version.
    pub unchanged: bool,
}

/// What `gc` removed.
#[derive(Debug, Default)]
pub struct Collected {
    /// Versions dropped from the game indexes.
    pub versions: usize,
    /// Manifest files deleted.
    pub manifests: usize,
    /// Chunk files deleted.
    pub chunks: usize,
    /// Bytes freed by the chunks.
    pub bytes: u64,
}

/// A library folder.
#[derive(Debug, Clone)]
pub struct Library {
    root: PathBuf,
}

impl Library {
    /// The library at `root`, created if missing.
    pub fn open(root: &Path) -> anyhow::Result<Self> {
        for dir in ["games", "manifests", "chunks"] {
            std::fs::create_dir_all(root.join(dir))
                .with_context(|| format!("creating {}", root.join(dir).display()))?;
        }
        Ok(Self {
            root: root.to_path_buf(),
        })
    }

    /// The folder holding the game indexes.
    pub fn games_dir(&self) -> PathBuf {
        self.root.join("games")
    }

    /// `games/<game>.json`.
    pub fn index_path(&self, game: &str) -> PathBuf {
        self.root.join("games").join(format!("{game}.json"))
    }

    /// `manifests/<id>.json`.
    pub fn manifest_path(&self, id: &Id) -> PathBuf {
        self.root.join("manifests").join(format!("{id}.json"))
    }

    /// `chunks/<first two hex digits>/<id>.zst`.
    pub fn chunk_path(&self, id: &Id) -> PathBuf {
        let hex = id.to_string();
        self.root
            .join("chunks")
            .join(&hex[..2])
            .join(format!("{hex}.zst"))
    }

    /// `tokens.toml`.
    pub fn tokens_path(&self) -> PathBuf {
        self.root.join("tokens.toml")
    }

    /// The published games, sorted.
    pub fn games(&self) -> anyhow::Result<Vec<String>> {
        let mut games = Vec::new();
        for entry in std::fs::read_dir(self.games_dir())? {
            let name = entry?.file_name();
            if let Some(game) = name.to_str().and_then(|n| n.strip_suffix(".json")) {
                games.push(game.to_string());
            }
        }
        games.sort();
        Ok(games)
    }

    /// A game's index, if published.
    pub fn index(&self, game: &str) -> anyhow::Result<Option<GameIndex>> {
        let path = self.index_path(game);
        match std::fs::read(&path) {
            Ok(bytes) => Ok(Some(
                serde_json::from_slice(&bytes).with_context(|| path.display().to_string())?,
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).context(path.display().to_string()),
        }
    }

    /// A stored manifest.
    pub fn manifest(&self, id: &Id) -> anyhow::Result<Manifest> {
        let path = self.manifest_path(id);
        let bytes = std::fs::read(&path).with_context(|| path.display().to_string())?;
        Ok(Manifest::from_bytes(&bytes, id)?)
    }

    fn lock(&self) -> anyhow::Result<File> {
        let path = self.root.join(".lock");
        let file = File::create(&path).with_context(|| path.display().to_string())?;
        file.lock()
            .with_context(|| format!("locking {}", path.display()))?;
        Ok(file)
    }

    /// Adds `dir` as the latest version of `game`.
    pub fn publish(
        &self,
        game: &str,
        version: &str,
        dir: &Path,
        threads: usize,
    ) -> anyhow::Result<Published> {
        check_game(game)?;
        let _lock = self.lock()?;
        let new_chunks = AtomicU64::new(0);
        let new_bytes = AtomicU64::new(0);
        let manifest = stdg_depot::scan(dir, game, version, threads, &|chunk, raw| {
            let path = self.chunk_path(&chunk.id);
            if path.exists() {
                return Ok(());
            }
            let packed = stdg_depot::pack(raw)?;
            write_atomic(&path, &packed).map_err(|source| stdg_depot::Error::Io {
                path: path.clone(),
                source,
            })?;
            new_chunks.fetch_add(1, Ordering::Relaxed);
            new_bytes.fetch_add(packed.len() as u64, Ordering::Relaxed);
            Ok(())
        })
        .with_context(|| format!("reading {}", dir.display()))?;
        let id = manifest.id();
        let size = manifest.size();
        let path = self.manifest_path(&id);
        write_atomic(&path, &manifest.to_bytes()).with_context(|| path.display().to_string())?;

        let mut index = self.index(game)?.unwrap_or_else(|| GameIndex {
            game: game.to_string(),
            latest: id,
            versions: Vec::new(),
        });
        let unchanged = index.versions.last().is_some_and(|v| v.manifest == id);
        if !unchanged {
            index.versions.retain(|v| v.manifest != id);
            index.versions.push(Release {
                version: version.to_string(),
                manifest: id,
                published: now(),
                size,
            });
            index.latest = id;
            self.write_index(&index)?;
        }
        Ok(Published {
            manifest: id,
            size,
            new_chunks: new_chunks.into_inner(),
            new_bytes: new_bytes.into_inner(),
            unchanged,
        })
    }

    fn write_index(&self, index: &GameIndex) -> anyhow::Result<()> {
        let path = self.index_path(&index.game);
        let text = serde_json::to_vec_pretty(index)?;
        write_atomic(&path, &text).with_context(|| path.display().to_string())
    }

    /// Keeps the last `keep` versions of each game, then deletes what no kept version uses.
    pub fn gc(&self, keep: usize) -> anyhow::Result<Collected> {
        let _lock = self.lock()?;
        let mut out = Collected::default();
        let mut manifests = HashSet::new();
        for game in self.games()? {
            let Some(mut index) = self.index(&game)? else {
                continue;
            };
            let drop = index.versions.len().saturating_sub(keep.max(1));
            if drop > 0 {
                index.versions.drain(..drop);
                out.versions += drop;
                self.write_index(&index)?;
            }
            manifests.extend(index.versions.iter().map(|v| v.manifest));
        }
        let mut chunks = HashSet::new();
        for id in &manifests {
            chunks.extend(self.manifest(id)?.unique_chunks().into_iter().map(|c| c.id));
        }
        for entry in std::fs::read_dir(self.root.join("manifests"))? {
            let path = entry?.path();
            if stem_id(&path, ".json").is_some_and(|id| !manifests.contains(&id)) {
                std::fs::remove_file(&path)?;
                out.manifests += 1;
            }
        }
        for bucket in std::fs::read_dir(self.root.join("chunks"))? {
            for entry in std::fs::read_dir(bucket?.path())? {
                let entry = entry?;
                let path = entry.path();
                let stale = stem_id(&path, ".zst").is_none_or(|id| !chunks.contains(&id));
                if stale {
                    out.bytes += entry.metadata()?.len();
                    std::fs::remove_file(&path)?;
                    out.chunks += 1;
                }
            }
        }
        Ok(out)
    }

    /// Which games use each manifest and chunk, for access checks.
    pub fn access(&self) -> anyhow::Result<Access> {
        let mut access = Access::default();
        for game in self.games()? {
            let Some(index) = self.index(&game)? else {
                continue;
            };
            let slot = u32::try_from(access.games.len())?;
            access.games.push(game);
            for v in &index.versions {
                access.manifests.entry(v.manifest).or_default().push(slot);
                for chunk in self.manifest(&v.manifest)?.unique_chunks() {
                    let games = access.chunks.entry(chunk.id).or_default();
                    if !games.contains(&slot) {
                        games.push(slot);
                    }
                }
            }
        }
        Ok(access)
    }
}

/// The games each manifest and chunk belongs to.
#[derive(Debug, Default)]
pub struct Access {
    games: Vec<String>,
    manifests: HashMap<Id, Vec<u32>>,
    chunks: HashMap<Id, Vec<u32>>,
}

impl Access {
    /// Whether a manifest belongs to a game `may` allows.
    pub fn manifest(&self, id: &Id, may: impl Fn(&str) -> bool) -> bool {
        self.allowed(self.manifests.get(id), may)
    }

    /// Whether a chunk belongs to a game `may` allows.
    pub fn chunk(&self, id: &Id, may: impl Fn(&str) -> bool) -> bool {
        self.allowed(self.chunks.get(id), may)
    }

    fn allowed(&self, slots: Option<&Vec<u32>>, may: impl Fn(&str) -> bool) -> bool {
        slots.into_iter().flatten().any(|&slot| {
            usize::try_from(slot)
                .ok()
                .and_then(|i| self.games.get(i))
                .is_some_and(|g| may(g))
        })
    }
}

/// Game ids are lowercase letters, digits, `-`, `_` and `.`.
pub fn check_game(game: &str) -> anyhow::Result<()> {
    let ok = !game.is_empty()
        && !game.starts_with('.')
        && game
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b));
    if !ok {
        bail!("bad game id {game:?}: use lowercase letters, digits, '-', '_' and '.'");
    }
    Ok(())
}

fn stem_id(path: &Path, ext: &str) -> Option<Id> {
    path.file_name()?.to_str()?.strip_suffix(ext)?.parse().ok()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Writes `data` to `path` through a temporary file and a rename.
pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!(
        "tmp.{}.{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut f = File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}
