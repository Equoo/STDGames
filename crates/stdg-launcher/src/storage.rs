//! Where each `[storage.NAME]` of `defaults/global.toml` is, and how much
//! the runtime uses there.
//!
//! ```no_run
//! use stdg_launcher::storage::{self, human};
//!
//! let report = storage::report()?;
//! for s in &report.storages {
//!     match &s.usage {
//!         Some(usage) => println!("{}: {} {}", s.name, usage.path.display(), human(usage.size)),
//!         None => println!("{}: none usable", s.name),
//!     }
//! }
//! let (location, unusable) = report.expand("${storage.scratch}/games/repo");
//! # Ok::<(), anyhow::Error>(())
//! ```

use std::path::{Path, PathBuf};

use crate::defaults::load_global_defaults;
use crate::paths::data_home;

/// One `[storage.NAME]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Storage {
    /// `NAME`.
    pub name: String,
    /// The paths tried, as written.
    pub candidates: Vec<String>,
    /// The first usable candidate; `None` when none is usable on this machine.
    pub usage: Option<Usage>,
    /// Warn above this many MB.
    pub warn_above_mb: Option<u64>,
}

impl Storage {
    /// Uses more than its `warn_above_mb`.
    pub fn over_limit(&self) -> bool {
        match (&self.usage, self.warn_above_mb) {
            (Some(usage), Some(limit)) => usage.size > limit.saturating_mul(1024 * 1024),
            _ => false,
        }
    }
}

/// A usable location and what is in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Usage {
    /// The location.
    pub path: PathBuf,
    /// Bytes under it.
    pub size: u64,
}

/// Every storage, and the runtime's dirs outside them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StorageReport {
    /// In name order.
    pub storages: Vec<Storage>,
    /// Dirs written outside the storage names (Conty's data when its
    /// `data_dir` is unset, the runtime's own data), when they exist.
    pub others: Vec<Usage>,
}

impl StorageReport {
    /// The location of storage `name`, when it is usable.
    pub fn path_of(&self, name: &str) -> Option<&Path> {
        self.storages
            .iter()
            .find(|s| s.name == name)?
            .usage
            .as_ref()
            .map(|u| u.path.as_path())
    }

    /// `text` with each `${storage.NAME}` replaced by its location, and the
    /// names left as they are because they are unknown or unusable.
    pub fn expand(&self, text: &str) -> (String, Vec<String>) {
        const OPEN: &str = "${storage.";
        let mut out = String::new();
        let mut missing = Vec::new();
        let mut rest = text;
        while let Some(start) = rest.find(OPEN) {
            out.push_str(&rest[..start]);
            let after = &rest[start + OPEN.len()..];
            let Some(end) = after.find('}') else {
                rest = &rest[start..];
                break;
            };
            let name = &after[..end];
            if let Some(path) = self.path_of(name) {
                out.push_str(&path.to_string_lossy());
            } else {
                out.push_str(&rest[start..=start + OPEN.len() + end]);
                missing.push(name.to_string());
            }
            rest = &after[end + 1..];
        }
        out.push_str(rest);
        (out, missing)
    }
}

/// Reads `defaults/global.toml` and measures each storage.
///
/// Picking a writable storage creates its dir, as a launch would.
pub fn report() -> anyhow::Result<StorageReport> {
    let global = load_global_defaults()?;
    let env = |name: &str| std::env::var(name).ok();
    let mut report = StorageReport::default();
    let mut picked = Vec::new();
    for (name, spec) in &global.storage {
        let path = stdg_plan::pick_storage(spec, &env);
        let usage = path.map(|path| {
            picked.push(path.clone());
            Usage {
                // A remote mount is not walked: that would read the whole
                // server over SSH.
                size: if spec.sshfs.is_some() {
                    0
                } else {
                    dir_size(&path)
                },
                path,
            }
        });
        report.storages.push(Storage {
            name: name.clone(),
            candidates: spec.candidates.clone(),
            usage,
            warn_above_mb: spec.warn_above_mb,
        });
    }
    let others: Vec<PathBuf> = data_home()
        .map(|d| vec![d.join("Conty"), d.join("stdgames")])
        .unwrap_or_default();
    for path in others {
        if path.is_dir() && !picked.contains(&path) {
            report.others.push(Usage {
                size: dir_size(&path),
                path,
            });
        }
    }
    Ok(report)
}

/// Bytes under `path`, symlinks not followed; unreadable entries count as 0.
pub fn dir_size(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if !meta.is_dir() {
        return meta.len();
    }
    std::fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| dir_size(&e.path()))
        .sum()
}

/// `512 B`, `1.5 KB`, `3.2 GB`.
pub fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    #[expect(clippy::cast_precision_loss, reason = "display only")]
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_add_up_and_read_well() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("a")).expect("mkdir");
        std::fs::write(dir.path().join("a/f"), [0; 1536]).expect("write");
        std::fs::write(dir.path().join("g"), [0; 512]).expect("write");
        assert_eq!(dir_size(dir.path()), 2048);
        assert_eq!(dir_size(&dir.path().join("absent")), 0);
        assert_eq!(human(512), "512 B");
        assert_eq!(human(1536), "1.5 KB");
        assert_eq!(human(u64::MAX), "16777216.0 TB");
    }

    fn storage(name: &str, path: Option<&str>, size: u64, limit: Option<u64>) -> Storage {
        Storage {
            name: name.to_string(),
            candidates: vec![format!("/{name}")],
            usage: path.map(|p| Usage {
                path: PathBuf::from(p),
                size,
            }),
            warn_above_mb: limit,
        }
    }

    #[test]
    fn limits_warn_only_above_and_never_overflow() {
        assert!(storage("a", Some("/a"), (1 << 20) + 1, Some(1)).over_limit());
        assert!(!storage("a", Some("/a"), 1 << 20, Some(1)).over_limit());
        assert!(!storage("a", Some("/a"), u64::MAX, Some(u64::MAX)).over_limit());
        assert!(!storage("a", None, 0, Some(0)).over_limit());
    }

    #[test]
    fn storage_names_expand_to_their_location() {
        let report = StorageReport {
            storages: vec![
                storage("data", Some("/home/u/.local/share/stdgames"), 0, None),
                storage("shared", None, 0, None),
            ],
            others: Vec::new(),
        };
        assert_eq!(
            report.expand("${storage.data}/games/x"),
            ("/home/u/.local/share/stdgames/games/x".to_string(), vec![])
        );
        assert_eq!(
            report.expand("${storage.shared}/a:${storage.nope}"),
            (
                "${storage.shared}/a:${storage.nope}".to_string(),
                vec!["shared".to_string(), "nope".to_string()]
            )
        );
        assert_eq!(
            report.expand("x/${storage.data"),
            ("x/${storage.data".to_string(), vec![])
        );
        assert_eq!(report.path_of("shared"), None);
    }
}
