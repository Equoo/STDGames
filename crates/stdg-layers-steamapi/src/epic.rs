//! The `epic` layer: Epic Games login args for the game, from Legendary.

use std::path::PathBuf;
use std::process::Command;

use stdg_core::{CommandSpec, CoreError, Diagnostic, LaunchCtx, Layer, LayerId, Slot};

const NO_APP: &str = "the game's epic mode must set the `app` param (its Epic app name)";

/// Adds the `-AUTH_PASSWORD=...` args Epic games expect, from `legendary launch --json`.
#[derive(Debug)]
pub struct EpicLayer {
    /// Epic app name, e.g. `Fortnite` (`legendary list`); set by the game.
    pub app: Option<String>,
    /// The Legendary program.
    pub legendary: PathBuf,
    /// Env for Legendary, e.g. `LEGENDARY_CONFIG_PATH`.
    pub env: Vec<(String, String)>,
    /// Imported as the game's install dir when Legendary does not know it.
    pub game_root: PathBuf,
}

impl EpicLayer {
    fn failure(&self, reason: String) -> CoreError {
        CoreError::LayerFailure {
            layer: self.id(),
            reason,
        }
    }

    fn legendary(&self, args: &[&str]) -> Result<std::process::Output, CoreError> {
        Command::new(&self.legendary)
            .args(args)
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| self.failure(format!("running {}: {e}", self.legendary.display())))
    }

    fn launch_json(&self, app: &str) -> Result<std::process::Output, CoreError> {
        self.legendary(&["launch", app, "--json", "--no-wine", "--skip-version-check"])
    }

    /// The login args; imports the game first when Legendary has no install of it.
    fn login_args(&self) -> Result<Vec<String>, CoreError> {
        let app = self
            .app
            .as_deref()
            .ok_or_else(|| self.failure(NO_APP.to_string()))?;
        let mut out = self.launch_json(app)?;
        if !out.status.success() {
            let root = self.game_root.to_string_lossy();
            let import =
                self.legendary(&["-y", "import", app, &root, "--disable-check", "--skip-dlcs"])?;
            if !import.status.success() {
                return Err(self.failure(format!(
                    "legendary import {app}: {}",
                    last_line(&import.stderr)
                )));
            }
            out = self.launch_json(app)?;
        }
        if !out.status.success() {
            return Err(self.failure(format!(
                "legendary launch {app}: {} (logged in? `stdgames client start legendary`)",
                last_line(&out.stderr)
            )));
        }
        egl_parameters(&out.stdout).map_err(|e| self.failure(e))
    }
}

fn last_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .rfind(|l| !l.trim().is_empty())
        .unwrap_or("failed")
        .to_string()
}

/// `egl_parameters` of `legendary launch --json`.
pub(crate) fn egl_parameters(json: &[u8]) -> Result<Vec<String>, String> {
    let value: serde_json::Value =
        serde_json::from_slice(json).map_err(|e| format!("legendary launch --json: {e}"))?;
    value
        .get("egl_parameters")
        .and_then(serde_json::Value::as_array)
        .ok_or("legendary launch --json has no egl_parameters")?
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_string)
                .ok_or("non-string egl parameter".to_string())
        })
        .collect()
}

impl Layer for EpicLayer {
    fn id(&self) -> LayerId {
        LayerId("epic".to_string())
    }

    fn slot(&self) -> Slot {
        Slot::SteamApi
    }

    fn preflight(&self, _ctx: &LaunchCtx) -> Result<(), Diagnostic> {
        match self.app {
            Some(_) => Ok(()),
            None => Err(Diagnostic::error(NO_APP)),
        }
    }

    fn patch(&self, spec: &mut CommandSpec, ctx: &LaunchCtx) -> Result<(), CoreError> {
        if ctx.is_dry_run() {
            // A real token is fetched at launch only.
            let app = self.app.as_deref().unwrap_or("?");
            spec.push_arg_literal(format!("<Epic login args for {app} from legendary>"));
            return Ok(());
        }
        for arg in self.login_args()? {
            spec.push_arg_literal(arg);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_args_come_from_egl_parameters() {
        let json = br#"{"game_parameters": ["-x"], "egl_parameters": ["-AUTH_TYPE=exchangecode", "-epicapp=Sugar"]}"#;
        assert_eq!(
            egl_parameters(json).expect("parsed"),
            vec!["-AUTH_TYPE=exchangecode", "-epicapp=Sugar"]
        );
        assert!(egl_parameters(b"{}").is_err());
        assert!(egl_parameters(b"not json").is_err());
    }

    #[test]
    fn an_unknown_game_is_imported_then_launched() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fake = dir.path().join("legendary");
        let log = dir.path().join("calls");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\necho \"$@\" >> {log}\ncase \"$1 $2\" in\n\
                 'launch Sugar') [ -f {marker} ] || exit 1; echo '{{\"egl_parameters\": [\"-epicapp=Sugar\"]}}' ;;\n\
                 '-y import') touch {marker} ;;\nesac\n",
                log = log.display(),
                marker = dir.path().join("imported").display(),
            ),
        )
        .expect("write");
        std::process::Command::new("chmod")
            .arg("+x")
            .arg(&fake)
            .status()
            .expect("chmod");
        let layer = EpicLayer {
            app: Some("Sugar".to_string()),
            legendary: fake,
            env: Vec::new(),
            game_root: PathBuf::from("/games/sugar"),
        };
        assert_eq!(layer.login_args().expect("args"), vec!["-epicapp=Sugar"]);
        let calls = std::fs::read_to_string(&log).expect("log");
        assert!(
            calls.contains("-y import Sugar /games/sugar --disable-check"),
            "{calls}"
        );
    }
}
