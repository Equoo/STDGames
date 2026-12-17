//! Installs on disk: `<dir>/<game>/<manifest id>/` with `current` pointing at the one to launch.
//!
//! Next to each version: `<id>.json` (its manifest), `<id>.state` (chunks written, while
//! incomplete) and `<id>.inuse` (shared-locked by launches, so updates keep it).
//!
//! An install takes the chunks it shares with anything else installed in `<dir>` from there.
//! Between packages (marked by `<dir>/<id>/.package`), identical files are hard links.

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::Write as _;
use std::os::unix::fs::{FileExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use stdg_depot::{ChunkRef, Id, Manifest};

use crate::remote::fetch_manifest;
use crate::{Error, Source};

const FLUSH_EVERY: Duration = Duration::from_secs(2);

/// In a package's folder, next to its versions.
const PACKAGE_MARK: &str = ".package";

/// What is installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A game: its files are its own, since it may write to them.
    Game,
    /// Files games use but never change (Proton, a Steam API emulator):
    /// shared with other packages through hard links.
    Package,
}

/// Bytes to fetch and fetched, for showing progress.
#[derive(Debug, Default)]
pub struct Progress {
    /// Distinct chunk bytes of the version.
    pub total: AtomicU64,
    /// Already there when the install started (resumed).
    pub resumed: AtomicU64,
    /// Taken from what is installed: the previous version, other games and packages.
    pub copied: AtomicU64,
    /// Downloaded.
    pub downloaded: AtomicU64,
}

impl Progress {
    /// Bytes done so far.
    pub fn done(&self) -> u64 {
        self.resumed.load(Ordering::Relaxed)
            + self.copied.load(Ordering::Relaxed)
            + self.downloaded.load(Ordering::Relaxed)
    }
}

/// What `install` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The latest version was already installed.
    UpToDate(Id),
    /// `id` is now installed and current.
    Installed {
        /// The new version.
        id: Id,
        /// Its label.
        version: String,
        /// The version it replaced.
        previous: Option<Id>,
    },
}

/// The current version of an installed game.
#[derive(Debug, Clone)]
pub struct Installed {
    /// Its manifest id.
    pub id: Id,
    /// Its manifest.
    pub manifest: Manifest,
    /// Its folder.
    pub dir: PathBuf,
}

/// Keeps a version from being removed while a game runs from it.
#[derive(Debug)]
pub struct InUse {
    _lock: File,
}

fn game_dir(dir: &Path, game: &str) -> Result<PathBuf, Error> {
    if game.contains('/') {
        return Err(stdg_depot::Error::Corrupt(format!("bad game id {game:?}")).into());
    }
    stdg_depot::check_path(game)?;
    Ok(dir.join(game))
}

fn side(gdir: &Path, id: &Id, ext: &str) -> PathBuf {
    gdir.join(format!("{id}.{ext}"))
}

/// The current version of `game` under `dir`, if any.
pub fn installed(dir: &Path, game: &str) -> Result<Option<Installed>, Error> {
    let gdir = game_dir(dir, game)?;
    let link = gdir.join("current");
    let target = match std::fs::read_link(&link) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::io(&link)(e)),
    };
    let Some(id) = target.to_str().and_then(|t| t.parse::<Id>().ok()) else {
        return Ok(None);
    };
    let json = side(&gdir, &id, "json");
    let bytes = std::fs::read(&json).map_err(Error::io(&json))?;
    Ok(Some(Installed {
        id,
        manifest: Manifest::from_bytes(&bytes, &id)?,
        dir: gdir.join(id.to_string()),
    }))
}

impl InUse {
    /// Marks the current version of `game` in use until dropped.
    pub fn hold(dir: &Path, game: &str) -> Result<Option<(Installed, Self)>, Error> {
        let Some(current) = installed(dir, game)? else {
            return Ok(None);
        };
        let path = side(&game_dir(dir, game)?, &current.id, "inuse");
        let file = File::create(&path).map_err(Error::io(&path))?;
        file.lock_shared().map_err(Error::io(&path))?;
        Ok(Some((current, Self { _lock: file })))
    }
}

