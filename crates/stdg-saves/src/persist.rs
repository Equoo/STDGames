//! `[persist]`: small files copied between scratch space and a kept store.
//!
//! Copies, not binds: programs replace their files by renaming, which a
//! bind-mounted file cannot take.

use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use crate::SavesError;
use crate::fs_util::copy_tree;

/// Copies the kept files back into `dir`, before a launch.
pub fn restore(store: &Path, dir: &Path) -> Result<(), SavesError> {
    std::fs::create_dir_all(dir).map_err(SavesError::io("creating", dir))?;
    if store.is_dir() {
        copy_tree(store, dir)?;
    }
    Ok(())
}

/// Copies the files matching `paths` from `dir` to `store`; returns how many.
///
/// Each file is written next to its target and renamed over it, so a copy cut
/// short never leaves a broken file in the store.
pub fn snapshot(dir: &Path, paths: &[String], store: &Path) -> Result<usize, SavesError> {
    // Logins: readable by this user only, also when made by an older version.
    private_dir(store)?;
    std::fs::set_permissions(store, std::fs::Permissions::from_mode(0o700))
        .map_err(SavesError::io("protecting", store))?;
    let mut count = 0;
    for pattern in paths {
        for rel in matches(dir, pattern)? {
            let from = dir.join(&rel);
            if from.is_dir() {
                for file in files_below(&from)? {
                    copy_atomic(
                        &file,
                        &store
                            .join(&rel)
                            .join(file.strip_prefix(&from).unwrap_or(&file)),
                    )?;
                    count += 1;
                }
            } else if from.is_file() {
                copy_atomic(&from, &store.join(&rel))?;
                count += 1;
            }
        }
    }
    Ok(count)
}

/// Paths below `dir` matching `pattern`, relative to `dir`.
fn matches(dir: &Path, pattern: &str) -> Result<Vec<PathBuf>, SavesError> {
    let parts: Vec<&str> = pattern
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    if parts.is_empty() || parts.contains(&"..") || pattern.starts_with('/') {
        return Err(SavesError::Invalid(format!(
            "persist path {pattern:?} must be relative, without `..`"
        )));
    }
    let mut found = vec![PathBuf::new()];
    for part in parts {
        let mut next = Vec::new();
        for rel in found {
            if part.contains('*') {
                let Ok(entries) = std::fs::read_dir(dir.join(&rel)) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    if name.to_str().is_some_and(|n| glob(part, n)) {
                        next.push(rel.join(name));
                    }
                }
            } else if dir.join(&rel).join(part).exists() {
                next.push(rel.join(part));
            }
        }
        found = next;
    }
    found.sort();
    Ok(found)
}

/// `*` matches any run of characters.
fn glob(pattern: &str, name: &str) -> bool {
    let mut pieces = pattern.split('*');
    let first = pieces.next().unwrap_or_default();
    let Some(mut rest) = name.strip_prefix(first) else {
        return false;
    };
    let pieces: Vec<&str> = pieces.collect();
    let Some((last, middle)) = pieces.split_last() else {
        return rest.is_empty();
    };
    for piece in middle {
        match rest.find(piece) {
            Some(i) => rest = &rest[i + piece.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

fn files_below(dir: &Path) -> Result<Vec<PathBuf>, SavesError> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(SavesError::io("reading", dir))? {
        let path = entry.map_err(SavesError::io("reading", dir))?.path();
        if path.is_dir() {
            out.extend(files_below(&path)?);
        } else if path.is_file() {
            out.push(path);
        }
    }
    Ok(out)
}

fn copy_atomic(from: &Path, to: &Path) -> Result<(), SavesError> {
    if let Some(parent) = to.parent() {
        private_dir(parent)?;
    }
    let tmp = to.with_file_name(format!(
        ".{}.stdg-tmp",
        to.file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default()
    ));
    std::fs::copy(from, &tmp).map_err(SavesError::io("copying", from))?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))
        .map_err(SavesError::io("protecting", &tmp))?;
    std::fs::rename(&tmp, to).map_err(SavesError::io("writing", to))
}

/// Creates `dir` and missing parents as `0700`.
fn private_dir(dir: &Path) -> Result<(), SavesError> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(SavesError::io("creating", dir))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_matches_stars() {
        assert!(glob("*", "123"));
        assert!(glob("*.vdf", "config.vdf"));
        assert!(glob("a*b*c", "a-x-b-y-c"));
        assert!(!glob("a*b", "a-c"));
        assert!(!glob("*.vdf", "vdf"));
        assert!(glob("x", "x"));
        assert!(!glob("x", "xy"));
    }

    #[test]
    fn snapshot_then_restore_keeps_only_the_listed_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        for (path, text) in [
            ("Steam/config/loginusers.vdf", "login"),
            ("Steam/config/htmlcache/big", "cache"),
            ("Steam/local.vdf", "local"),
            ("Steam/userdata/42/config/localconfig.vdf", "u42"),
            ("Steam/userdata/7/config/localconfig.vdf", "u7"),
            ("Steam/userdata/7/760/screenshot.jpg", "pic"),
        ] {
            std::fs::create_dir_all(home.join(path).parent().expect("parent")).expect("mkdir");
            std::fs::write(home.join(path), text).expect("write");
        }
        let paths = [
            "Steam/config/loginusers.vdf",
            "Steam/local.vdf",
            "Steam/userdata/*/config",
            "Steam/missing.vdf",
        ]
        .map(String::from);
        assert_eq!(snapshot(home, &paths, store.path()).expect("snapshot"), 4);
        let mode = |p: &Path| std::fs::metadata(p).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode(store.path()), 0o700);
        assert_eq!(mode(&store.path().join("Steam/config")), 0o700);
        assert_eq!(mode(&store.path().join("Steam/local.vdf")), 0o600);
        assert!(!store.path().join("Steam/config/htmlcache").exists());
        assert!(!store.path().join("Steam/userdata/7/760").exists());

        let fresh = tempfile::tempdir().expect("tempdir");
        restore(store.path(), fresh.path()).expect("restore");
        assert_eq!(
            std::fs::read_to_string(
                fresh
                    .path()
                    .join("Steam/userdata/42/config/localconfig.vdf")
            )
            .expect("restored"),
            "u42"
        );
        assert_eq!(
            std::fs::read_to_string(fresh.path().join("Steam/local.vdf")).expect("restored"),
            "local"
        );
        // Nothing stored yet: nothing to restore.
        restore(&store.path().join("none"), fresh.path()).expect("empty restore");
    }

    #[test]
    fn persist_paths_stay_inside_the_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        for bad in ["/etc/passwd", "../x", "a/../../b", ""] {
            assert!(
                snapshot(dir.path(), &[bad.to_string()], dir.path()).is_err(),
                "{bad}"
            );
        }
    }
}
