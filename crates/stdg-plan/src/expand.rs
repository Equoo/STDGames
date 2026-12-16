//! `${...}` variable expansion in config strings.
//!
//! - `${env:NAME}`: environment variable; a leading `~` means `${env:HOME}`.
//! - `${game.id}`, `${game.app_id}`, `${game.root}`, `${game.executable}`, `${mode.id}`, `${runner.id}`.
//! - `${launcher.cwd}`, `${launcher.dir}`: launcher working dir and executable dir.
//! - `${storage.NAME}`: a `[storage.NAME]` location of `defaults/global.toml`.
//! - `${package.NAME}`: where the game server's package NAME is installed. NAME may hold
//!   variables: `${package.onlinefix-${game.id}}`.
//! - `$$`: a literal `$`.

use std::path::PathBuf;

use stdg_core::{ConfigError, CoreError, LayerRef, ModeId, ResolvedConfig, RunnerId};

/// Values available to `${...}` references.
pub struct Vars<'a> {
    /// `${game.id}`.
    pub game_id: String,
    /// `${game.app_id}`.
    pub game_app_id: Option<String>,
    /// `${game.root}`; `None` while expanding `root` itself.
    pub game_root: Option<String>,
    /// `${game.executable}`; `None` while expanding `root` or `executable`.
    pub game_executable: Option<String>,
    /// `${launcher.cwd}`.
    pub launcher_cwd: Option<String>,
    /// `${launcher.dir}`.
    pub launcher_dir: Option<String>,
    /// `${mode.id}`.
    pub mode_id: String,
    /// `${runner.id}`.
    pub runner_id: String,
    /// Environment lookup.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// `${storage.NAME}` lookup.
    pub storage: &'a dyn Fn(&str) -> Result<String, String>,
    /// `${package.NAME}` lookup.
    pub package: &'a dyn Fn(&str) -> Result<String, String>,
}

impl std::fmt::Debug for Vars<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vars")
            .field("game_id", &self.game_id)
            .field("game_app_id", &self.game_app_id)
            .field("game_root", &self.game_root)
            .field("game_executable", &self.game_executable)
            .field("launcher_cwd", &self.launcher_cwd)
            .field("launcher_dir", &self.launcher_dir)
            .field("mode_id", &self.mode_id)
            .field("runner_id", &self.runner_id)
            .finish_non_exhaustive()
    }
}

impl Vars<'_> {
    fn lookup(&self, name: &str) -> Result<String, String> {
        if let Some(var) = name.strip_prefix("env:") {
            return (self.env)(var)
                .ok_or_else(|| format!("environment variable `{var}` is not set"));
        }
        if let Some(name) = name.strip_prefix("storage.") {
            return (self.storage)(name);
        }
        if let Some(name) = name.strip_prefix("package.") {
            return (self.package)(&expand(name, self)?);
        }
        let value = match name {
            "game.id" => Some(&self.game_id),
            "mode.id" => Some(&self.mode_id),
            "runner.id" => Some(&self.runner_id),
            "game.app_id" => self.game_app_id.as_ref(),
            "game.root" => self.game_root.as_ref(),
            "game.executable" => self.game_executable.as_ref(),
            "launcher.cwd" => self.launcher_cwd.as_ref(),
            "launcher.dir" => self.launcher_dir.as_ref(),
            _ => return Err(format!("unknown variable `${{{name}}}`")),
        };
        value
            .cloned()
            .ok_or_else(|| format!("`${{{name}}}` cannot be used here"))
    }
}