/// Installs or updates `game` under `dir` to the server's latest version.
pub fn install(
    dir: &Path,
    game: &str,
    source: &dyn Source,
    threads: usize,
    progress: &Progress,
) -> Result<Outcome, Error> {
    install_cancellable(
        dir,
        (game, Kind::Game),
        source,
        threads,
        progress,
        &AtomicBool::new(false),
    )
}

/// [`install`] that stops with [`Error::Cancelled`] soon after `cancel` is set.
///
/// A cancelled install is left like an interrupted one: the chunks written so
/// far are recorded, `current` is untouched, and the next install resumes.
///
/// Once installed as a [`Kind::Package`], it stays one whatever `kind` says.
pub fn install_cancellable(
    dir: &Path,
    (game, kind): (&str, Kind),
    source: &dyn Source,
    threads: usize,
    progress: &Progress,
    cancel: &AtomicBool,
) -> Result<Outcome, Error> {
    let gdir = game_dir(dir, game)?;
    std::fs::create_dir_all(&gdir).map_err(Error::io(&gdir))?;
    let lock_path = gdir.join(".lock");
    let lock = File::create(&lock_path).map_err(Error::io(&lock_path))?;
    lock_or_cancel(&lock, &lock_path, cancel)?;

    check(cancel)?;
    let target = source.index(game)?.latest;
    let mark = gdir.join(PACKAGE_MARK);
    if kind == Kind::Package {
        File::create(&mark).map_err(Error::io(&mark))?;
    }
    let is_package = mark.exists();
    let current = installed(dir, game)?;
    if current.as_ref().is_some_and(|c| c.id == target) {
        remove_old(&gdir, &target)?;
        return Ok(Outcome::UpToDate(target));
    }
    let manifest = local_or_fetch(&gdir, &target, source)?;
    check(cancel)?;
    source.want(&target);
    let root = gdir.join(target.to_string());
    let state_path = side(&gdir, &target, "state");
    let resuming = root.is_dir();
    prepare(&root, &manifest)?;

    let mut job = Job::new(&root, &manifest, &state_path, resuming, cancel);
    let total: u64 = job.chunks.iter().map(|c| u64::from(c.size)).sum();
    progress.total.store(total, Ordering::Relaxed);
    progress.resumed.store(job.done_bytes(), Ordering::Relaxed);

    let donors = donors(dir, game, current.as_ref());
    if is_package {
        job.link_from(&donors, &manifest, progress)?;
    }
    job.copy_from(&donors, progress)?;
    job.download(source, threads, progress)?;
    job.finish(&manifest)?;
    std::fs::remove_file(&state_path).or_else(ignore_missing)?;

    let tmp = gdir.join("current.tmp");
    std::fs::remove_file(&tmp).or_else(ignore_missing)?;
    std::os::unix::fs::symlink(target.to_string(), &tmp).map_err(Error::io(&tmp))?;
    std::fs::rename(&tmp, gdir.join("current")).map_err(Error::io(&tmp))?;
    remove_old(&gdir, &target)?;
    Ok(Outcome::Installed {
        id: target,
        version: manifest.version,
        previous: current.map(|c| c.id),
    })
}

/// Removes `game` entirely; refused while it runs.
pub fn uninstall(dir: &Path, game: &str) -> Result<bool, Error> {
    let gdir = game_dir(dir, game)?;
    if !gdir.is_dir() {
        return Ok(false);
    }
    let lock_path = gdir.join(".lock");
    let lock = File::create(&lock_path).map_err(Error::io(&lock_path))?;
    lock.lock().map_err(Error::io(&lock_path))?;
    let mut held = Vec::new();
    for id in versions(&gdir)? {
        let path = side(&gdir, &id, "inuse");
        match exclusive(&path)? {
            Some(file) => held.push(file),
            None => {
                return Err(Error::Io {
                    path,
                    source: std::io::Error::other("the game is running from this version"),
                });
            }
        }
    }
    std::fs::remove_dir_all(&gdir).map_err(Error::io(&gdir))?;
    Ok(true)
}

