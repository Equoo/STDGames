//! What to copy which way: Steam names mapped to profile files, and the plan of
//! a pull or push from both sides and the last sync.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use stdg_saves::{CloudFiles, Os, PathContext};

use crate::Error;
use crate::cloud::{Listing, RemoteFile};

/// The state file, in the profile dir.
pub(crate) const STATE_FILE: &str = ".steam-cloud.json";

/// Names compare ignoring case: Windows paths do, and so does Steam for them.
fn key(name: &str) -> String {
    name.to_lowercase()
}

/// A profile file, as it is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalFile {
    pub path: PathBuf,
    pub sha: [u8; 20],
    pub time: u64,
}

/// What was in sync after the last pull or push: Steam name and SHA-1.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct State(BTreeMap<String, (String, [u8; 20])>);

impl State {
    pub(crate) fn of(files: &[RemoteFile]) -> Self {
        Self(
            files
                .iter()
                .map(|f| (key(&f.name), (f.name.clone(), f.sha)))
                .collect(),
        )
    }

    pub(crate) fn set(&mut self, name: &str, sha: [u8; 20]) {
        self.0.insert(key(name), (name.to_string(), sha));
    }

    pub(crate) fn remove(&mut self, name: &str) {
        self.0.remove(&key(name));
    }

    fn sha(&self, name: &str) -> Option<[u8; 20]> {
        self.0.get(&key(name)).map(|(_, sha)| *sha)
    }

    pub(crate) fn load(path: &Path) -> Result<Self, Error> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        let v: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| Error::Protocol(format!("{}: {e}", path.display())))?;
        let mut out = Self::default();
        for (name, sha) in v["files"].as_object().into_iter().flatten() {
            if let Some(sha) = sha.as_str().and_then(unhex) {
                out.0.insert(key(name), (name.clone(), sha));
            }
        }
        Ok(out)
    }

    pub(crate) fn save(&self, path: &Path) -> Result<(), Error> {
        let files: serde_json::Map<String, serde_json::Value> = self
            .0
            .values()
            .map(|(name, sha)| (name.clone(), hex(sha).into()))
            .collect();
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::json!({ "files": files }).to_string())?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

