//! Loads a game config and resolves its `Plan`.

use std::path::PathBuf;

use anyhow::{Context as _, bail};
use stdg_core::{GameId, ModeId, PartialGameConfig, Plan};
use stdg_plan::{GlobalDefaults, RunnerDefaults, build_plan};
use stdg_registry::Registry;

use crate::defaults::{load_global_defaults, load_runner_defaults};
use crate::library::{config_dirs, find_config};
use crate::registry::build_registry;

/// Where a game's files come from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Source {
    /// Its `root`: the install for a game with `install`.
    #[default]
    Local,
    /// The remote storage (`[download] remote`), without installing it:
    /// for games with `install = { ..., remote = true }`.
    Remote,
}

/// Finds the config of `game_id` (a game or a client) in [`config_dirs`],
/// and resolves its plan in `mode_id` with the defaults and the registry.
///
/// `profile` overrides the game's `[saves] profile` and current profile.
pub fn load_plan(
    game_id_str: &str,
    mode_id_str: &str,
    profile: Option<String>,
) -> anyhow::Result<(Registry, Plan)> {
    load_plan_from(game_id_str, mode_id_str, profile, Source::Local)
}

/// [`load_plan`], with the game's files taken from `source`.
pub fn load_plan_from(
    game_id_str: &str,
    mode_id_str: &str,
    profile: Option<String>,
    source: Source,
) -> anyhow::Result<(Registry, Plan)> {
    let game_id = GameId(game_id_str.to_string());
    let mode_id = ModeId(mode_id_str.to_string());

    let config_path = find_config(&game_id).with_context(|| {
        format!(
            "no config file found for `{game_id}` (looked in {})",
            config_dirs()
                .iter()
                .map(|d| d.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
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
    if source == Source::Remote {
        game.root = Some(remote_root(&game_id, &game, &global_defaults)?);
    }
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

/// Whether `game` can be played from the remote storage: it says so, and
/// `[download] remote` names an sshfs storage.
pub fn remote_playable(game: &PartialGameConfig, global: &GlobalDefaults) -> bool {
    game.install.as_ref().is_some_and(|i| i.remote) && remote_storage(global).is_ok()
}

/// [`remote_playable`] with `defaults/global.toml`; `false` when it cannot
/// be read.
pub fn can_play_remotely(game: &PartialGameConfig) -> bool {
    load_global_defaults().is_ok_and(|global| remote_playable(game, &global))
}

/// `${storage.NAME}/GAME`: the game's dir on the remote storage.
fn remote_root(
    game_id: &GameId,
    game: &PartialGameConfig,
    global: &GlobalDefaults,
) -> anyhow::Result<PathBuf> {
    let Some(install) = game.install.as_ref().filter(|i| i.remote) else {
        bail!(
            "`{game_id}` cannot be played remotely: its config has no \
             `install = {{ game = \"...\", remote = true }}`"
        );
    };
    let storage = remote_storage(global)?;
    Ok(PathBuf::from(format!(
        "${{storage.{storage}}}/{}",
        install.game
    )))
}

/// `[download] remote`, checked to be an sshfs storage.
fn remote_storage(global: &GlobalDefaults) -> anyhow::Result<&str> {
    let name = global.download.remote.as_deref().context(
        "no remote storage: set `[download] remote` to an sshfs `[storage.NAME]` \
         in defaults/global.toml",
    )?;
    match global.storage.get(name) {
        Some(spec) if spec.sshfs.is_some() => Ok(name),
        Some(_) => bail!("`[download] remote = \"{name}\"`: [storage.{name}] has no `sshfs`"),
        None => {
            bail!("`[download] remote = \"{name}\"`: no [storage.{name}] in defaults/global.toml")
        }
    }
}

#[cfg(test)]
mod tests {
    use stdg_core::InstallConfig;
    use stdg_plan::{SshfsSpec, StorageSpec};

    use super::*;

    fn global(remote: Option<&str>, sshfs: bool) -> GlobalDefaults {
        let mut global = GlobalDefaults::default();
        global.download.remote = remote.map(str::to_string);
        global.storage.insert(
            "remote".to_string(),
            StorageSpec {
                candidates: vec!["/mnt/remote".to_string()],
                writable: true,
                warn_above_mb: None,
                sshfs: sshfs.then(|| SshfsSpec {
                    host: "games.lan".to_string(),
                    port: 2222,
                    user: Some("std".to_string()),
                    path: String::new(),
                    identity: None,
                }),
            },
        );
        global
    }

    fn game(remote: bool) -> PartialGameConfig {
        PartialGameConfig {
            install: Some(InstallConfig {
                game: "repo".to_string(),
                remote,
            }),
            ..PartialGameConfig::default()
        }
    }

    #[test]
    fn a_remote_game_runs_from_its_dir_on_the_remote_storage() {
        let id = GameId("repo".to_string());
        let root = remote_root(&id, &game(true), &global(Some("remote"), true)).expect("root");
        assert_eq!(root, PathBuf::from("${storage.remote}/repo"));
        assert!(remote_playable(&game(true), &global(Some("remote"), true)));
    }

    #[test]
    fn remote_play_needs_the_game_and_an_sshfs_storage() {
        let id = GameId("repo".to_string());
        let error = |game: &PartialGameConfig, global: &GlobalDefaults| {
            format!("{:#}", remote_root(&id, game, global).expect_err("refused"))
        };
        assert!(error(&game(false), &global(Some("remote"), true)).contains("remote = true"));
        assert!(error(&game(true), &global(None, true)).contains("[download] remote"));
        assert!(error(&game(true), &global(Some("remote"), false)).contains("has no `sshfs`"));
        assert!(error(&game(true), &global(Some("other"), true)).contains("no [storage.other]"));
        assert!(!remote_playable(
            &game(false),
            &global(Some("remote"), true)
        ));
        assert!(!remote_playable(&game(true), &global(None, true)));
    }
}