fn check(cancel: &AtomicBool) -> Result<(), Error> {
    if cancel.load(Ordering::Relaxed) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

/// Waits for the game's lock (another install of it may hold it), unless cancelled.
fn lock_or_cancel(file: &File, path: &Path, cancel: &AtomicBool) -> Result<(), Error> {
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) => {
                check(cancel)?;
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(TryLockError::Error(e)) => return Err(Error::io(path)(e)),
        }
    }
}

fn ignore_missing(e: std::io::Error) -> Result<(), Error> {
    if e.kind() == std::io::ErrorKind::NotFound {
        Ok(())
    } else {
        Err(Error::Io {
            path: PathBuf::new(),
            source: e,
        })
    }
}

fn local_or_fetch(gdir: &Path, id: &Id, source: &dyn Source) -> Result<Manifest, Error> {
    let json = side(gdir, id, "json");
    if let Ok(bytes) = std::fs::read(&json)
        && let Ok(m) = Manifest::from_bytes(&bytes, id)
    {
        return Ok(m);
    }
    let (manifest, bytes) = fetch_manifest(source, id)?;
    write_atomic(&json, &bytes)?;
    Ok(manifest)
}

fn write_atomic(path: &Path, data: &[u8]) -> Result<(), Error> {
    let tmp = path.with_extension("tmp");
    let mut f = File::create(&tmp).map_err(Error::io(&tmp))?;
    f.write_all(data).map_err(Error::io(&tmp))?;
    f.sync_all().map_err(Error::io(&tmp))?;
    std::fs::rename(&tmp, path).map_err(Error::io(path))
}

/// Creates the folders, links and full-size files of `manifest` under `root`.
fn prepare(root: &Path, manifest: &Manifest) -> Result<(), Error> {
    std::fs::create_dir_all(root).map_err(Error::io(root))?;
    for d in &manifest.dirs {
        let path = root.join(d);
        std::fs::create_dir_all(&path).map_err(Error::io(&path))?;
    }
    for f in &manifest.files {
        let path = root.join(&f.path);
        // Resuming: not opened again, it may be linked to a program that runs.
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() == f.size) {
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(Error::io(parent))?;
        }
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(Error::io(&path))?;
        file.set_len(f.size).map_err(Error::io(&path))?;
    }
    for l in &manifest.links {
        let path = root.join(&l.path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(Error::io(parent))?;
        }
        std::fs::remove_file(&path).or_else(ignore_missing)?;
        std::os::unix::fs::symlink(&l.target, &path).map_err(Error::io(&path))?;
    }
    Ok(())
}

/// Something installed that may hold files or chunks of another version.
struct Donor {
    installed: Installed,
    /// A package: its files may be linked.
    linkable: bool,
}

/// `current`, then every other game and package under `dir`. One that cannot
/// be read is left out: its chunks are downloaded instead.
fn donors(dir: &Path, game: &str, current: Option<&Installed>) -> Vec<Donor> {
    let linkable = |name: &str| dir.join(name).join(PACKAGE_MARK).exists();
    let mut out: Vec<Donor> = current
        .map(|c| Donor {
            installed: c.clone(),
            linkable: linkable(game),
        })
        .into_iter()
        .collect();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|n| *n != game) else {
            continue;
        };
        if let Ok(Some(installed)) = installed(dir, name) {
            out.push(Donor {
                installed,
                linkable: linkable(name),
            });
        }
    }
    out
}

