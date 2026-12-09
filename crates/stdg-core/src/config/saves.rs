//! The `[saves]` section of a game config.

use serde::Deserialize;

/// Where a game keeps its saves and configs, and which profile to use.
///
/// Locations come from the Ludusavi manifest first, then `paths`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct SavesConfig {
    /// Ludusavi manifest entry; looked up by `app_id` when unset.
    pub manifest_name: Option<String>,
    /// Extra locations in Ludusavi syntax, e.g. `<winAppData>/Studio/Game`.
    #[serde(default)]
    pub paths: Vec<String>,
    /// Profile to use; the game's current profile when unset.
    pub profile: Option<String>,
    /// How the game dir is mounted.
    #[serde(default)]
    pub game_dir: GameDir,
    /// Dir for the game dir's writes (caches, logs), `profile` to keep them in
    /// the save profile; default `${storage.scratch}/saves`, `profile` for ROM
    /// games (emulators save next to the ROM). Save dirs inside the game dir
    /// stay in the profile.
    pub root_store: Option<String>,
    /// Read-only dirs shown under writable ones, e.g. a prebuilt install on
    /// shared storage.
    #[serde(default)]
    pub overlays: Vec<Overlay>,
    /// Sync the save dirs with the game's Steam Cloud (`app_id`) around each
    /// launch; needs `stdgames steam login`.
    #[serde(default)]
    pub steam_cloud: bool,
}

/// `lower` shown under `path`; writes land in `path` itself, as the host sees it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overlay {
    /// The writable dir, mounted over itself.
    pub path: String,
    /// Read-only content; skipped when missing.
    pub lower: String,
}

/// How the game dir is mounted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GameDir {
    /// Read-only, writes kept in the save profile.
    #[default]
    Overlay,
    /// As is, writable: for clients that update themselves in scratch space.
    Direct,
}
