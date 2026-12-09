//! The format games are published and downloaded in: manifests listing each
//! file's chunks, with chunks named by their BLAKE3 hash.

mod chunk;
mod id;
mod manifest;
mod scan;

pub use chunk::{AVG_CHUNK, MAX_CHUNK, MIN_CHUNK, chunk_reader, pack, unpack, verify};
pub use id::Id;
pub use manifest::{ChunkRef, FileEntry, Link, Manifest, check_path};
pub use scan::{ChunkSink, scan};

use std::path::PathBuf;

/// A failure reading, writing or checking depot data.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A file could not be read or written.
    #[error("{}: {source}", path.display())]
    Io {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        source: std::io::Error,
    },
    /// Data does not match its id, or is malformed.
    #[error("{0}")]
    Corrupt(String),
}

impl Error {
    pub(crate) fn io(path: impl Into<PathBuf>) -> impl FnOnce(std::io::Error) -> Self {
        let path = path.into();
        move |source| Self::Io { path, source }
    }
}

#[cfg(test)]
mod tests;