/// Expands every `${...}` reference in `input`.
pub fn expand(input: &str, vars: &Vars<'_>) -> Result<String, String> {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;

    if rest == "~" || rest.starts_with("~/") {
        out.push_str(&vars.lookup("env:HOME")?);
        rest = &rest[1..];
    }

    while let Some(pos) = rest.find('$') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 1..];
        if let Some(tail) = after.strip_prefix('$') {
            out.push('$');
            rest = tail;
        } else if let Some(body) = after.strip_prefix('{') {
            let end = closing_brace(body).ok_or_else(|| format!("unclosed `${{` in {input:?}"))?;
            out.push_str(&vars.lookup(&body[..end])?);
            rest = &body[end + 1..];
        } else {
            return Err(format!(
                "lone `$` in {input:?} (write `$$` for a literal `$`)"
            ));
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// Where the `}` closing a reference is, past the references inside it.
fn closing_brace(body: &str) -> Option<usize> {
    let mut depth = 0;
    for (at, c) in body.char_indices() {
        match c {
            '{' => depth += 1,
            '}' if depth == 0 => return Some(at),
            '}' => depth -= 1,
            _ => {}
        }
    }
    None
}

fn expand_at(
    input: &str,
    vars: &Vars<'_>,
    location: impl Into<String>,
) -> Result<String, CoreError> {
    expand(input, vars).map_err(|reason| {
        ConfigError::Expansion {
            location: location.into(),
            reason,
        }
        .into()
    })
}

fn path_str(path: &std::path::Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Expands a global setting: `${env:..}`, `${storage.NAME}` and `${launcher.*}` only.
pub fn expand_global(input: &str, global: &crate::GlobalDefaults) -> Result<String, String> {
    let env = |name: &str| std::env::var(name).ok();
    let storage = crate::storage::Storage::new(&global.storage, &env);
    let storage_var = |name: &str| storage.get(name);
    let vars = Vars {
        game_id: String::new(),
        game_app_id: None,
        game_root: None,
        game_executable: None,
        launcher_cwd: std::env::current_dir().ok().map(|p| path_str(&p)),
        launcher_dir: std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(path_str)),
        mode_id: String::new(),
        runner_id: String::new(),
        env: &env,
        storage: &storage_var,
        package: &|_| Err("no package here".to_string()),
    };
    if input.contains("${game.") || input.contains("${mode.") || input.contains("${runner.") {
        return Err(format!(
            "{input:?}: only env, storage and launcher variables here"
        ));
    }
    expand(input, &vars)
}

/// Expands every string of `config` in place and returns the final variables.
pub(crate) fn expand_config<'a>(
    config: &mut ResolvedConfig,
    mode_id: &ModeId,
    runner_id: &RunnerId,
    env: &'a dyn Fn(&str) -> Option<String>,
    storage: &'a dyn Fn(&str) -> Result<String, String>,
    package: &'a dyn Fn(&str) -> Result<String, String>,
) -> Result<Vars<'a>, CoreError> {
    let mut vars = Vars {
        game_id: config.game_id.0.clone(),
        game_app_id: config.app_id.clone(),
        game_root: None,
        game_executable: None,
        launcher_cwd: std::env::current_dir().ok().map(|p| path_str(&p)),
        launcher_dir: std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(path_str)),
        mode_id: mode_id.0.clone(),
        runner_id: runner_id.0.clone(),
        env,
        storage,
        package,
    };

    // `root` first, then `executable`: later values may refer to them.
    config.root = PathBuf::from(expand_at(&path_str(&config.root), &vars, "root")?);
    vars.game_root = Some(path_str(&config.root));
    config.executable = PathBuf::from(expand_at(
        &path_str(&config.executable),
        &vars,
        "executable",
    )?);
    vars.game_executable = Some(path_str(&config.executable));

    for arg in &mut config.args {
        *arg = expand_at(arg, &vars, "args")?;
    }
    for item in &mut config.command_prefix {
        *item = expand_at(item, &vars, "command_prefix")?;
    }
    for (key, value) in &mut config.env {
        *value = expand_at(value, &vars, format!("env {key}"))?;
    }
    config.saves.root_store = match config.saves.root_store.as_deref() {
        Some("profile") => None,
        Some(dir) => Some(expand_at(dir, &vars, "saves.root_store")?),
        // ROM saves are usually written next to the ROM.
        None if matches!(config.target, stdg_core::TargetKind::Rom(_)) => None,
        None => storage("scratch").ok().map(|s| format!("{s}/saves")),
    };
    let mut overlays = Vec::new();
    for mut overlay in std::mem::take(&mut config.saves.overlays) {
        overlay.path = expand_at(&overlay.path, &vars, "saves.overlays")?;
        // Optional: e.g. no shared storage on this machine.
        if let Ok(lower) = expand(&overlay.lower, &vars) {
            overlay.lower = lower;
            overlays.push(overlay);
        }
    }
    config.saves.overlays = overlays;
    for path in &mut config.saves.paths {
        *path = expand_at(path, &vars, "saves.paths")?;
    }
    for need in &mut config.needs {
        *need = expand_at(need, &vars, "needs")?;
    }
    if let Some(client) = &mut config.client {
        expand_client(client, &vars)?;
    }
    if let Some(persist) = &mut config.persist {
        persist.dir = expand_at(&persist.dir, &vars, "persist.dir")?;
        persist.store = match &persist.store {
            Some(store) => Some(expand_at(store, &vars, "persist.store")?),
            None => storage("data")
                .ok()
                .map(|data| format!("{data}/persist/{}", config.game_id.0)),
        };
        for path in &mut persist.paths {
            *path = expand_at(path, &vars, "persist.paths")?;
        }
    }
    for preset in &mut config.settings {
        let at = |what: &str| format!("settings {}, {what}", preset.name);
        for file in &mut preset.files {
            file.from = PathBuf::from(expand_at(&path_str(&file.from), &vars, at("from"))?);
            file.to = expand_at(&file.to, &vars, at("to"))?;
        }
        for ini in &mut preset.ini {
            ini.path = expand_at(&ini.path, &vars, at("path"))?;
            ini.value = expand_at(&ini.value, &vars, at("value"))?;
        }
        for json in &mut preset.json {
            json.path = expand_at(&json.path, &vars, at("path"))?;
            expand_json(&mut json.value, &vars, &at("value"))?;
        }
        for reg in &mut preset.registry {
            for text in [&mut reg.string, &mut reg.cstring].into_iter().flatten() {
                *text = expand_at(text, &vars, at("registry"))?;
            }
        }
    }
    Ok(vars)
}

