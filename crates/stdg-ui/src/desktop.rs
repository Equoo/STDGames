//! The launcher's entry in the desktop's application menu
//! (`applications/stdgames.desktop` in the user's data dir), added when the
//! window opens and there is none. An entry someone else made is never
//! touched; ours is written again when the launcher it opens is gone (moved,
//! updated elsewhere).

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use crate::tray::logo;

const FILE: &str = "applications/stdgames.desktop";
/// Marks the entry as ours.
const MARK: &str = "X-STDGames-Generated=true";
const ICON_SIZE: u32 = 256;

/// Adds the entry if it is missing, off the UI thread. Development builds add
/// none: it would open a binary of `target/`.
pub fn install() {
    if cfg!(debug_assertions) {
        return;
    }
    std::thread::spawn(|| {
        let Some(home) = data_home() else { return };
        let Some(launcher) = launcher() else { return };
        match ensure(&home, &data_dirs(), &launcher) {
            Ok(true) => eprintln!("added to the applications: {}", home.join(FILE).display()),
            Ok(false) => {}
            Err(error) => eprintln!("adding {}: {error}", home.join(FILE).display()),
        }
    });
}

fn data_home() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
}

/// Where a package would have put an entry for everyone.
fn data_dirs() -> Vec<PathBuf> {
    let dirs = std::env::var_os("XDG_DATA_DIRS")
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    std::env::split_paths(&dirs).collect()
}

/// What opens the launcher: the bundle (`tools/bundle.sh`) or `AppImage`
/// itself, not the binary it extracts or mounts, which goes with the next
/// version.
fn launcher() -> Option<PathBuf> {
    ["STDG_BUNDLE", "APPIMAGE"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .find(|p| p.is_absolute() && p.is_file())
        .or_else(|| std::env::current_exe().ok())
}

/// Writes the entry and its icon under `home` unless there is one already;
/// `true` when written.
fn ensure(home: &Path, shared: &[PathBuf], launcher: &Path) -> io::Result<bool> {
    let path = home.join(FILE);
    // A link counts even when its target is away (an unmounted share).
    if path.symlink_metadata().is_ok() {
        if !is_outdated(&path) {
            return Ok(false);
        }
    } else if shared.iter().any(|dir| dir.join(FILE).is_file()) {
        return Ok(false);
    }
    let Some(exec) = exec(launcher) else {
        return Err(io::Error::other(format!(
            "{} cannot be written in a desktop entry",
            launcher.display()
        )));
    };
    let icon = home.join(format!(
        "icons/hicolor/{ICON_SIZE}x{ICON_SIZE}/apps/stdgames.png"
    ));
    for file in [&path, &icon] {
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir)?;
        }
    }
    logo(ICON_SIZE)
        .save_with_format(&icon, image::ImageFormat::Png)
        .map_err(io::Error::other)?;
    // The menu never reads a half-written entry.
    let partial = path.with_extension("desktop.part");
    fs::write(&partial, entry(&exec, launcher, &icon))?;
    fs::rename(&partial, &path)?;
    Ok(true)
}

/// Ours, and the launcher it opens is gone.
fn is_outdated(path: &Path) -> bool {
    if path.is_symlink() {
        return false;
    }
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    text.lines().any(|line| line == MARK)
        && text
            .lines()
            .find_map(|line| line.strip_prefix("TryExec="))
            .is_some_and(|launcher| !Path::new(&unescape(launcher)).exists())
}

fn entry(exec: &str, launcher: &Path, icon: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=STDGames\n\
         Comment=Game launcher\n\
         Exec={exec}\n\
         TryExec={}\n\
         Icon={}\n\
         Categories=Game;\n\
         Terminal=false\n\
         StartupWMClass=stdgames\n\
         {MARK}\n",
        escape(&launcher.to_string_lossy()),
        escape(&icon.to_string_lossy()),
    )
}

/// The `Exec` value running `launcher`: a quoted argument, then a string
/// value. `None` for a path the format cannot hold.
fn exec(launcher: &Path) -> Option<String> {
    let path = launcher
        .to_str()
        .filter(|p| !p.contains(char::is_control))?;
    let mut quoted = String::from("\"");
    for c in path.chars() {
        match c {
            '"' | '`' | '$' | '\\' => quoted.extend(['\\', c]),
            // `%` starts a field code.
            '%' => quoted.push_str("%%"),
            _ => quoted.push(c),
        }
    }
    quoted.push('"');
    Some(escape(&quoted))
}

/// A string value: the backslash is its only escape a path can need.
fn escape(value: &str) -> String {
    value.replace('\\', "\\\\")
}

fn unescape(value: &str) -> String {
    value.replace("\\\\", "\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_the_entry_once_and_renews_it_when_the_launcher_moved() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("share");
        let old = dir.path().join("old launcher");
        fs::write(&old, "").expect("write");

        assert!(ensure(&home, &[], &old).expect("first run"));
        let text = fs::read_to_string(home.join(FILE)).expect("entry");
        assert!(text.contains(&format!("Exec=\"{}\"\n", old.display())));
        let icon = text
            .lines()
            .find_map(|l| l.strip_prefix("Icon="))
            .expect("icon");
        assert!(Path::new(icon).is_file());

        let new = dir.path().join("new");
        assert!(!ensure(&home, &[], &new).expect("still there"));
        fs::remove_file(&old).expect("remove");
        assert!(ensure(&home, &[], &new).expect("moved"));
        let text = fs::read_to_string(home.join(FILE)).expect("entry");
        assert!(text.contains(&format!("Exec=\"{}\"\n", new.display())));
    }

    #[test]
    fn leaves_other_entries_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (home, shared) = (dir.path().join("home"), dir.path().join("shared"));
        let launcher = Path::new("/opt/stdgames");
        for base in [&home, &shared] {
            fs::create_dir_all(base.join("applications")).expect("mkdir");
        }
        // A package's.
        fs::write(shared.join(FILE), "[Desktop Entry]\n").expect("write");
        assert!(!ensure(&home, &[shared], launcher).expect("shared"));
        // The user's own.
        fs::write(home.join(FILE), "[Desktop Entry]\nTryExec=/gone\n").expect("write");
        assert!(!ensure(&home, &[], launcher).expect("own"));
        // A link to a share that is not mounted.
        fs::remove_file(home.join(FILE)).expect("remove");
        std::os::unix::fs::symlink("/not/mounted.desktop", home.join(FILE)).expect("link");
        assert!(!ensure(&home, &[], launcher).expect("link"));
    }

    #[test]
    fn quotes_the_launcher_path() {
        let exec = |p: &str| exec(Path::new(p));
        assert_eq!(exec("/a b/c").as_deref(), Some(r#""/a b/c""#));
        assert_eq!(exec("/50%/$x").as_deref(), Some(r#""/50%%/\\$x""#));
        assert_eq!(exec("/a\nb"), None);
    }
}