/// Whether the file at `path` is exactly `chunks`.
fn holds(path: &Path, chunks: &[ChunkRef]) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    let size: u64 = chunks.iter().map(|c| u64::from(c.size)).sum();
    if !file.metadata().is_ok_and(|m| m.len() == size) {
        return false;
    }
    let mut offset = 0;
    chunks.iter().all(|c| {
        let mut raw = vec![0; c.size as usize];
        let read = file.read_exact_at(&mut raw, offset);
        offset += u64::from(c.size);
        read.is_ok() && stdg_depot::verify(c, &raw).is_ok()
    })
}

/// Puts a hard link to `from` in place of `to`; `false` when it cannot
/// (another disk, too many links).
fn link_over(from: &Path, to: &Path) -> bool {
    let mut tmp = to.as_os_str().to_owned();
    tmp.push(".stdg-link");
    let tmp = PathBuf::from(tmp);
    let linked = std::fs::hard_link(from, &tmp).is_ok() && std::fs::rename(&tmp, to).is_ok();
    // A rename onto the same inode does nothing and leaves `tmp`.
    let _ = std::fs::remove_file(&tmp);
    linked
}

/// The distinct chunks of a version, where each goes, and which are written.
struct Job<'a> {
    files: Vec<PathBuf>,
    /// Files that are links to another package's: never written.
    linked: Vec<bool>,
    chunks: Vec<ChunkRef>,
    places: Vec<Vec<(usize, u64)>>,
    done: Mutex<Vec<bool>>,
    dirty: Mutex<HashSet<usize>>,
    /// When the last flush ended; locked during one.
    flushed: Mutex<Instant>,
    state_path: &'a Path,
    cancel: &'a AtomicBool,
}

impl<'a> Job<'a> {
    fn new(
        root: &'a Path,
        manifest: &Manifest,
        state_path: &'a Path,
        resuming: bool,
        cancel: &'a AtomicBool,
    ) -> Self {
        let mut index: HashMap<Id, usize> = HashMap::new();
        let mut chunks = Vec::new();
        let mut places: Vec<Vec<(usize, u64)>> = Vec::new();
        for (fi, f) in manifest.files.iter().enumerate() {
            let mut offset = 0;
            for c in &f.chunks {
                let i = *index.entry(c.id).or_insert_with(|| {
                    chunks.push(*c);
                    places.push(Vec::new());
                    chunks.len() - 1
                });
                places[i].push((fi, offset));
                offset += u64::from(c.size);
            }
        }
        let saved = if resuming {
            std::fs::read(state_path).unwrap_or_default()
        } else {
            Vec::new()
        };
        let done = if saved.len() == chunks.len() {
            saved.iter().map(|b| *b == 1).collect()
        } else {
            vec![false; chunks.len()]
        };
        Self {
            files: manifest.files.iter().map(|f| root.join(&f.path)).collect(),
            linked: vec![false; manifest.files.len()],
            chunks,
            places,
            done: Mutex::new(done),
            dirty: Mutex::new(HashSet::new()),
            flushed: Mutex::new(Instant::now()),
            state_path,
            cancel,
        }
    }

    fn done_bytes(&self) -> u64 {
        let done = lock(&self.done);
        self.chunks
            .iter()
            .zip(done.iter())
            .filter(|(_, d)| **d)
            .map(|(c, _)| u64::from(c.size))
            .sum()
    }

    fn todo(&self) -> Vec<usize> {
        let done = lock(&self.done);
        (0..self.chunks.len()).filter(|i| !done[*i]).collect()
    }

    fn write(&self, i: usize, raw: &[u8]) -> Result<(), Error> {
        for &(fi, offset) in &self.places[i] {
            if self.linked[fi] {
                continue;
            }
            let path = &self.files[fi];
            let file = OpenOptions::new()
                .write(true)
                .open(path)
                .map_err(Error::io(path))?;
            file.write_all_at(raw, offset).map_err(Error::io(path))?;
            lock(&self.dirty).insert(fi);
        }
        lock(&self.done)[i] = true;
        // Held by a thread that flushes: this one goes on downloading.
        match self.flushed.try_lock() {
            Ok(mut last) if last.elapsed() >= FLUSH_EVERY => self.flush_locked(&mut last),
            _ => Ok(()),
        }
    }

