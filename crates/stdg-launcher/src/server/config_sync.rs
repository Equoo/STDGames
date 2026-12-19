//! Copying the server's configs (`games/`, `clients/`, `defaults/`,
//! `emulators/`, `projects/`) into a local cache, so they work offline too.
//!
//! [`sync_configs`] asks for the server's index, downloads the files whose
//! SHA-256 differs from the cached copy, and deletes the cached files the
//! server no longer lists. The cache is only changed after a good index:
//! when the server is down or has no configs, the last copy stays.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    io::{self, Read as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use ureq::Agent;

use super::{CaError, ServerUrl};

/// The dirs the server serves configs from, as in a launcher checkout.
pub const CONFIG_ROOTS: [&str; 5] = ["games", "clients", "defaults", "emulators", "projects"];

const MAX_INDEX_BYTES: u64 = 16 << 20;
const MAX_FILE_BYTES: u64 = 64 << 20;

/// A path of the server's index, checked: relative, `/`-separated, without
/// empty, `.` or `..` segments or backslashes, under one of
/// [`CONFIG_ROOTS`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IndexPath(String);

/// Why an index path was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the server listed a bad config path {path:?}: {reason}")]
pub struct IndexPathError {
    /// The path as listed.
    pub path: String,
    /// What is wrong with it.
    pub reason: &'static str,
}

impl IndexPath {
    /// The path, `/`-separated.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<&str> for IndexPath {
    type Error = IndexPathError;

    fn try_from(path: &str) -> Result<Self, Self::Error> {
        let refuse = |reason| {
            Err(IndexPathError {
                path: path.to_owned(),
                reason,
            })
        };
        if path.starts_with('/') {
            return refuse("absolute");
        }
        if path.contains('\\') {
            return refuse("backslash");
        }
        if path.contains(char::is_control) {
            return refuse("control character");
        }
        let segments: Vec<&str> = path.split('/').collect();
        if segments.iter().any(|s| s.is_empty()) {
            return refuse("empty segment");
        }
        if segments.iter().any(|s| *s == "." || *s == "..") {
            return refuse("`.` or `..` segment");
        }
        if segments.len() < 2 || !CONFIG_ROOTS.contains(&segments[0]) {
            return refuse("not under games/, clients/, defaults/, emulators/ or projects/");
        }
        Ok(Self(path.to_owned()))
    }
}

impl fmt::Display for IndexPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where the server's configs are kept: the same layout as a launcher
/// checkout (`<dir>/games/…`, `<dir>/defaults/global.toml`…).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigCache {
    dir: PathBuf,
}

impl ConfigCache {
    /// A cache in `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// `<data home>/stdgames/server-cache/config`, when there is a data home.
    pub fn default_dir() -> Option<PathBuf> {
        crate::paths::data_home().map(|d| d.join("stdgames/server-cache/config"))
    }

    /// The cache dir.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Downloads land here first: next to the cache, out of its tree.
    fn partial_dir(&self) -> PathBuf {
        let mut name = self.dir.file_name().unwrap_or_default().to_owned();
        name.push(".partial");
        self.dir.with_file_name(name)
    }
}

/// What [`sync_configs`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyncReport {
    /// Files new or changed on the server, downloaded.
    pub downloaded: usize,
    /// Files already up to date.
    pub unchanged: usize,
    /// Files the server no longer lists, deleted.
    pub removed: usize,
    /// The index's generation (goes up with each change on the server).
    pub generation: u64,
}

impl fmt::Display for SyncReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} downloaded, {} unchanged, {} removed (generation {})",
            self.downloaded, self.unchanged, self.removed, self.generation
        )
    }
}

