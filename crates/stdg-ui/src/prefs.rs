//! UI preferences kept between runs: theme and favorites, in the same file
//! as `stdg-gui`'s (`$XDG_CONFIG_HOME/stdgames/gui.toml`, else `~/.config`).
//! A missing or broken file gives the defaults; the UI never fails on it.

use std::{collections::BTreeSet, path::PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// `"dark"` or `"light"` (as `stdg-gui` writes it).
    pub theme: String,
    /// Game ids.
    pub favorites: BTreeSet<String>,
}

fn path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(base.join("stdgames").join("gui.toml"))
}

pub fn load() -> Prefs {
    path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|raw| toml::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn save(prefs: &Prefs) {
    let Some(path) = path() else { return };
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| {
            let raw = toml::to_string(prefs).map_err(std::io::Error::other)?;
            std::fs::write(&path, raw)
        });
    if let Err(error) = written {
        eprintln!("saving {}: {error}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_stdg_gui_writes() {
        let prefs: Prefs = toml::from_str("theme = \"light\"\nfavorites = [\"repo\"]\n").unwrap();
        assert_eq!(prefs.theme, "light");
        assert!(prefs.favorites.contains("repo"));
        let back: Prefs = toml::from_str(&toml::to_string(&prefs).unwrap()).unwrap();
        assert_eq!(back, prefs);
    }
}
