//! Loads a game config and resolves its `Plan`.

use std::path::PathBuf;

use anyhow::Context as _;
use stdg_core::{GameId, ModeId, PartialGameConfig, Plan};
use stdg_plan::{RunnerDefaults, build_plan};
use stdg_registry::Registry;

use crate::defaults::{load_global_defaults, load_runner_defaults};
use crate::registry::build_registry;

/// Where game and client configs are looked up, in order.
pub(crate) const CONFIG_DIRS: [&str; 4] =
    ["games", "clients", "examples/games", "examples/clients"];

pub(crate) fn find_game_config(game_id: &GameId) -> Option<PathBuf> {
    CONFIG_DIRS
        .iter()
        .map(|dir| PathBuf::from(dir).join(format!("{}.toml", game_id.0)))
        .find(|p| p.is_file())
}

/// `profile` overrides the game's `[saves] profile` and current profile.
pub(crate) fn load_plan(
    game_id_str: &str,
    mode_id_str: &str,
    profile: Option<String>,
) -> anyhow::Result<(Registry, Plan)> {
    let game_id = GameId(game_id_str.to_string());
    let mode_id = ModeId(mode_id_str.to_string());

    let config_path = find_game_config(&game_id).with_context(|| {
        format!(
            "no config file found for `{game_id}` (looked in {})",
            CONFIG_DIRS.map(|d| format!("./{d}")).join(", ")
        )
    })?;
    let raw = std::fs::read_to_string(&config_path)
        .with_context(|| format!("reading {}", config_path.display()))?;
    let mut game: PartialGameConfig =
        toml::from_str(&raw).with_context(|| format!("parsing {}", config_path.display()))?;
    if profile.is_some() {
        game.saves.get_or_insert_with(Default::default).profile = profile;
    }

    let registry = build_registry();

    let global_defaults = load_global_defaults()?;
    let runner_defaults = match &game.target {
        Some(target) => load_runner_defaults(target)?,
        None => RunnerDefaults::default(),
    };

    let mut plan = build_plan(
        &game_id,
        &mode_id,
        &global_defaults,
        &runner_defaults,
        &game,
        &registry,
        &registry,
    )
    .with_context(|| format!("planning game `{game_id}` in mode `{mode_id}`"))?;
    crate::emulator::inherit(&mut plan.config)
        .with_context(|| format!("loading the emulator client of `{game_id}`"))?;

    // Preset files are relative to the game config's dir.
    let config_dir = std::path::absolute(&config_path)?
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default();
    for file in plan
        .config
        .settings
        .iter_mut()
        .flat_map(|p| p.files.iter_mut())
    {
        if file.from.is_relative() {
            file.from = config_dir.join(&file.from);
        }
    }

    Ok((registry, plan))
}
