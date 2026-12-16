//! The planner: turns `(game config, mode)` into a `Plan`.

mod cascade;
mod expand;
mod package;
mod storage;
mod validate;

use std::collections::BTreeMap;

use stdg_core::{
    CoreError, GameId, LayerRef, ModeId, PartialGameConfig, Plan, RunnerCatalog, SAVES_LAYER_ID,
    Slot,
};

pub use cascade::{
    DownloadConfig, GlobalDefaults, HostEnv, LanSettings, ModeLayerDefaults, RunnerDefaults,
    resolve_config,
};
pub use expand::expand_global;
pub use storage::{SshfsSpec, StorageSpec, pick as pick_storage};
pub use validate::{assign_slots, check_capabilities, check_mandatory_slots, validate_plan};

/// The final layer assignment: at most one layer per slot.
pub type SlotMap = BTreeMap<Slot, LayerRef>;

/// Builds a `Plan` for `game_id` in `mode_id`.
pub fn build_plan(
    game_id: &GameId,
    mode_id: &ModeId,
    global: &GlobalDefaults,
    runner_defaults: &RunnerDefaults,
    game: &PartialGameConfig,
    catalog: &dyn stdg_core::LayerCatalog,
    runners: &dyn RunnerCatalog,
) -> Result<Plan, CoreError> {
    let mode = match game.modes.as_ref().and_then(|modes| modes.get(mode_id)) {
        Some(mode) if mode.enabled != Some(false) => mode.clone(),
        _ => return Err(CoreError::ModeDisabled(mode_id.clone())),
    };

    let mut config = resolve_config(game_id, global, runner_defaults, game, &mode)?;

    let runner = runners
        .find_for_target(&config.target)
        .ok_or_else(|| CoreError::NoRunnerForTarget(config.target.clone()))?;
    let runner_id = runner.id();

    if mode.needs.is_none() && game.needs.is_none() {
        config.needs = runner_defaults
            .modes
            .get(mode_id)
            .and_then(|m| m.needs.clone())
            .unwrap_or_default();
    }

    let env = |name: &str| std::env::var(name).ok();
    let storage = storage::Storage::new(&global.storage, &env);
    let storage_var = |name: &str| storage.get(name);
    let packages = package::Packages::new(global);
    let package_var = |name: &str| packages.get(name);
    let vars = expand::expand_config(
        &mut config,
        mode_id,
        &runner_id,
        &env,
        &storage_var,
        &package_var,
    )?;
    let mut needed = packages.take();

    // Later tiers override earlier ones per slot; `saves` is always there.
    let mut tiers: [Vec<LayerRef>; 6] = [
        vec![LayerRef::new(SAVES_LAYER_ID)],
        global.baseline_layers.clone(),
        runner_defaults.layers.clone(),
        runner_defaults.layers_for(mode_id),
        game.layers.clone().unwrap_or_default(),
        mode.layers.unwrap_or_default(),
    ];
    for layer_ref in tiers.iter_mut().flatten() {
        expand::expand_layer_ref(layer_ref, &vars)?;
    }
    let slots = validate_plan(&config, &tiers, catalog)?;
    needed.extend(packages.take_used(slots.values()));

    Ok(Plan {
        game_id: game_id.clone(),
        mode_id: mode_id.clone(),
        target: config.target.clone(),
        runner: runner_id,
        slots,
        config,
        packages: needed,
    })
}

#[cfg(test)]
mod tests;
