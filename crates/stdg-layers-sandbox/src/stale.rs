//! Conty image mounts left dead when their FUSE daemon was killed (the
//! session's cgroup kills it with the game): Conty cannot mount over them.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Where Conty makes its `conty_<user>_<id>` dirs: `BASE_DIR` (default
/// `/tmp`), or `~/.local/share/Conty` when that is noexec.
pub(crate) fn conty_dirs(base_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = vec![base_dir.map_or_else(|| PathBuf::from("/tmp"), Path::to_path_buf)];
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join(".local/share/Conty"));
    }
    dirs
}

/// Lazily unmounts every dead `conty_*/mnt` in `dirs`; live ones (another
/// game's) are left alone.
pub(crate) fn clear_dead_mounts(dirs: &[PathBuf]) {
    for entry in dirs
        .iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("conty_"))
    {
        let mnt = entry.path().join("mnt");
        if is_dead(&mnt) {
            unmount(&mnt);
        }
    }
}

/// A FUSE mount whose daemon is gone fails with ENOTCONN.
pub(crate) fn is_dead(path: &Path) -> bool {
    matches!(std::fs::read_dir(path), Err(e) if e.kind() == ErrorKind::NotConnected)
}

fn unmount(mnt: &Path) {
    for tool in ["fusermount3", "fusermount"] {
        let unmounted = Command::new(tool)
            .arg("-uz")
            .arg(mnt)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if unmounted {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_dirs_are_not_dead_mounts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mnt = dir.path().join("conty_me_1/mnt");
        std::fs::create_dir_all(mnt.join("usr")).expect("mkdir");
        assert!(!is_dead(&mnt));
        clear_dead_mounts(&[dir.path().to_path_buf()]);
        assert!(mnt.join("usr").is_dir(), "left alone");
    }
}