    /// Makes the written chunks durable, then records them for a resume.
    fn flush(&self) -> Result<(), Error> {
        self.flush_locked(&mut lock(&self.flushed))
    }

    /// One at a time: two would rename the same temporary file, and one could
    /// record chunks the other has not made durable yet.
    fn flush_locked(&self, last: &mut Instant) -> Result<(), Error> {
        let snapshot: Vec<u8> = lock(&self.done).iter().map(|d| u8::from(*d)).collect();
        let dirty: Vec<usize> = lock(&self.dirty).drain().collect();
        for fi in dirty {
            let path = &self.files[fi];
            File::open(path)
                .and_then(|f| f.sync_data())
                .map_err(Error::io(path))?;
        }
        write_atomic(self.state_path, &snapshot)?;
        *last = Instant::now();
        Ok(())
    }

    /// Links the files other packages have, so each is on the disk once.
    fn link_from(
        &mut self,
        donors: &[Donor],
        manifest: &Manifest,
        progress: &Progress,
    ) -> Result<(), Error> {
        let mut at: HashMap<(bool, &[ChunkRef]), PathBuf> = HashMap::new();
        for donor in donors.iter().filter(|d| d.linkable) {
            for f in &donor.installed.manifest.files {
                at.entry((f.executable, &f.chunks))
                    .or_insert_with(|| donor.installed.dir.join(&f.path));
            }
        }
        for (fi, f) in manifest.files.iter().enumerate() {
            check(self.cancel)?;
            if f.chunks.is_empty() {
                continue;
            }
            if let Some(from) = at.get(&(f.executable, f.chunks.as_slice())) {
                self.linked[fi] = holds(from, &f.chunks) && link_over(from, &self.files[fi]);
            }
        }
        let mut done = lock(&self.done);
        for (i, places) in self.places.iter().enumerate() {
            if !done[i] && places.iter().all(|(fi, _)| self.linked[*fi]) {
                done[i] = true;
                progress
                    .copied
                    .fetch_add(u64::from(self.chunks[i].size), Ordering::Relaxed);
            }
        }
        Ok(())
    }

    /// Takes the chunks `donors` have.
    fn copy_from(&self, donors: &[Donor], progress: &Progress) -> Result<(), Error> {
        let todo = self.todo();
        let wanted: HashSet<Id> = todo.iter().map(|i| self.chunks[*i].id).collect();
        let mut at: HashMap<Id, (PathBuf, u64)> = HashMap::new();
        for old in donors.iter().map(|d| &d.installed) {
            for f in &old.manifest.files {
                let mut offset = 0;
                for c in &f.chunks {
                    if wanted.contains(&c.id) {
                        at.entry(c.id)
                            .or_insert_with(|| (old.dir.join(&f.path), offset));
                    }
                    offset += u64::from(c.size);
                }
            }
        }
        for i in todo {
            if self.cancel.load(Ordering::Relaxed) {
                // Keep what was copied for the next attempt.
                self.flush()?;
                return Err(Error::Cancelled);
            }
            let chunk = self.chunks[i];
            let Some((path, offset)) = at.get(&chunk.id) else {
                continue;
            };
            let mut raw = vec![0; chunk.size as usize];
            let read = File::open(path).and_then(|f| f.read_exact_at(&mut raw, *offset));
            // A changed or missing old file: the chunk is downloaded instead.
            if read.is_err() || stdg_depot::verify(&chunk, &raw).is_err() {
                continue;
            }
            self.write(i, &raw)?;
            progress
                .copied
                .fetch_add(u64::from(chunk.size), Ordering::Relaxed);
        }
        Ok(())
    }

