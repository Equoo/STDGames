use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::{Error, Id};

/// One version of a game: its files and their chunks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// The game's id on the server, e.g. `repo`.
    pub game: String,
    /// A label for this version.
    pub version: String,
    /// Regular files, sorted by path.
    pub files: Vec<FileEntry>,
    /// Symbolic links.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<Link>,
    /// Empty directories.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dirs: Vec<String>,
}

/// A regular file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// Relative, `/`-separated.
    pub path: String,
    /// Size in bytes.
    pub size: u64,
    /// Has the executable bit.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub executable: bool,
    /// Its chunks, in order.
    pub chunks: Vec<ChunkRef>,
}

/// A chunk of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ChunkRef {
    /// BLAKE3 of its content.
    pub id: Id,
    /// Its size in bytes.
    pub size: u32,
}

/// A symbolic link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    /// Relative, `/`-separated.
    pub path: String,
    /// What it points to, as stored.
    pub target: String,
}

impl Manifest {
    /// The bytes stored and served; their hash is the manifest's id.
    pub fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }

    /// The manifest's id.
    pub fn id(&self) -> Id {
        Id::of(&self.to_bytes())
    }

    /// Parses `bytes`, checked against `id` and for safe paths.
    pub fn from_bytes(bytes: &[u8], id: &Id) -> Result<Self, Error> {
        if Id::of(bytes) != *id {
            return Err(Error::Corrupt(format!(
                "manifest {id} does not match its content"
            )));
        }
        let manifest: Self = serde_json::from_slice(bytes)
            .map_err(|e| Error::Corrupt(format!("manifest {id}: {e}")))?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Checks paths and that each file's chunks add up to its size.
    pub fn validate(&self) -> Result<(), Error> {
        let paths = self
            .files
            .iter()
            .map(|f| &f.path)
            .chain(self.links.iter().map(|l| &l.path))
            .chain(&self.dirs);
        let mut seen = HashSet::new();
        for path in paths {
            check_path(path)?;
            if !seen.insert(path.as_str()) {
                return Err(Error::Corrupt(format!("{path}: listed twice")));
            }
        }
        // A path through a link could write outside the install folder.
        let links: HashSet<&str> = self.links.iter().map(|l| l.path.as_str()).collect();
        for path in seen {
            let mut parts = path.match_indices('/');
            if parts.any(|(i, _)| links.contains(&path[..i])) {
                return Err(Error::Corrupt(format!("{path}: inside a link")));
            }
        }
        for f in &self.files {
            if f.chunks.iter().map(|c| u64::from(c.size)).sum::<u64>() != f.size {
                return Err(Error::Corrupt(format!(
                    "{}: chunks do not add up to its size",
                    f.path
                )));
            }
        }
        Ok(())
    }

    /// Total size of the files.
    pub fn size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }

    /// Each distinct chunk once, in file order.
    pub fn unique_chunks(&self) -> Vec<ChunkRef> {
        let mut seen = HashSet::new();
        self.files
            .iter()
            .flat_map(|f| &f.chunks)
            .filter(|c| seen.insert(c.id))
            .copied()
            .collect()
    }
}

/// Refuses paths that could leave the install folder.
pub fn check_path(path: &str) -> Result<(), Error> {
    let bad = path.is_empty()
        || path.starts_with('/')
        || path.contains('\\')
        || path.contains('\0')
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..");
    if bad {
        return Err(Error::Corrupt(format!("unsafe path {path:?}")));
    }
    Ok(())
}
