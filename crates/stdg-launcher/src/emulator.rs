//! Emulators run as clients: a ROM game uses its emulator client's program,
//! env, setup and kept files, so both share configs and BIOS files.

use stdg_core::{ResolvedConfig, TargetKind};
use stdg_runners_emulator::IfRunning;

use crate::clients::DEFAULT_MODE;
use crate::plan::load_plan;

/// The client a ROM game's emulator runs as.
#[derive(Debug, Clone)]
pub struct EmulatorClient {
    /// The client's config id.
    pub id: String,
    /// The client's config, in its default mode.
    pub config: ResolvedConfig,
    /// What to do when the emulator already runs.
    pub if_running: IfRunning,
}

/// The emulator client of a ROM game: `None` for other games and for
/// emulators without `client`.
pub fn client_for(config: &ResolvedConfig) -> anyhow::Result<Option<EmulatorClient>> {
    let TargetKind::Rom(platform) = &config.target else {
        return Ok(None);
    };
    let manifests = crate::registry::emulator_manifests();
    let Some(manifest) = manifests.iter().find(|m| m.supports_platform(&platform.0)) else {
        return Ok(None);
    };
    let Some(id) = &manifest.client else {
        return Ok(None);
    };
    let (_, plan) = load_plan(id, DEFAULT_MODE, None)?;
    Ok(Some(EmulatorClient {
        id: id.clone(),
        config: plan.config,
        if_running: manifest.if_running,
    }))
}

/// Gives a ROM game its emulator client's program, env (the game's wins),
/// overlays and kept files (unless the game has its own).
pub fn inherit(config: &mut ResolvedConfig) -> anyhow::Result<()> {
    let Some(client) = client_for(config)? else {
        return Ok(());
    };
    let emulator = client.config;
    let mut env = emulator.env;
    env.extend(std::mem::take(&mut config.env));
    config.env = env;
    if config.persist.is_none() {
        config.persist = emulator.persist;
    }
    // e.g. keys and firmware on shared storage.
    config.saves.overlays.extend(emulator.saves.overlays);
    config.program = Some(emulator.root.join(&emulator.executable));
    Ok(())
}
