//! The configuration cascade: global -> runner -> game -> mode.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::Deserialize;

use stdg_core::{
    ConfigError, CoreError, GameId, HostMatch, LayerRef, ModeId, PartialGameConfig,
    PartialModeConfig, ResolvedConfig,
};

/// Base of the cascade: values with no more-specific override anywhere.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct GlobalDefaults {
    /// Lowest-precedence `command_prefix`.
    #[serde(default)]
    pub command_prefix: Option<Vec<String>>,
    /// Lowest-precedence environment.
    #[serde(default)]
    pub env: Option<BTreeMap<String, String>>,
    /// Layers applied to every mode of every game.
    #[serde(default)]
    pub baseline_layers: Vec<LayerRef>,
    /// Named locations for `${storage.NAME}`.
    #[serde(default)]
    pub storage: BTreeMap<String, crate::StorageSpec>,
    /// Environment added on matching machines, over `env`.
    #[serde(default)]
    pub host_env: Vec<HostEnv>,
    /// Where games with `install` come from and go.
    #[serde(default)]
    pub download: DownloadConfig,
}

/// `[download]`: the game server and the install folder.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DownloadConfig {
    /// The game server's URL: `https://`, or `http://` for this machine
    /// (anywhere with `STDG_ALLOW_HTTP=1`).
    pub server: Option<String>,
    /// PEM file of CAs trusted for `server` on top of Mozilla's roots (a LAN
    /// server with its own CA). Default: `$STDG_SERVER_CA`.
    pub ca_file: Option<String>,
    /// Ignored: downloads need no token any more. Still read, so configs that
    /// set it keep loading.
    pub token_file: Option<String>,
    /// Installs go to `<dir>/<game>/`.
    #[serde(default = "default_install_dir")]
    pub dir: String,
    /// Sharing games with the LAN.
    #[serde(default)]
    pub lan: LanSettings,
    /// The `[storage.NAME]` (an sshfs one) holding the server's games, for
    /// games with `install = { ..., remote = true }` played without
    /// installing them.
    pub remote: Option<String>,
    /// Packages fetched while the launcher is idle, so the first launch
    /// does not wait for them: the default Proton.
    #[serde(default)]
    pub preload: Vec<String>,
}

/// `[download.lan]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LanSettings {
    /// Ask LAN peers before the game server.
    #[serde(default = "yes")]
    pub enabled: bool,
    /// UDP port for discovery, and the preferred TCP port for serving.
    #[serde(default = "default_lan_port")]
    pub port: u16,
    /// `host:port` peers asked directly, for networks without multicast.
    #[serde(default)]
    pub peers: Vec<String>,
}

fn yes() -> bool {
    true
}

fn default_lan_port() -> u16 {
    41_235
}

impl Default for LanSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            port: default_lan_port(),
            peers: Vec::new(),
        }
    }
}

fn default_install_dir() -> String {
    "${storage.scratch}/games".to_string()
}

impl Default for DownloadConfig {
    fn default() -> Self {
        Self {
            server: None,
            ca_file: None,
            token_file: None,
            dir: default_install_dir(),
            lan: LanSettings::default(),
            remote: None,
            preload: Vec::new(),
        }
    }
}

/// A `[[host_env]]` entry: `env` applies when the machine fits `match`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct HostEnv {
    /// Same conditions as a settings preset's `match`.
    #[serde(default, rename = "match")]
    pub when: HostMatch,
    /// The variables set.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// Runner-level defaults.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RunnerDefaults {
    /// `command_prefix` for every game of this runner.
    #[serde(default)]
    pub command_prefix: Option<Vec<String>>,
    /// Environment for every game of this runner.
    #[serde(default)]
    pub env: Option<BTreeMap<String, String>>,
    /// Layers for every mode of this runner.
    #[serde(default)]
    pub layers: Vec<LayerRef>,
    /// Default layers per mode.
    #[serde(default)]
    pub modes: BTreeMap<ModeId, ModeLayerDefaults>,
}

/// A runner's default layers for one mode.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ModeLayerDefaults {
    /// The layers, at most one per slot.
    #[serde(default)]
    pub layers: Vec<LayerRef>,
    /// Clients this mode needs, unless the game sets its own.
    pub needs: Option<Vec<String>>,
}

impl RunnerDefaults {
    /// This runner's default layers for `mode_id` (empty when it has none).
    pub fn layers_for(&self, mode_id: &ModeId) -> Vec<LayerRef> {
        self.modes
            .get(mode_id)
            .map(|m| m.layers.clone())
            .unwrap_or_default()
    }
}

/// Merges `global -> runner -> game -> mode` into a `ResolvedConfig`.
pub fn resolve_config(
    game_id: &GameId,
    global: &GlobalDefaults,
    runner_defaults: &RunnerDefaults,
    game: &PartialGameConfig,
    mode: &PartialModeConfig,
) -> Result<ResolvedConfig, CoreError> {
    let target = game
        .target
        .clone()
        .ok_or_else(|| ConfigError::MissingField {
            game_id: game_id.0.clone(),
            field: "target",
        })?;
    let installed = game
        .install
        .as_ref()
        .map(|i| PathBuf::from(format!("{}/{}/current", global.download.dir, i.game)));
    let root = game
        .root
        .clone()
        .or(installed)
        .ok_or_else(|| ConfigError::MissingField {
            game_id: game_id.0.clone(),
            field: "root",
        })?;
    let executable = game
        .executable
        .clone()
        .ok_or_else(|| ConfigError::MissingField {
            game_id: game_id.0.clone(),
            field: "executable",
        })?;

    let mut args = game.args.clone().unwrap_or_default();
    args.extend(mode.args.clone().unwrap_or_default());

    let command_prefix = game
        .command_prefix
        .clone()
        .or_else(|| runner_defaults.command_prefix.clone())
        .or_else(|| global.command_prefix.clone())
        .unwrap_or_default();

    let mut env = global.env.clone().unwrap_or_default();
    env.extend(runner_defaults.env.clone().unwrap_or_default());
    env.extend(game.env.clone().unwrap_or_default());
    env.extend(mode.env.clone().unwrap_or_default());

    Ok(ResolvedConfig {
        game_id: game_id.clone(),
        app_id: game.app_id.clone(),
        target,
        root,
        executable,
        args,
        command_prefix,
        env,
        saves: game.saves.clone().unwrap_or_default(),
        settings: game.settings.clone().unwrap_or_default(),
        needs: mode
            .needs
            .clone()
            .or_else(|| game.needs.clone())
            .unwrap_or_default(),
        client: game.client.clone(),
        persist: game.persist.clone(),
        program: None,
    })
}
