//! Whether Wine runs in a prefix: while it does, its wineserver keeps the
//! registry in memory and rewrites `user.reg` / `system.reg` when it exits.
//!
//! The wineserver works in `/tmp/.wine-<uid>/server-<dev>-<inode>` of the prefix.

use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long to wait for Wine to leave a prefix; its wineserver stays ~3 s.
pub const EXIT_WAIT: Duration = Duration::from_secs(10);

/// Waits up to `timeout` for Wine to leave `prefix`; whether it did.
pub fn wait_idle(prefix: &Path, timeout: Duration) -> bool {
    let Some(dir) = server_dir(prefix) else {
        return true;
    };
    let start = Instant::now();
    while has_process_in(Path::new("/proc"), &dir) {
        if start.elapsed() >= timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    true
}

/// The wineserver's dir for `prefix`; `None` when the prefix does not exist.
pub(crate) fn server_dir(prefix: &Path) -> Option<PathBuf> {
    let meta = std::fs::metadata(prefix).ok()?;
    let uid = std::fs::metadata("/proc/self").ok()?.uid();
    Some(PathBuf::from(format!(
        "/tmp/.wine-{uid}/server-{:x}-{:x}",
        meta.dev(),
        meta.ino()
    )))
}

/// Whether a process listed in `proc` works in `dir`.
pub(crate) fn has_process_in(proc: &Path, dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(proc) else {
        return false;
    };
    entries
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
        })
        .any(|e| std::fs::read_link(e.path().join("cwd")).is_ok_and(|cwd| cwd == dir))
}
