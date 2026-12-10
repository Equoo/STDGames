//! `stdgames run --game <id> --mode <mode>`

use std::os::unix::process::ExitStatusExt as _;
use std::path::PathBuf;
use std::process::ExitStatus;

use anyhow::Context as _;
use stdg_core::{LaunchCtx, RunKind};
use stdg_exec::{DisplayCommand, run_pipeline, spawn_and_wait};
use stdg_launcher::plan::{Source, load_plan, load_plan_from};

use crate::client;
use crate::persist::Persist;
use crate::settings;

/// What to start at the core of the wrapped command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Program {
    /// The game's own executable.
    Game,
    /// `/bin/bash`, to inspect the environment the game would get.
    Shell,
}

/// Cache dirs some programs need to exist (`env` in `defaults/global.toml`).
const CACHE_VARS: &[&str] = &[
    "XDG_CACHE_HOME",
    "DXVK_STATE_CACHE_PATH",
    "VKD3D_SHADER_CACHE_PATH",
];

#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
pub(crate) fn run(
    game_id_str: &str,
    mode_id_str: &str,
    profile: Option<String>,
    source: Source,
    program: Program,
) -> anyhow::Result<u8> {
    let (registry, mut plan) = load_plan_from(game_id_str, mode_id_str, profile, source)?;
    // Held until the game exits, so an update does not delete its files.
    // Played remotely, nothing is installed.
    let _in_use = match source {
        Source::Local => crate::download::ensure_for_launch(game_id_str)?,
        Source::Remote => None,
    };

    if program == Program::Shell {
        plan.config.executable = PathBuf::from("/bin/bash");
        plan.config.args = vec![];
    }

    for need in &plan.config.needs {
        let (id, mode) = client::parse_need(need);
        client::ensure(id, mode)?;
    }

    println!("launching {} ({})", plan.game_id, plan.mode_id);
    // A client lives in scratch space, possibly wiped since the last start.
    if let Some(client) = &plan.config.client {
        std::fs::create_dir_all(&plan.config.root)?;
        client::setup(&plan.game_id.0, client)?;
    }
    if let Some(emulator) = stdg_launcher::emulator::client_for(&plan.config)? {
        std::fs::create_dir_all(&emulator.config.root)?;
        if let Some(config) = &emulator.config.client {
            client::setup(&emulator.id, config)?;
        }
        if emulator.if_running == stdg_runners_emulator::IfRunning::Error
            && client::is_running(&emulator.id)
        {
            anyhow::bail!("{} already runs; close it first", emulator.id);
        }
    }
    for var in CACHE_VARS {
        if let Some(dir) = plan.config.env.get(*var).filter(|d| d.starts_with('/')) {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {var} {dir}"))?;
        }
    }
    let persist = Persist::new(&plan.config)?;
    if let Some(persist) = &persist {
        persist.restore()?;
    }

    let session = stdg_exec::new_session_info(&std::env::temp_dir());
    println!("session: {}", session.id);

    let ctx = LaunchCtx {
        plan,
        session,
        bindings: Vec::new(),
        run_kind: RunKind::Live,
        wine_prefix: None,
    };

    let plan = ctx.plan.clone();
    let output = run_pipeline(&registry, ctx)?;
    if let Some((name, writes)) =
        settings::resolve(&plan, &output.bindings, output.wine_prefix.clone(), None)?
    {
        for skipped in stdg_settings::apply(&writes)? {
            tracing::warn!("{skipped}");
        }
        println!("settings: {name} ({} files)", writes.len());
    }
    let spec = output.outcome.into_command();

    println!("command: {}", DisplayCommand(&spec));
    println!();

    let syncing = persist.as_ref().map(Persist::sync_in_background);
    let status = spawn_and_wait(&spec, &output.guards);
    if let Some(syncing) = syncing {
        syncing.stop();
    }
    if let Some(persist) = &persist {
        persist.save()?;
    }
    // Host tools of a need may have changed its files, e.g. a refreshed login.
    for need in &plan.config.needs {
        let (id, mode) = client::parse_need(need);
        if let Err(e) = save_need(id, mode) {
            tracing::warn!("saving {id}'s kept files: {e:#}");
        }
    }
    let status = status?;

    println!("exited with {status}");
    Ok(exit_code(status))
}

fn save_need(id: &str, mode: &str) -> anyhow::Result<()> {
    let (_, plan) = load_plan(id, mode, None)?;
    if let Some(persist) = Persist::new(&plan.config)? {
        persist.save()?;
    }
    Ok(())
}

/// Shell-style exit code: the process's code, or `128 + signal`.
fn exit_code(status: ExitStatus) -> u8 {
    let code = status
        .code()
        .or_else(|| status.signal().map(|s| 128 + s))
        .unwrap_or(1);
    u8::try_from(code).unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_code_passes_through_normal_exits() {
        assert_eq!(exit_code(ExitStatus::from_raw(0)), 0);
        assert_eq!(exit_code(ExitStatus::from_raw(3 << 8)), 3);
    }

    #[test]
    fn exit_code_maps_signals_like_a_shell() {
        // Raw wait status 9 = killed by SIGKILL.
        assert_eq!(exit_code(ExitStatus::from_raw(9)), 137);
    }
}