fn hex(sha: &[u8; 20]) -> String {
    use std::fmt::Write as _;
    sha.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn unhex(s: &str) -> Option<[u8; 20]> {
    let bytes: Vec<u8> = (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect::<Option<_>>()?;
    bytes.try_into().ok()
}

/// One step of a sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// Copy the cloud file to `path`; `backup` keeps the local one first.
    Download {
        name: String,
        path: PathBuf,
        backup: bool,
    },
    /// The cloud deleted it: delete it here.
    DeleteLocal { path: PathBuf },
    /// Keep the cloud copy aside before it is overwritten.
    BackupRemote { name: String },
    /// Send `path` as `name`.
    Upload { name: String, path: PathBuf },
    /// Deleted here: delete it in the cloud.
    DeleteRemote { name: String },
}

/// Where a cloud file belongs here and what is there now; `None` outside the save dirs.
pub(crate) type LocalLookup<'a> = &'a dyn Fn(&str) -> Option<(PathBuf, Option<LocalFile>)>;

/// Before the game: bring cloud changes into the profile.
///
/// `local(name)` is where the file belongs and what is there now; `None`
/// when no save dir of this launch holds it.
pub(crate) fn plan_pull(
    remote: &Listing,
    state: &State,
    local: LocalLookup<'_>,
) -> (Vec<Step>, Vec<String>) {
    let mut steps = Vec::new();
    let mut unmapped = Vec::new();
    for r in &remote.files {
        let Some((path, here)) = local(&r.name) else {
            unmapped.push(r.name.clone());
            continue;
        };
        let download = |backup| Step::Download {
            name: r.name.clone(),
            path: path.clone(),
            backup,
        };
        match here {
            None => steps.push(download(false)),
            Some(l) if l.sha == r.sha => {}
            // Unchanged here since the last sync: the cloud's is newer.
            Some(l) if state.sha(&r.name) == Some(l.sha) => steps.push(download(false)),
            // Changed on both sides: the newer wins, the other is kept aside.
            Some(l) if r.time >= l.time => steps.push(download(true)),
            // Newer here: kept, and pushed after the game.
            Some(_) => {}
        }
    }
    let in_cloud: BTreeSet<String> = remote.files.iter().map(|f| key(&f.name)).collect();
    for (k, (name, sha)) in &state.0 {
        if in_cloud.contains(k) {
            continue;
        }
        if let Some((path, Some(l))) = local(name)
            && l.sha == *sha
        {
            steps.push(Step::DeleteLocal { path });
        }
    }
    (steps, unmapped)
}

/// After the game: send the profile's changes to the cloud.
///
/// `locals` are the save files of this launch with their Steam names;
/// `mapped(name)` says whether a save dir of this launch holds `name`.
pub(crate) fn plan_push(
    remote: &Listing,
    state: &State,
    locals: &[(String, LocalFile)],
    mapped: &dyn Fn(&str) -> Option<PathBuf>,
) -> Vec<Step> {
    let in_cloud: BTreeMap<String, &RemoteFile> =
        remote.files.iter().map(|f| (key(&f.name), f)).collect();
    let known: Vec<&str> = remote
        .files
        .iter()
        .map(|f| f.name.as_str())
        .chain(state.0.values().map(|(n, _)| n.as_str()))
        .collect();
    let scope = Scope::of(&known);
    let mut steps = Vec::new();
    let mut seen = BTreeSet::new();
    for (name, l) in locals {
        let k = key(name);
        seen.insert(k.clone());
        let synced = state.sha(name);
        match in_cloud.get(&k) {
            Some(r) if r.sha == l.sha => {}
            Some(r) => {
                let upload = Step::Upload {
                    name: r.name.clone(),
                    path: l.path.clone(),
                };
                let cloud_changed = synced != Some(r.sha);
                if synced == Some(l.sha) {
                    // Changed elsewhere while untouched here.
                    steps.push(Step::Download {
                        name: r.name.clone(),
                        path: l.path.clone(),
                        backup: false,
                    });
                } else if cloud_changed && r.time > l.time {
                    steps.push(Step::Download {
                        name: r.name.clone(),
                        path: l.path.clone(),
                        backup: true,
                    });
                } else if cloud_changed {
                    steps.push(Step::BackupRemote {
                        name: r.name.clone(),
                    });
                    steps.push(upload);
                } else {
                    steps.push(upload);
                }
            }
            None if synced == Some(l.sha) => {
                // Deleted in the cloud elsewhere, untouched here.
                steps.push(Step::DeleteLocal {
                    path: l.path.clone(),
                });
            }
            None if synced.is_some() || scope.holds(name) => steps.push(Step::Upload {
                name: scope.spelled(name),
                path: l.path.clone(),
            }),
            None => {}
        }
    }
    for (k, (name, sha)) in &state.0 {
        if seen.contains(k) || mapped(name).is_none() {
            continue;
        }
        match in_cloud.get(k) {
            Some(r) if r.sha == *sha => steps.push(Step::DeleteRemote {
                name: r.name.clone(),
            }),
            // Changed elsewhere: restored here rather than deleted there.
            Some(r) => {
                if let Some(path) = mapped(name) {
                    steps.push(Step::Download {
                        name: r.name.clone(),
                        path,
                        backup: false,
                    });
                }
            }
            None => {}
        }
    }
    steps
}

/// Which new files belong to the cloud: those next to its files, with one of
/// their extensions (so logs and caches beside the saves stay out).
#[derive(Debug, Default)]
struct Scope {
    /// Per root token, the deepest dir holding all its files.
    dirs: BTreeMap<String, Vec<String>>,
    extensions: BTreeSet<String>,
    /// Spelling of known dirs, by their key.
    spelling: BTreeMap<String, String>,
}

impl Scope {
    fn of(names: &[&str]) -> Self {
        let mut scope = Self::default();
        for name in names {
            let Some((token, rest)) = split(name) else {
                continue;
            };
            let parts: Vec<&str> = rest.split('/').collect();
            let (file, dirs) = parts.split_last().unwrap_or((&"", &[]));
            if let Some((_, ext)) = file.rsplit_once('.') {
                scope.extensions.insert(ext.to_lowercase());
            }
            let dirs: Vec<String> = dirs.iter().map(|d| d.to_lowercase()).collect();
            scope
                .dirs
                .entry(token.to_lowercase())
                .and_modify(|common| {
                    let same = common.iter().zip(&dirs).take_while(|(a, b)| a == b).count();
                    common.truncate(same);
                })
                .or_insert(dirs);
            let mut prefix = token.to_string();
            for d in &parts[..parts.len() - 1] {
                prefix.push_str(d);
                scope.spelling.insert(key(&prefix), prefix.clone());
                prefix.push('/');
            }
        }
        scope
    }

    fn holds(&self, name: &str) -> bool {
        let Some((token, rest)) = split(name) else {
            return false;
        };
        let Some(common) = self.dirs.get(&token.to_lowercase()) else {
            return false;
        };
        let parts: Vec<String> = rest.split('/').map(str::to_lowercase).collect();
        let ext = parts
            .last()
            .and_then(|f| f.rsplit_once('.'))
            .map(|(_, e)| e.to_string());
        parts.len() > common.len()
            && parts.iter().zip(common).all(|(a, b)| a == b)
            && ext.is_some_and(|e| self.extensions.contains(&e))
    }

    /// `name` with its dirs spelled as the cloud spells them.
    fn spelled(&self, name: &str) -> String {
        let mut best = None;
        for (i, _) in name.match_indices('/') {
            if let Some(known) = self.spelling.get(&key(&name[..i])) {
                best = Some((i, known));
            }
        }
        match best {
            Some((i, known)) => format!("{known}{}", &name[i..]),
            None => name.to_string(),
        }
    }
}

/// `%Token%rest` as `("%Token%", "rest")`.
fn split(name: &str) -> Option<(&str, &str)> {
    let end = name.strip_prefix('%')?.find('%')? + 2;
    Some((&name[..end], &name[end..]))
}

/// Where Steam's names live in this launch's save dirs.
#[derive(Debug, Clone)]
pub(crate) struct Layout {
    /// Steam root tokens and the dir each stands for, as the game sees it.
    roots: Vec<(&'static str, PathBuf)>,
    /// The save dirs: as the game sees them, and in the profile.
    dirs: Vec<(PathBuf, PathBuf)>,
    cx: PathContext,
}

impl Layout {
    pub(crate) fn new(files: &CloudFiles) -> Self {
        let cx = files.cx.clone();
        let mut roots: Vec<(&'static str, PathBuf)> = Vec::new();
        match cx.os {
            Os::Windows => {
                if let Some(user) = cx.wine.as_ref().map(stdg_core::WinePrefix::user_dir) {
                    for (token, dir) in [
                        ("%WinMyDocuments%", "Documents"),
                        ("%WinAppDataRoaming%", "AppData/Roaming"),
                        ("%WinAppDataLocal%", "AppData/Local"),
                        ("%WinAppDataLocalLow%", "AppData/LocalLow"),
                        ("%WinSavedGames%", "Saved Games"),
                    ] {
                        roots.push((token, user.join(dir)));
                    }
                }
            }
            Os::Linux => {
                for (token, dir) in [
                    ("%LinuxHome%", &cx.home),
                    ("%LinuxXdgDataHome%", &cx.xdg_data),
                    ("%LinuxXdgConfigHome%", &cx.xdg_config),
                ] {
                    if let Some(dir) = dir {
                        roots.push((token, dir.clone()));
                    }
                }
            }
        }
        Self {
            roots,
            dirs: files.dirs.clone(),
            cx,
        }
    }

    fn ignore_case(&self) -> bool {
        self.cx.os == Os::Windows
    }

    /// The rest of `path` below `dir`, if `dir` holds it.
    fn below(&self, path: &Path, dir: &Path) -> Option<Vec<String>> {
        let mut path = path.components();
        for want in dir.components() {
            let got = path.next()?;
            let same = if self.ignore_case() {
                got.as_os_str().to_string_lossy().to_lowercase()
                    == want.as_os_str().to_string_lossy().to_lowercase()
            } else {
                got == want
            };
            if !same {
                return None;
            }
        }
        Some(
            path.map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect(),
        )
    }

    /// The profile file for `name`; `None` outside this launch's save dirs.
    pub(crate) fn path(&self, name: &str) -> Option<PathBuf> {
        let (token, rest) = split(name)?;
        let parts: Vec<&str> = rest.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
        if parts.is_empty() || parts.iter().any(|p| matches!(*p, "." | "..")) {
            return None;
        }
        let root = self
            .roots
            .iter()
            .find(|(t, _)| t.eq_ignore_ascii_case(token))
            .map(|(_, dir)| dir)?;
        let guest = parts.iter().fold(root.clone(), |p, part| p.join(part));
        let (rest, host) = self
            .dirs
            .iter()
            .filter_map(|(g, h)| Some((self.below(&guest, g)?, h)))
            .min_by_key(|(rest, _)| rest.len())?;
        if rest.is_empty() {
            return None;
        }
        let rest: Vec<&str> = rest.iter().map(String::as_str).collect();
        Some(self.cx.join(host, &rest))
    }

    /// Every file in this launch's save dirs that has a Steam name.
    pub(crate) fn files(&self) -> Result<Vec<(String, PathBuf)>, Error> {
        let mut out: BTreeMap<String, (String, PathBuf)> = BTreeMap::new();
        for (guest, host) in &self.dirs {
            for file in walk(host)? {
                let Ok(rel) = file.strip_prefix(host) else {
                    continue;
                };
                let guest_file = guest.join(rel);
                let Some((token, rest)) = self
                    .roots
                    .iter()
                    .filter_map(|(t, dir)| Some((*t, self.below(&guest_file, dir)?)))
                    .min_by_key(|(_, rest)| rest.len())
                else {
                    continue;
                };
                let name = format!("{token}{}", rest.join("/"));
                out.entry(key(&name)).or_insert((name, file));
            }
        }
        Ok(out.into_values().collect())
    }
}

fn walk(dir: &Path) -> Result<Vec<PathBuf>, Error> {
    let mut out = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            out.extend(walk(&entry.path())?);
        } else if kind.is_file() {
            out.push(entry.path());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
