//! `${storage.NAME}`: named locations picked per machine from candidates.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// One `[storage.NAME]` entry of `defaults/global.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageSpec {
    /// Paths tried in order; `${env:...}` and `~` are expanded.
    pub candidates: Vec<String>,
    /// Must be writable (created when missing); else it must exist.
    #[serde(default = "yes")]
    pub writable: bool,
    /// `stdgames storage` warns above this many MB.
    pub warn_above_mb: Option<u64>,
    /// A remote dir mounted with sshfs at the picked candidate, which is
    /// then only the mountpoint: games run from it without being installed.
    pub sshfs: Option<SshfsSpec>,
}

fn yes() -> bool {
    true
}

/// `sshfs = { ... }` of a `[storage.NAME]`: the SSH server sharing games
/// (e.g. the serverfs container).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SshfsSpec {
    /// Server name or address.
    pub host: String,
    /// SSH port.
    #[serde(default = "ssh_port")]
    pub port: u16,
    /// Login; the SSH default when unset.
    pub user: Option<String>,
    /// Remote dir; empty is the login's start dir.
    #[serde(default)]
    pub path: String,
    /// Private key, for a server asking for one (Gamefs does not); `~` and `${env:...}` are expanded.
    pub identity: Option<String>,
}

fn ssh_port() -> u16 {
    22
}

impl SshfsSpec {
    /// `user@host:path`, as sshfs takes it.
    pub fn source(&self) -> String {
        match &self.user {
            Some(user) => format!("{user}@{}:{}", self.host, self.path),
            None => format!("{}:{}", self.host, self.path),
        }
    }

    /// `identity` expanded; `None` when unset or when it does not expand.
    pub fn identity_path(&self, env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
        self.identity
            .as_deref()
            .and_then(|i| expand_env(i, env))
            .map(PathBuf::from)
    }
}

/// Resolves names on first use and remembers them.
pub(crate) struct Storage<'a> {
    specs: &'a BTreeMap<String, StorageSpec>,
    env: &'a dyn Fn(&str) -> Option<String>,
    cache: RefCell<BTreeMap<String, String>>,
}

impl<'a> Storage<'a> {
    pub(crate) fn new(
        specs: &'a BTreeMap<String, StorageSpec>,
        env: &'a dyn Fn(&str) -> Option<String>,
    ) -> Self {
        Self {
            specs,
            env,
            cache: RefCell::default(),
        }
    }

    pub(crate) fn get(&self, name: &str) -> Result<String, String> {
        if let Some(path) = self.cache.borrow().get(name) {
            return Ok(path.clone());
        }
        let spec = self
            .specs
            .get(name)
            .ok_or_else(|| format!("no [storage.{name}] in defaults/global.toml"))?;
        let path = pick(spec, self.env).ok_or_else(|| {
            format!(
                "no usable location for storage `{name}` in {:?}",
                spec.candidates
            )
        })?;
        let path = path.to_string_lossy().into_owned();
        self.cache
            .borrow_mut()
            .insert(name.to_string(), path.clone());
        Ok(path)
    }
}

/// The first candidate that expands and is usable.
pub fn pick(spec: &StorageSpec, env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    spec.candidates
        .iter()
        .filter_map(|c| expand_env(c, env))
        .map(PathBuf::from)
        .find(|p| usable(p, spec))
}

/// `~` and `${env:NAME}` only; `None` when a variable is unset or empty.
fn expand_env(input: &str, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let get = |name: &str| env(name).filter(|v| !v.is_empty());
    let mut out = String::new();
    let mut rest = input;
    if rest == "~" || rest.starts_with("~/") {
        out.push_str(&get("HOME")?);
        rest = &rest[1..];
    }
    while let Some(pos) = rest.find("${env:") {
        out.push_str(&rest[..pos]);
        let body = &rest[pos + 6..];
        let end = body.find('}')?;
        out.push_str(&get(&body[..end])?);
        rest = &body[end + 1..];
    }
    out.push_str(rest);
    Path::new(&out).is_absolute().then_some(out)
}

fn usable(path: &Path, spec: &StorageSpec) -> bool {
    // A mountpoint: it only has to exist, and may hold a read-only mount.
    if spec.sshfs.is_some() {
        return std::fs::create_dir_all(path).is_ok();
    }
    if !spec.writable {
        return path.is_dir();
    }
    if std::fs::create_dir_all(path).is_err() {
        return false;
    }
    let probe = path.join(format!(".stdg-probe-{}", std::process::id()));
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(candidates: &[&str], writable: bool) -> StorageSpec {
        StorageSpec {
            warn_above_mb: None,
            candidates: candidates.iter().map(|c| (*c).to_string()).collect(),
            writable,
            sshfs: None,
        }
    }

    #[test]
    fn the_first_usable_candidate_wins() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().to_string_lossy().into_owned();
        let env = |name: &str| match name {
            "BASE" => Some(base.clone()),
            "EMPTY" => Some(String::new()),
            _ => None,
        };
        // Unset or empty variables and relative paths are skipped; writable ones are created.
        let s = spec(
            &["${env:NOPE}/a", "${env:EMPTY}/b", "rel", "${env:BASE}/c/d"],
            true,
        );
        assert_eq!(pick(&s, &env), Some(dir.path().join("c/d")));
        assert!(dir.path().join("c/d").is_dir());
        // Read-only ones must exist.
        let s = spec(&["${env:BASE}/missing", "${env:BASE}/c"], false);
        assert_eq!(pick(&s, &env), Some(dir.path().join("c")));
        assert_eq!(pick(&spec(&["/proc/stdg-no"], true), &env), None);
    }

    #[test]
    fn names_resolve_once_and_unknown_ones_are_errors() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().to_string_lossy().into_owned();
        let specs = BTreeMap::from([("scratch".to_string(), spec(&[&path], true))]);
        let env = |_: &str| None;
        let storage = Storage::new(&specs, &env);
        assert_eq!(storage.get("scratch"), Ok(path.clone()));
        std::fs::remove_dir(dir.path()).expect("rmdir");
        assert_eq!(storage.get("scratch"), Ok(path), "cached");
        assert!(
            storage
                .get("data")
                .expect_err("unknown")
                .contains("[storage.data]")
        );
    }
}
