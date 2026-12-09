//! Where the runtime keeps its per-user data.

use std::path::PathBuf;

/// The error when no data home can be found.
pub(crate) const NO_DATA_HOME: &str = "neither XDG_DATA_HOME nor HOME is set";

/// `$XDG_DATA_HOME` or `~/.local/share`.
pub fn data_home() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
}

/// `<data home>/stdgames/saves`: every game's save profiles.
pub fn saves_store() -> anyhow::Result<PathBuf> {
    data_home()
        .map(|d| d.join("stdgames/saves"))
        .ok_or_else(|| anyhow::anyhow!(NO_DATA_HOME))
}

/// `<data home>/stdgames/ludusavi/index.json`: where games keep their saves.
pub fn manifest_index_path() -> anyhow::Result<PathBuf> {
    data_home()
        .map(|d| d.join("stdgames/ludusavi/index.json"))
        .ok_or_else(|| anyhow::anyhow!(NO_DATA_HOME))
}

/// `<data home>/stdgames/steam-cloud/login.json`: the kept Steam login.
pub fn steam_login() -> anyhow::Result<PathBuf> {
    stdg_steamcloud::Login::default_path().ok_or_else(|| anyhow::anyhow!(NO_DATA_HOME))
}