/// Expands every string inside a JSON value.
fn expand_client(client: &mut stdg_core::ClientConfig, vars: &Vars<'_>) -> Result<(), CoreError> {
    for text in client
        .running
        .process
        .iter_mut()
        .chain(client.ready.file.as_mut())
    {
        *text = expand_at(text, vars, "client")?;
    }
    for item in client.ready.command.iter_mut().flatten() {
        *item = expand_at(item, vars, "client")?;
    }
    if let Some(setup) = &mut client.setup {
        for item in std::iter::once(&mut setup.creates).chain(&mut setup.command) {
            *item = expand_at(item, vars, "client.setup")?;
        }
    }
    Ok(())
}

fn expand_json(value: &mut serde_json::Value, vars: &Vars<'_>, at: &str) -> Result<(), CoreError> {
    match value {
        serde_json::Value::String(s) => *s = expand_at(s, vars, at)?,
        serde_json::Value::Array(items) => {
            for item in items {
                expand_json(item, vars, at)?;
            }
        }
        serde_json::Value::Object(map) => {
            for item in map.values_mut() {
                expand_json(item, vars, at)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Expands every parameter of `layer_ref` in place.
pub(crate) fn expand_layer_ref(layer_ref: &mut LayerRef, vars: &Vars<'_>) -> Result<(), CoreError> {
    for (key, value) in &mut layer_ref.params {
        *value = expand_at(value, vars, format!("layer {}, param {key}", layer_ref.id))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use stdg_core::{GameId, TargetKind};

    use super::*;

    fn fake_env(name: &str) -> Option<String> {
        match name {
            "HOME" => Some("/home/u".to_string()),
            "GAMES" => Some("/srv/games".to_string()),
            _ => None,
        }
    }

    fn fake_storage(name: &str) -> Result<String, String> {
        match name {
            "scratch" => Ok("/goinfre/u".to_string()),
            "data" => Ok("/home/u/.local/share/stdgames".to_string()),
            _ => Err(format!("no [storage.{name}]")),
        }
    }

    fn vars() -> Vars<'static> {
        Vars {
            game_id: "repo".to_string(),
            game_app_id: Some("480".to_string()),
            game_root: Some("/srv/games/repo".to_string()),
            game_executable: Some("REPO.exe".to_string()),
            launcher_cwd: Some("/work".to_string()),
            launcher_dir: Some("/opt/stdgames".to_string()),
            mode_id: "steam".to_string(),
            runner_id: "windows".to_string(),
            env: &fake_env,
            storage: &fake_storage,
            package: &|name| Ok(format!("/pkg/{name}")),
        }
    }

    #[test]
    fn expands_env_and_config_variables() {
        assert_eq!(
            expand("${env:HOME}/pfx/${game.id}-${mode.id}", &vars()).as_deref(),
            Ok("/home/u/pfx/repo-steam")
        );
        assert_eq!(
            expand("${game.root}/${game.executable} on ${runner.id}", &vars()).as_deref(),
            Ok("/srv/games/repo/REPO.exe on windows")
        );
    }

    #[test]
    fn a_package_name_may_hold_variables() {
        assert_eq!(
            expand("${package.fix-${game.id}}/${mode.id}", &vars()).as_deref(),
            Ok("/pkg/fix-repo/steam")
        );
        assert!(expand("${package.fix-${game.id}", &vars()).is_err());
    }

    #[test]
    fn expands_launcher_dirs() {
        assert_eq!(
            expand("${launcher.cwd}/a:${launcher.dir}/b", &vars()).as_deref(),
            Ok("/work/a:/opt/stdgames/b")
        );
    }

    #[test]
    fn expands_app_id() {
        assert_eq!(
            expand("steam://rungameid/${game.app_id}", &vars()).as_deref(),
            Ok("steam://rungameid/480")
        );
    }

    #[test]
    fn leading_tilde_is_home() {
        assert_eq!(expand("~/x", &vars()).as_deref(), Ok("/home/u/x"));
        assert_eq!(expand("~", &vars()).as_deref(), Ok("/home/u"));
        assert_eq!(expand("a~b", &vars()).as_deref(), Ok("a~b"));
    }

    #[test]
    fn plain_strings_and_escapes_pass_through() {
        assert_eq!(expand("no vars", &vars()).as_deref(), Ok("no vars"));
        assert_eq!(expand("cost $$5", &vars()).as_deref(), Ok("cost $5"));
        assert_eq!(expand("{rom}", &vars()).as_deref(), Ok("{rom}"));
    }

    #[test]
    fn bad_references_are_errors() {
        assert!(expand("${env:NOPE}", &vars()).is_err());
        assert!(expand("${game.nope}", &vars()).is_err());
        assert!(expand("${game.root", &vars()).is_err());
        assert!(expand("a $ b", &vars()).is_err());
    }

    #[test]
    fn root_cannot_refer_to_itself() {
        let mut v = vars();
        v.game_root = None;
        let err = expand("${game.root}/x", &v).expect_err("not available yet");
        assert!(err.contains("cannot be used here"));
    }

    #[test]
    fn expand_config_resolves_root_before_dependent_fields() {
        let mut config = ResolvedConfig {
            app_id: None,
            game_id: GameId("repo".to_string()),
            target: TargetKind::Windows,
            root: PathBuf::from("${env:GAMES}/${game.id}"),
            executable: PathBuf::from("REPO.exe"),
            args: vec!["--data=${game.root}/data".to_string()],
            command_prefix: vec!["~/bin/wrap".to_string()],
            env: BTreeMap::from([("SAVE".to_string(), "${game.root}/save".to_string())]),
            saves: stdg_core::SavesConfig {
                paths: vec!["<winAppData>/${game.id}".to_string()],
                ..Default::default()
            },
            settings: vec![stdg_core::SettingsPreset {
                name: "low".to_string(),
                files: vec![stdg_core::FileSetting {
                    from: PathBuf::from("${game.root}/low.cfg"),
                    to: "<base>/${game.id}.cfg".to_string(),
                }],
                ini: vec![stdg_core::IniSetting {
                    path: "<base>/game.ini".to_string(),
                    section: None,
                    key: "Quality".to_string(),
                    value: "${mode.id}".to_string(),
                }],
                ..Default::default()
            }],
            needs: vec!["${game.id}-client".to_string()],
            client: Some(stdg_core::ClientConfig {
                running: stdg_core::RunningCheck {
                    process: vec!["${storage.scratch}/steam/".to_string()],
                    name: None,
                },
                ready: stdg_core::ReadyCheck {
                    file: Some("${storage.scratch}/ready".to_string()),
                    command: Some(vec!["test".to_string(), "${game.root}".to_string()]),
                    timeout: 1,
                },
                stop_timeout: 1,
                stop_after: stdg_core::StopAfter::Never,
                setup: None,
                interactive: false,
            }),
            persist: Some(stdg_core::PersistConfig {
                dir: "${storage.scratch}/home".to_string(),
                store: None,
                paths: vec!["${game.id}.vdf".to_string()],
                interval: 0,
            }),
            program: None,
        };
        let vars = expand_config(
            &mut config,
            &ModeId("steam".to_string()),
            &RunnerId("windows".to_string()),
            &fake_env,
            &fake_storage,
            &|_| Err("no package".to_string()),
        )
        .expect("all variables resolve");
        assert_eq!(config.root, PathBuf::from("/srv/games/repo"));
        assert_eq!(config.args, vec!["--data=/srv/games/repo/data"]);
        assert_eq!(config.command_prefix, vec!["/home/u/bin/wrap"]);
        assert_eq!(config.env["SAVE"], "/srv/games/repo/save");
        assert_eq!(config.saves.paths, vec!["<winAppData>/repo"]);
        assert_eq!(config.saves.root_store.as_deref(), Some("/goinfre/u/saves"));
        assert_eq!(config.needs, vec!["repo-client"]);
        let client = config.client.as_ref().expect("client");
        assert_eq!(client.running.process, vec!["/goinfre/u/steam/"]);
        assert_eq!(client.ready.file.as_deref(), Some("/goinfre/u/ready"));
        assert_eq!(
            client.ready.command,
            Some(vec!["test".to_string(), "/srv/games/repo".to_string()])
        );
        let persist = config.persist.as_ref().expect("persist");
        assert_eq!(persist.dir, "/goinfre/u/home");
        assert_eq!(
            persist.store.as_deref(),
            Some("/home/u/.local/share/stdgames/persist/repo")
        );
        assert_eq!(persist.paths, vec!["repo.vdf"]);
        let preset = &config.settings[0];
        assert_eq!(
            preset.files[0].from,
            PathBuf::from("/srv/games/repo/low.cfg")
        );
        assert_eq!(preset.files[0].to, "<base>/repo.cfg");
        assert_eq!(preset.ini[0].value, "steam");

        let mut r = LayerRef::new("proton").with_param("prefix_path", "${game.root}/pfx");
        expand_layer_ref(&mut r, &vars).expect("expands");
        assert_eq!(r.param("prefix_path"), Some("/srv/games/repo/pfx"));
    }

    #[test]
    fn errors_name_where_the_bad_value_is() {
        let mut r = LayerRef::new("proton").with_param("prefix_path", "${oops}");
        let err = expand_layer_ref(&mut r, &vars()).expect_err("unknown variable");
        let msg = format!("{}", std::error::Error::source(&err).expect("chained"));
        assert!(msg.contains("layer proton, param prefix_path"), "{msg}");
    }
}
