//! Save profiles: a game's saves live in named profiles under
//! `<data home>/stdgames/saves/<game>/`, and launches use the current one.
//!
//! ```no_run
//! use stdg_launcher::saves;
//!
//! saves::create("repo", "speedrun", Some("default"))?;
//! saves::set_current("repo", "speedrun")?;
//! for profile in saves::list("repo")? {
//!     let mark = if profile.current { "*" } else { " " };
//!     println!("{mark} {} ({} bytes)", profile.name, profile.size);
//! }
//! # Ok::<(), anyhow::Error>(())
//! ```

use std::path::Path;
use std::process::Command;

use anyhow::Context as _;
pub use stdg_saves::ProfileName;
use stdg_saves::{GameSaves, MANIFEST_URL, ManifestIndex};

use crate::paths::{manifest_index_path, saves_store};
use crate::storage::dir_size;

/// One save profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    /// Its name.
    pub name: ProfileName,
    /// Bytes in it.
    pub size: u64,
    /// The one launches use.
    pub current: bool,
}

/// The profiles of `game` (a config id).
pub fn game_saves(game: &str) -> anyhow::Result<GameSaves> {
    Ok(GameSaves::new(&saves_store()?, game)?)
}

/// `game`'s profiles, sorted; empty before its first launch.
pub fn list(game: &str) -> anyhow::Result<Vec<Profile>> {
    list_of(&game_saves(game)?)
}

fn list_of(saves: &GameSaves) -> anyhow::Result<Vec<Profile>> {
    let current = saves.current()?;
    Ok(saves
        .list()?
        .into_iter()
        .map(|name| Profile {
            size: dir_size(&saves.profile_dir(&name)),
            current: name == current,
            name,
        })
        .collect())
}

/// Creates profile `name`, empty or as a copy of profile `from`.
pub fn create(game: &str, name: &str, from: Option<&str>) -> anyhow::Result<()> {
    let from = from.map(str::parse::<ProfileName>).transpose()?;
    create_in(&game_saves(game)?, name, from.as_ref())
}

fn create_in(saves: &GameSaves, name: &str, from: Option<&ProfileName>) -> anyhow::Result<()> {
    saves.create(&name.parse()?, from)?;
    Ok(())
}

/// Makes profile `name` the one the next launches use.
pub fn set_current(game: &str, name: &str) -> anyhow::Result<()> {
    set_current_in(&game_saves(game)?, name)
}

fn set_current_in(saves: &GameSaves, name: &str) -> anyhow::Result<()> {
    saves.set_current(&name.parse()?)?;
    Ok(())
}

/// Writes profile `name` to the `.tar.gz` archive `out`.
pub fn export(game: &str, name: &str, out: &Path) -> anyhow::Result<()> {
    game_saves(game)?.export(&name.parse()?, out)?;
    Ok(())
}

/// Creates profile `name` from an archive made by [`export`].
pub fn import(game: &str, name: &str, file: &Path) -> anyhow::Result<()> {
    game_saves(game)?.import(&name.parse()?, file)?;
    Ok(())
}

/// Rebuilds the index of where games keep their saves from the Ludusavi
/// manifest at `from`, or downloaded (with `curl`); returns the games indexed.
pub fn update_manifest(from: Option<&Path>) -> anyhow::Result<usize> {
    let index_path = manifest_index_path()?;
    let downloaded = index_path.with_file_name("manifest.yaml");
    let manifest = if let Some(path) = from {
        path
    } else {
        download(MANIFEST_URL, &downloaded)?;
        &downloaded
    };
    let yaml = std::fs::read_to_string(manifest)
        .with_context(|| format!("reading {}", manifest.display()))?;
    let index = ManifestIndex::from_manifest_yaml(&yaml)?;
    index.save(&index_path)?;
    if from.is_none() {
        // Only the index is kept; failing to delete the download is harmless.
        let _ = std::fs::remove_file(&downloaded);
    }
    Ok(index.len())
}

fn download(url: &str, to: &Path) -> anyhow::Result<()> {
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let status = Command::new("curl")
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--output",
        ])
        .arg(to)
        .arg(url)
        .status()
        .context("running curl")?;
    anyhow::ensure!(status.success(), "downloading {url} failed: curl {status}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(profiles: &[Profile]) -> Vec<(String, bool)> {
        profiles
            .iter()
            .map(|p| (p.name.to_string(), p.current))
            .collect()
    }

    #[test]
    fn profiles_are_listed_sized_and_switched() {
        let store = tempfile::tempdir().expect("tempdir");
        let saves = GameSaves::new(store.path(), "g").expect("saves");
        assert_eq!(list_of(&saves).expect("list"), Vec::new());

        create_in(&saves, "default", None).expect("create");
        let default: ProfileName = "default".parse().expect("name");
        std::fs::write(saves.profile_dir(&default).join("a.sav"), [0; 1536]).expect("write");
        create_in(&saves, "speedrun", Some(&default)).expect("copy");
        let listed = list_of(&saves).expect("list");
        assert_eq!(
            names(&listed),
            [
                ("default".to_string(), true),
                ("speedrun".to_string(), false)
            ]
        );
        assert_eq!(listed[1].size, 1536, "a copy");

        set_current_in(&saves, "speedrun").expect("use");
        assert_eq!(
            names(&list_of(&saves).expect("list")),
            [
                ("default".to_string(), false),
                ("speedrun".to_string(), true)
            ]
        );
    }

    #[test]
    fn bad_names_and_missing_profiles_are_errors() {
        let store = tempfile::tempdir().expect("tempdir");
        let saves = GameSaves::new(store.path(), "g").expect("saves");
        assert!(create_in(&saves, "../x", None).is_err());
        assert!(create_in(&saves, "", None).is_err());
        assert!(set_current_in(&saves, "absent").is_err());
        create_in(&saves, "p", None).expect("create");
        assert!(create_in(&saves, "p", None).is_err(), "exists");
        assert!(GameSaves::new(store.path(), "../g").is_err());
    }
}
