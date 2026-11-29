use std::{collections::BTreeMap, path::PathBuf};

use crate::{
    config::{ClientConfig, PersistConfig, SavesConfig, SettingsPreset},
    ids::GameId,
    target::TargetKind,
};

/// Config after cascade resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedConfig {
    /// The game this configuration belongs to.
    pub game_id: GameId,
    /// Steam app id.
    pub app_id: Option<String>,
    /// What kind of game this is.
    pub target: TargetKind,
    /// Install directory.
    pub root: PathBuf,
    /// Executable (or ROM), relative to `root`.
    pub executable: PathBuf,
    /// Arguments passed to the executable.
    pub args: Vec<String>,
    /// Programs prepended to the command.
    pub command_prefix: Vec<String>,
    /// Environment variables set for the game.
    pub env: BTreeMap<String, String>,
    /// Save locations and profile.
    pub saves: SavesConfig,
    /// Game settings presets, first matching one applied.
    pub settings: Vec<SettingsPreset>,
    /// Clients started first, as `id` or `id:mode`.
    pub needs: Vec<String>,
    /// Set when this config is a client.
    pub client: Option<ClientConfig>,
    /// Small files kept across launches.
    pub persist: Option<PersistConfig>,
    /// Opens the game file instead of the runner's own program, e.g. an
    /// emulator client's executable.
    pub program: Option<PathBuf>,
}
