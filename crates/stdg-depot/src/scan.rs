use std::fs::File;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::{ChunkRef, Error, FileEntry, Link, Manifest, chunk_reader};

/// Receives each chunk while scanning.
pub type ChunkSink<'a> = dyn Fn(&ChunkRef, &[u8]) -> Result<(), Error> + Sync + 'a;

/// Builds the manifest of `dir`, handing every chunk to `sink` from `threads` threads.
pub fn scan(
    dir: &Path,
    game: &str,
    version: &str,
    threads: usize,
    sink: &ChunkSink<'_>,
) -> Result<Manifest, Error> {
    let mut found = Found::default();
    walk(dir, "", &mut found)?;
    let next = AtomicUsize::new(0);
    let entries: Mutex<Vec<Option<FileEntry>>> = Mutex::new(vec![None; found.files.len()]);
    let failure: Mutex<Option<Error>> = Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..threads.max(1) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some((rel, path, executable)) = found.files.get(i) else {
                        break;
                    };
                    let done = File::open(path)
                        .map_err(Error::io(path))
                        .and_then(|f| chunk_reader(f, sink));
                    match done {
                        Ok((size, chunks)) => {
                            lock(&entries)[i] = Some(FileEntry {
                                path: rel.clone(),
                                size,
                                executable: *executable,
                                chunks,
                            });
                        }
                        Err(e) => {
                            lock(&failure).get_or_insert(e);
                            next.store(usize::MAX / 2, Ordering::Relaxed);
                            break;
                        }
                    }
                }
            });
        }
    });
    if let Some(e) = lock(&failure).take() {
        return Err(e);
    }
    let files = std::mem::take(&mut *lock(&entries))
        .into_iter()
        .flatten()
        .collect();
    let manifest = Manifest {
        game: game.to_string(),
        version: version.to_string(),
        files,
        links: found.links,
        dirs: found.dirs,
    };
    manifest.validate()?;
    Ok(manifest)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Default)]
struct Found {
    files: Vec<(String, PathBuf, bool)>,
    links: Vec<Link>,
    dirs: Vec<String>,
}

fn walk(dir: &Path, rel: &str, found: &mut Found) -> Result<(), Error> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .map_err(Error::io(dir))?
        .collect::<Result<_, _>>()
        .map_err(Error::io(dir))?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    if entries.is_empty() && !rel.is_empty() {
        found.dirs.push(rel.to_string());
    }
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| Error::Corrupt(format!("{}: name is not UTF-8", path.display())))?;
        let child = if rel.is_empty() {
            name.to_string()
        } else {
            format!("{rel}/{name}")
        };
        let meta = std::fs::symlink_metadata(&path).map_err(Error::io(&path))?;
        if meta.is_dir() {
            walk(&path, &child, found)?;
        } else if meta.is_symlink() {
            let target = std::fs::read_link(&path).map_err(Error::io(&path))?;
            let target = target.to_str().ok_or_else(|| {
                Error::Corrupt(format!("{}: link target is not UTF-8", path.display()))
            })?;
            found.links.push(Link {
                path: child,
                target: target.to_string(),
            });
        } else if meta.is_file() {
            found
                .files
                .push((child, path, meta.permissions().mode() & 0o111 != 0));
        }
    }
    Ok(())
}
