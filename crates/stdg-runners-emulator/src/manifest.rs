//! Declarative emulator descriptions.

use serde::Deserialize;

/// A single emulator, entirely declarative.
#[derive(Debug, Clone, Deserialize)]
pub struct EmulatorManifest {
    /// Unique emulator id.
    pub id: String,
    /// Platform ids this emulator runs.
    pub platforms: Vec<String>,
    /// Path to the emulator executable; the client's when `client` is set.
    #[serde(default)]
    pub binary: String,
    /// A client config (`clients/<id>.toml`) the emulator runs as: its
    /// program, env, setup and kept files are used for games too.
    pub client: Option<String>,
    /// What to do when that client already runs.
    #[serde(default)]
    pub if_running: IfRunning,
    /// Argument template.
    pub args: Vec<String>,
    /// Where the emulator may be installed (informational).
    #[serde(default)]
    pub detect_paths: Vec<String>,
}

/// A game launch while the emulator's client already runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IfRunning {
    /// Starts a second emulator with the game.
    #[default]
    NewInstance,
    /// Refuses the launch.
    Error,
}

impl EmulatorManifest {
    /// Parses a manifest from TOML.
    pub fn from_toml_str(s: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(s)
    }

    /// Whether this emulator runs `platform`.
    pub fn supports_platform(&self, platform: &str) -> bool {
        self.platforms.iter().any(|p| p == platform)
    }
}