/// Why the configs could not be synced. The cache is left as it was, or
/// with some files already updated.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SyncError {
    /// Neither `$XDG_DATA_HOME` nor `$HOME` is set.
    #[error("{}", crate::paths::NO_DATA_HOME)]
    NoDataHome,
    /// `$STDG_SERVER_CA` cannot be used.
    #[error(transparent)]
    Ca(#[from] CaError),
    /// The server has no config dir.
    #[error("the server at {0} serves no configs")]
    NoConfigDir(ServerUrl),
    /// The server could not be reached, or its answer read.
    #[error("GET {url}")]
    Request {
        /// The request.
        url: String,
        /// Why.
        #[source]
        source: Box<ureq::Error>,
    },
    /// An HTTP error status.
    #[error("GET {url}: HTTP {status}")]
    Status {
        /// The request.
        url: String,
        /// The status code.
        status: u16,
    },
    /// The index is not JSON of the expected shape.
    #[error("GET {url}: bad index")]
    Index {
        /// The request.
        url: String,
        /// Why.
        #[source]
        source: serde_json::Error,
    },
    /// The index lists a path that cannot be stored safely.
    #[error(transparent)]
    Path(#[from] IndexPathError),
    /// The index is inconsistent: a bad SHA-256, a path listed twice, or a
    /// file listed as a dir of another.
    #[error("the server's config index is inconsistent at {path:?}: {reason}")]
    BadIndex {
        /// The path.
        path: String,
        /// What is wrong.
        reason: &'static str,
    },
    /// A downloaded file is not what the index announced.
    #[error(
        "{path}: the server sent {got} bytes with SHA-256 {got_sha256}, its index says {size} bytes with {sha256}"
    )]
    Mismatch {
        /// The file.
        path: IndexPath,
        /// SHA-256 from the index.
        sha256: String,
        /// Size from the index.
        size: u64,
        /// SHA-256 of what came.
        got_sha256: String,
        /// Bytes that came.
        got: usize,
    },
    /// A file of the cache could not be read or written.
    #[error("{}", path.display())]
    Io {
        /// The file or dir.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
}

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> SyncError + '_ {
    move |source| SyncError::Io {
        path: path.to_owned(),
        source,
    }
}

/// [`sync_configs_into`] the default cache ([`ConfigCache::default_dir`]),
/// with the shared agent ([`super::agent`]).
///
/// # Errors
///
/// As [`sync_configs_into`], and when there is no data home or
/// `$STDG_SERVER_CA` cannot be used.
pub fn sync_configs(server: &ServerUrl) -> Result<SyncReport, SyncError> {
    let cache = ConfigCache::new(ConfigCache::default_dir().ok_or(SyncError::NoDataHome)?);
    sync_configs_into(server, &cache, super::agent()?)
}

/// Makes `cache` hold exactly the files of `server`'s config index: those
/// missing or with another SHA-256 are downloaded (checked, then renamed in
/// place), files it does not list are deleted. Symlinks in the cache are
/// never followed: they are replaced or deleted.
///
/// # Errors
///
/// When the index cannot be had ([`SyncError::NoConfigDir`] when the server
/// has none) or is not valid: the cache is not touched then. When a file
/// cannot be downloaded or written: the files done so far stay, nothing is
/// deleted.
pub fn sync_configs_into(
    server: &ServerUrl,
    cache: &ConfigCache,
    agent: &Agent,
) -> Result<SyncReport, SyncError> {
    let index = fetch_index(server, agent)?;
    let files = check_index(index.files)?;

    let root = cache.dir();
    std::fs::create_dir_all(root).map_err(io_error(root))?;
    let local = local_files(root)?;
    let mut report = SyncReport {
        generation: index.generation,
        ..SyncReport::default()
    };

    for (path, entry) in &files {
        let target = root.join(path.as_str());
        let fresh = local.get(path.as_str()) == Some(&Kind::File)
            && sha256_file(&target).is_ok_and(|sha| sha == entry.sha256);
        if fresh {
            report.unchanged += 1;
            continue;
        }
        let bytes = fetch_file(server, agent, path, entry)?;
        store(cache, path, &bytes)?;
        report.downloaded += 1;
    }

    for (rel, _) in local.iter().filter(|(rel, _)| {
        IndexPath::try_from(rel.as_str()).map_or(true, |p| !files.contains_key(&p))
    }) {
        let path = root.join(rel);
        // A symlink replaced by a dir of the index is not to delete.
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => report.removed += 1,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_error(&path)(e)),
        }
    }
    remove_empty_dirs(root, true)?;
    // Fails while another sync writes there, which is fine.
    let _ = std::fs::remove_dir(cache.partial_dir());
    Ok(report)
}

