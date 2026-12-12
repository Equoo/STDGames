use std::io::Read;

use fastcdc::v2020::StreamCDC;

use crate::{ChunkRef, Error, Id};

/// Smallest chunk, except at the end of a file.
pub const MIN_CHUNK: u32 = 256 * 1024;
/// Usual chunk size.
pub const AVG_CHUNK: u32 = 1024 * 1024;
/// Largest chunk.
pub const MAX_CHUNK: u32 = 4 * 1024 * 1024;

const LEVEL: i32 = 3;

/// Cuts `reader` into content-defined chunks, handing each to `sink`.
pub fn chunk_reader(
    reader: impl Read,
    mut sink: impl FnMut(&ChunkRef, &[u8]) -> Result<(), Error>,
) -> Result<(u64, Vec<ChunkRef>), Error> {
    let mut size = 0;
    let mut chunks = Vec::new();
    for piece in StreamCDC::new(
        reader,
        MIN_CHUNK as usize,
        AVG_CHUNK as usize,
        MAX_CHUNK as usize,
    ) {
        let piece = piece.map_err(|e| match e {
            fastcdc::v2020::Error::IoError(e) => Error::Io {
                path: "<chunking>".into(),
                source: e,
            },
            other => Error::Corrupt(other.to_string()),
        })?;
        let chunk = ChunkRef {
            id: Id::of(&piece.data),
            size: u32::try_from(piece.length)
                .map_err(|_| Error::Corrupt("chunk too big".into()))?,
        };
        sink(&chunk, &piece.data)?;
        size += piece.length as u64;
        chunks.push(chunk);
    }
    Ok((size, chunks))
}

/// A chunk compressed for storage on the game server.
pub fn pack(raw: &[u8]) -> Result<Vec<u8>, Error> {
    zstd::bulk::compress(raw, LEVEL).map_err(|e| Error::Corrupt(format!("zstd: {e}")))
}

/// A stored chunk decompressed and checked against `chunk`.
pub fn unpack(packed: &[u8], chunk: &ChunkRef) -> Result<Vec<u8>, Error> {
    let raw = zstd::bulk::decompress(packed, chunk.size as usize)
        .map_err(|e| Error::Corrupt(format!("chunk {}: {e}", chunk.id)))?;
    verify(chunk, &raw)?;
    Ok(raw)
}

/// Checks that `raw` is the content of `chunk`.
pub fn verify(chunk: &ChunkRef, raw: &[u8]) -> Result<(), Error> {
    if raw.len() != chunk.size as usize || Id::of(raw) != chunk.id {
        return Err(Error::Corrupt(format!(
            "chunk {} does not match its content",
            chunk.id
        )));
    }
    Ok(())
}