    fn download(
        &self,
        source: &dyn Source,
        threads: usize,
        progress: &Progress,
    ) -> Result<(), Error> {
        let todo = self.todo();
        let next = AtomicUsize::new(0);
        let failure: Mutex<Option<Error>> = Mutex::new(None);
        std::thread::scope(|s| {
            for _ in 0..threads.max(1) {
                s.spawn(|| {
                    while let Some(&i) = todo.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if self.cancel.load(Ordering::Relaxed) {
                            lock(&failure).get_or_insert(Error::Cancelled);
                            next.store(usize::MAX / 2, Ordering::Relaxed);
                            return;
                        }
                        let chunk = self.chunks[i];
                        let done = source.chunk(&chunk).and_then(|raw| self.write(i, &raw));
                        if let Err(e) = done {
                            lock(&failure).get_or_insert(e);
                            next.store(usize::MAX / 2, Ordering::Relaxed);
                            return;
                        }
                        progress
                            .downloaded
                            .fetch_add(u64::from(chunk.size), Ordering::Relaxed);
                    }
                });
            }
        });
        let failed = lock(&failure).take();
        // Keep what was written for the next attempt.
        let saved = self.flush();
        match failed {
            Some(e) => Err(e),
            None => saved,
        }
    }

    fn finish(&self, manifest: &Manifest) -> Result<(), Error> {
        if !lock(&self.done).iter().all(|d| *d) {
            return Err(stdg_depot::Error::Corrupt("chunks missing after download".into()).into());
        }
        for (f, path) in manifest.files.iter().zip(&self.files) {
            let mode = if f.executable { 0o755 } else { 0o644 };
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
                .map_err(Error::io(path))?;
        }
        Ok(())
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Version ids with a folder or side file in `gdir`.
fn versions(gdir: &Path) -> Result<HashSet<Id>, Error> {
    let mut out = HashSet::new();
    for entry in std::fs::read_dir(gdir).map_err(Error::io(gdir))? {
        let entry = entry.map_err(Error::io(gdir))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let stem = name.split('.').next().unwrap_or_default();
        if let Ok(id) = stem.parse() {
            out.insert(id);
        }
    }
    Ok(out)
}

/// The file at `path`, exclusively locked; `None` if someone holds it.
fn exclusive(path: &Path) -> Result<Option<File>, Error> {
    let file = File::create(path).map_err(Error::io(path))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(Error::io(path)(e)),
    }
}

/// Deletes versions other than `keep` that no launch is using.
fn remove_old(gdir: &Path, keep: &Id) -> Result<(), Error> {
    for id in versions(gdir)? {
        if id == *keep {
            continue;
        }
        let inuse = side(gdir, &id, "inuse");
        let Some(_held) = exclusive(&inuse)? else {
            tracing::info!(
                "{}: in use, removed later",
                gdir.join(id.to_string()).display()
            );
            continue;
        };
        let root = gdir.join(id.to_string());
        if root.is_dir() {
            std::fs::remove_dir_all(&root).map_err(Error::io(&root))?;
        }
        for ext in ["json", "state", "inuse"] {
            std::fs::remove_file(side(gdir, &id, ext)).or_else(ignore_missing)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flushes_from_several_threads_do_not_clash() {
        let dir = tempfile::tempdir().expect("tempdir");
        let data = dir.path().join("data");
        std::fs::create_dir(&data).expect("mkdir");
        std::fs::write(data.join("a"), "a").expect("write");
        let manifest = stdg_depot::scan(&data, "demo", "1", 1, &|_, _| Ok(())).expect("scan");
        let state = dir.path().join("demo.state");
        let cancel = AtomicBool::new(false);
        let job = Job::new(&data, &manifest, &state, false, &cancel);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    for _ in 0..50 {
                        job.flush().expect("flush");
                    }
                });
            }
        });
        assert_eq!(std::fs::read(&state).expect("state"), [0]);
    }
}