#[derive(Debug, Deserialize)]
struct Index {
    files: Vec<IndexEntry>,
    #[serde(default)]
    generation: u64,
}

#[derive(Debug, Deserialize)]
struct IndexEntry {
    path: String,
    sha256: String,
    size: u64,
}

/// What the index says of one file.
#[derive(Debug)]
struct Expected {
    sha256: String,
    size: u64,
}

fn fetch_index(server: &ServerUrl, agent: &Agent) -> Result<Index, SyncError> {
    let url = server.join("v1/config/index");
    let request_error = |source| SyncError::Request {
        url: url.clone(),
        source: Box::new(source),
    };
    let mut response = agent.get(&url).call().map_err(request_error)?;
    let status = response.status().as_u16();
    let body = response
        .body_mut()
        .with_config()
        .limit(MAX_INDEX_BYTES)
        .read_to_vec();
    match status {
        200 => {
            let body = body.map_err(request_error)?;
            serde_json::from_slice(&body).map_err(|source| SyncError::Index {
                url: url.clone(),
                source,
            })
        }
        404 if body.as_deref().is_ok_and(says_no_config_dir) => {
            Err(SyncError::NoConfigDir(server.clone()))
        }
        status => Err(SyncError::Status { url, status }),
    }
}

/// Whether a 404 body is the server's `{"error": "no config dir"}`.
fn says_no_config_dir(body: &[u8]) -> bool {
    #[derive(Deserialize)]
    struct Answer {
        error: String,
    }
    serde_json::from_slice::<Answer>(body).is_ok_and(|a| a.error == "no config dir")
}

/// Checks every path and checksum before anything is written.
fn check_index(entries: Vec<IndexEntry>) -> Result<BTreeMap<IndexPath, Expected>, SyncError> {
    let mut files = BTreeMap::new();
    for entry in entries {
        let path = IndexPath::try_from(entry.path.as_str())?;
        let bad = |reason| SyncError::BadIndex {
            path: entry.path.clone(),
            reason,
        };
        let sha_ok = entry.sha256.len() == 64
            && entry
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if !sha_ok {
            return Err(bad("not a lowercase hex SHA-256"));
        }
        let expected = Expected {
            sha256: entry.sha256.clone(),
            size: entry.size,
        };
        if files.insert(path, expected).is_some() {
            return Err(bad("listed twice"));
        }
    }
    // Sorted: a file used as a dir comes right before its first child.
    let paths: Vec<&IndexPath> = files.keys().collect();
    let dirs: BTreeSet<&str> = paths
        .iter()
        .flat_map(|p| p.as_str().match_indices('/').map(|(i, _)| &p.as_str()[..i]))
        .collect();
    if let Some(path) = paths.iter().find(|p| dirs.contains(p.as_str())) {
        return Err(SyncError::BadIndex {
            path: path.to_string(),
            reason: "listed as a file and as a dir",
        });
    }
    Ok(files)
}

fn fetch_file(
    server: &ServerUrl,
    agent: &Agent,
    path: &IndexPath,
    expected: &Expected,
) -> Result<Vec<u8>, SyncError> {
    let url = server.join(&format!(
        "v1/config/files/{}",
        percent_encode(path.as_str())
    ));
    let request_error = |source| SyncError::Request {
        url: url.clone(),
        source: Box::new(source),
    };
    let mut response = agent.get(&url).call().map_err(request_error)?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(SyncError::Status { url, status });
    }
    let bytes = response
        .body_mut()
        .with_config()
        .limit(MAX_FILE_BYTES)
        .read_to_vec()
        .map_err(request_error)?;
    let got_sha256 = sha256_hex(&bytes);
    if got_sha256 != expected.sha256 || u64::try_from(bytes.len()).ok() != Some(expected.size) {
        return Err(SyncError::Mismatch {
            path: path.clone(),
            sha256: expected.sha256.clone(),
            size: expected.size,
            got_sha256,
            got: bytes.len(),
        });
    }
    Ok(bytes)
}

