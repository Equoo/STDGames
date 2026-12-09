//! `stdgames settings ...` and the settings step of `run` / `explain`.

use anyhow::Context as _;
use clap::Subcommand;
use stdg_core::{Binding, LaunchCtx, Plan, RunKind, WinePrefix};
use stdg_launcher::library::find_config;
use stdg_launcher::plan::load_plan;
use stdg_saves::{Os, PathContext};
use stdg_settings::{Action, HostFacts, SettingsError, Write};

use crate::preset_toml;
use crate::{GAME_HELP, MODE_HELP, PROFILE_HELP};

/// `stdgames settings` subcommands.
#[derive(Debug, Subcommand)]
pub(crate) enum SettingsCommand {
    /// Print this machine's facts and the preset a game would use here.
    Show {
        #[arg(long, help = GAME_HELP)]
        game: String,
        #[arg(long, help = MODE_HELP)]
        mode: String,
    },
    /// Read the game's current settings back into a preset: its `from` files,
    /// and its INI, JSON and registry values in the game config.
    Capture {
        #[arg(long, help = GAME_HELP)]
        game: String,
        #[arg(long, help = MODE_HELP)]
        mode: String,
        /// The preset to update.
        #[arg(long)]
        preset: String,
        #[arg(long, help = PROFILE_HELP)]
        profile: Option<String>,
    },
}

/// The preset for this machine (or `name`) and its writes.
pub(crate) fn resolve(
    plan: &Plan,
    bindings: &[Binding],
    wine: Option<WinePrefix>,
    name: Option<&str>,
) -> Result<Option<(String, Vec<Write>)>, SettingsError> {
    let presets = &plan.config.settings;
    let preset = match name {
        Some(name) => Some(
            presets
                .iter()
                .find(|p| p.name == name)
                .ok_or_else(|| SettingsError::NoSuchPreset(name.to_string()))?,
        ),
        None => stdg_settings::select(presets, &HostFacts::detect())?,
    };
    let Some(preset) = preset else {
        return Ok(None);
    };
    let cx = PathContext::from_env(Os::of(&plan.target), wine);
    let writes = stdg_settings::plan(preset, &cx, &plan.config.root, bindings)?;
    Ok(Some((preset.name.clone(), writes)))
}

#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
pub(crate) fn print_writes(writes: &[Write]) {
    for w in writes {
        match &w.action {
            Action::Copy { from } => println!("  {} <- {}", w.file.guest.display(), from.display()),
            Action::Ini(keys) => {
                println!("  {}", w.file.guest.display());
                for k in keys {
                    let section = k
                        .section
                        .as_deref()
                        .map(|s| format!("[{s}] "))
                        .unwrap_or_default();
                    println!("    {section}{}={}", k.key, k.value);
                }
            }
            Action::Json(keys) => {
                println!("  {}", w.file.guest.display());
                for k in keys {
                    println!("    {} = {}", k.key, k.value);
                }
            }
            Action::Registry(values) => {
                println!("  {}", w.file.guest.display());
                for v in values {
                    println!("    [{}] {} = {}", v.key, v.name, v.data);
                }
            }
        }
        if w.file.write != w.file.guest {
            println!("    (written to {})", w.file.write.display());
        }
    }
}

/// Runs a settings subcommand.
#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
pub(crate) fn run(command: SettingsCommand) -> anyhow::Result<()> {
    match command {
        SettingsCommand::Show { game, mode } => {
            let facts = HostFacts::detect();
            println!("hostname:   {}", facts.hostname);
            println!("machine_id: {}", facts.machine_id);
            println!("kernel:     {}", facts.kernel);
            for gpu in &facts.gpus {
                println!(
                    "gpu:        vendor 0x{:04x} device 0x{:04x}",
                    gpu.vendor, gpu.device
                );
            }
            let (_, plan) = load_plan(&game, &mode, None)?;
            let names: Vec<&str> = plan
                .config
                .settings
                .iter()
                .map(|p| p.name.as_str())
                .collect();
            println!(
                "presets:    {}",
                if names.is_empty() {
                    "none".to_string()
                } else {
                    names.join(", ")
                }
            );
            match stdg_settings::select(&plan.config.settings, &facts)? {
                Some(p) => println!("selected:   {}", p.name),
                None => println!("selected:   none"),
            }
            Ok(())
        }
        SettingsCommand::Capture {
            game,
            mode,
            preset,
            profile,
        } => {
            let (registry, plan) = load_plan(&game, &mode, profile)?;
            let old = plan
                .config
                .settings
                .iter()
                .find(|p| p.name == preset)
                .cloned()
                .ok_or_else(|| SettingsError::NoSuchPreset(preset.clone()))?;
            let ctx = LaunchCtx {
                plan: plan.clone(),
                session: stdg_exec::new_session_info(&std::env::temp_dir()),
                bindings: Vec::new(),
                run_kind: RunKind::DryRun,
                wine_prefix: None,
            };
            let output = stdg_exec::run_pipeline(&registry, ctx)?;
            let (_, writes) = resolve(&plan, &output.bindings, output.wine_prefix, Some(&preset))?
                .context("no preset selected")?;
            let captured = stdg_settings::capture(&old, &writes)?;
            for saved in &captured.files {
                println!("saved {}", saved.display());
            }
            for key in &captured.missing {
                println!("not in the game's files, kept: {key}");
            }
            let path = find_config(&plan.game_id).context("game config moved")?;
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("reading {}", path.display()))?;
            let (text, changed) = preset_toml::update(&text, &old, &captured.preset)
                .with_context(|| format!("updating {}", path.display()))?;
            if !changed.is_empty() {
                std::fs::write(&path, text)
                    .with_context(|| format!("writing {}", path.display()))?;
                println!("updated {}:", path.display());
                for line in changed {
                    println!("  {line}");
                }
            }
            Ok(())
        }
    }
}
