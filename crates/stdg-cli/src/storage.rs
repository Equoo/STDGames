//! `stdgames storage`: the chosen location of each storage name and its size.

use std::path::{Path, PathBuf};

use crate::defaults::load_global_defaults;
use crate::registry::data_home;

#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
pub(crate) fn run() -> anyhow::Result<()> {
    let global = load_global_defaults()?;
    let env = |name: &str| std::env::var(name).ok();
    for (name, spec) in &global.storage {
        let Some(path) = stdg_plan::pick_storage(spec, &env) else {
            println!("{name}: none usable of {:?}", spec.candidates);
            continue;
        };
        let size = dir_size(&path);
        println!("{name}: {}  {}", path.display(), human(size));
        if let Some(limit) = spec.warn_above_mb
            && size > limit * 1024 * 1024
        {
            println!("  warning: over {limit} MB");
        }
    }
    // Written outside the storage names when Conty's `data_dir` is unset.
    let others: Vec<PathBuf> = data_home()
        .map(|d| vec![d.join("Conty"), d.join("stdgames")])
        .unwrap_or_default();
    for path in others.iter().filter(|p| p.is_dir()) {
        if !global
            .storage
            .values()
            .filter_map(|s| stdg_plan::pick_storage(s, &env))
            .any(|p| p == *path)
        {
            println!("other: {}  {}", path.display(), human(dir_size(path)));
        }
    }
    Ok(())
}

/// Bytes under `path`, symlinks not followed.
pub(crate) fn dir_size(path: &Path) -> u64 {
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
pub(crate) fn human(bytes: u64) -> String {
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
        assert_eq!(human(512), "512 B");
        assert_eq!(human(1536), "1.5 KB");
    }
}