/// `path` with every byte but unreserved ones and `/` percent-encoded.
fn percent_encode(path: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            out.push(char::from(byte));
        } else {
            // Writing to a String cannot fail.
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// Writes `bytes` aside, then renames it to `path` in the cache.
fn store(cache: &ConfigCache, path: &IndexPath, bytes: &[u8]) -> Result<(), SyncError> {
    static NEXT: AtomicU64 = AtomicU64::new(0);

    let partial_dir = cache.partial_dir();
    std::fs::create_dir_all(&partial_dir).map_err(io_error(&partial_dir))?;
    let partial = partial_dir.join(format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&partial, bytes).map_err(io_error(&partial))?;

    let placed = make_parent_dirs(cache.dir(), path).and_then(|target| {
        clear_non_file(&target)?;
        std::fs::rename(&partial, &target).map_err(io_error(&target))
    });
    if placed.is_err() {
        // The error being returned matters more than a leftover partial file.
        let _ = std::fs::remove_file(&partial);
    }
    placed
}

/// Creates the dirs above `path` in `root`; whatever is in their way (a
/// file, a symlink) is deleted, so nothing outside `root` is reached.
fn make_parent_dirs(root: &Path, path: &IndexPath) -> Result<PathBuf, SyncError> {
    let mut dir = root.to_owned();
    let segments: Vec<&str> = path.as_str().split('/').collect();
    let (name, parents) = segments.split_last().unwrap_or((&"", &[]));
    for segment in parents {
        dir.push(segment);
        match std::fs::symlink_metadata(&dir) {
            Ok(meta) if meta.is_dir() => continue,
            Ok(_) => std::fs::remove_file(&dir).map_err(io_error(&dir))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_error(&dir)(e)),
        }
        std::fs::create_dir(&dir).map_err(io_error(&dir))?;
    }
    Ok(dir.join(name))
}

/// Deletes a dir or symlink at `path`, so a file can be renamed there.
fn clear_non_file(path: &Path) -> Result<(), SyncError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path).map_err(io_error(path)),
        Ok(meta) if !meta.is_file() => std::fs::remove_file(path).map_err(io_error(path)),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_error(path)(e)),
    }
}

/// What is at a path of the cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A regular file.
    File,
    /// A symlink, or anything else that is not a dir: never followed.
    Other,
}

/// Every non-dir under `root`, by `/`-separated path. Symlinks are listed,
/// not followed; names that are not UTF-8 are listed lossily (and so never
/// match an index path).
fn local_files(root: &Path) -> Result<BTreeMap<String, Kind>, SyncError> {
    fn walk(dir: &Path, prefix: &str, out: &mut BTreeMap<String, Kind>) -> Result<(), SyncError> {
        for entry in std::fs::read_dir(dir).map_err(io_error(dir))? {
            let entry = entry.map_err(io_error(dir))?;
            let file_type = entry.file_type().map_err(io_error(&entry.path()))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                // Cannot be listed by the server: delete it now.
                let path = entry.path();
                if file_type.is_dir() {
                    std::fs::remove_dir_all(&path).map_err(io_error(&path))?;
                } else {
                    std::fs::remove_file(&path).map_err(io_error(&path))?;
                }
                continue;
            };
            let rel = format!("{prefix}{name}");
            if file_type.is_dir() {
                walk(&entry.path(), &format!("{rel}/"), out)?;
            } else if file_type.is_file() {
                out.insert(rel, Kind::File);
            } else {
                out.insert(rel, Kind::Other);
            }
        }
        Ok(())
    }
    let mut out = BTreeMap::new();
    walk(root, "", &mut out)?;
    Ok(out)
}

/// Deletes the empty dirs under `dir` (and `dir` itself unless `keep`).
fn remove_empty_dirs(dir: &Path, keep: bool) -> Result<(), SyncError> {
    let mut empty = true;
    for entry in std::fs::read_dir(dir).map_err(io_error(dir))? {
        let entry = entry.map_err(io_error(dir))?;
        if entry.file_type().map_err(io_error(&entry.path()))?.is_dir() {
            remove_empty_dirs(&entry.path(), false)?;
            empty &= !entry.path().exists();
        } else {
            empty = false;
        }
    }
    if empty && !keep {
        std::fs::remove_dir(dir).map_err(io_error(dir))?;
    }
    Ok(())
}

fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut s, b| {
        // Writing to a String cannot fail.
        let _ = write!(s, "{b:02x}");
        s
    })
}

#[cfg(test)]
mod tests;
