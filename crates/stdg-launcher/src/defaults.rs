//! Loads `defaults/global.toml` and `defaults/runners/<runner>.toml`.
//!
//! Both are looked up like the game configs: the working directory, the
//! server's config cache, then `$STDG_CONFIG_DIR`
//! ([`crate::library::under_roots`]).

use std::io;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use serde::de::DeserializeOwned;
use stdg_core::TargetKind;
use stdg_plan::{GlobalDefaults, RunnerDefaults};
use stdg_settings::HostFacts;

/// `defaults/global.toml` (the defaults when missing), with the `[[host_env]]`
/// entries matching this machine applied.
pub fn load_global_defaults() -> anyhow::Result<GlobalDefaults> {
    let mut global: GlobalDefaults = load_toml_or_default(&first_existing("defaults/global.toml"))?;
    if !global.host_env.is_empty() {
        apply_host_env(&mut global, &HostFacts::detect())?;
    }
    Ok(global)
}

/// Adds the env of each `[[host_env]]` matching `facts`, in file order.
fn apply_host_env(global: &mut GlobalDefaults, facts: &HostFacts) -> anyhow::Result<()> {
    for entry in std::mem::take(&mut global.host_env) {
        let fits = stdg_settings::matches(&entry.when, facts).map_err(|(field, value)| {
            anyhow::anyhow!("defaults/global.toml: [[host_env]] {field} = {value:?} is not valid")
        })?;
        if fits {
            global.env.get_or_insert_default().extend(entry.env);
        }
    }
    Ok(())
}

/// Defaults file for the runner that handles `target` (the defaults when missing).
pub fn load_runner_defaults(target: &TargetKind) -> anyhow::Result<RunnerDefaults> {
    load_toml_or_default(&runner_defaults_path(target))
}

/// The first root holding `rel`, else `rel` itself (missing: the defaults).
fn first_existing(rel: &str) -> PathBuf {
    crate::library::under_roots(rel)
        .into_iter()
        .find(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(rel))
}

fn runner_defaults_path(target: &TargetKind) -> PathBuf {
    let runner_id = match target {
        TargetKind::NativeLinux => "native-linux",
        TargetKind::Windows => "windows",
        TargetKind::Rom(_) => "emulator",
    };
    first_existing(&format!("defaults/runners/{runner_id}.toml"))
}

fn load_toml_or_default<T: Default + DeserializeOwned>(path: &Path) -> anyhow::Result<T> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    toml::from_str(&raw).with_context(|| format!("parsing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_file_yields_the_default() {
        let dir = tempfile::tempdir().expect("tempdir");
        let loaded: GlobalDefaults =
            load_toml_or_default(&dir.path().join("absent.toml")).expect("missing is fine");
        assert_eq!(loaded.baseline_layers.len(), 0);
    }

    #[test]
    fn a_malformed_file_is_an_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("bad.toml");
        std::fs::write(&path, "baseline_layers = 3").expect("write");
        let err = load_toml_or_default::<GlobalDefaults>(&path).expect_err("malformed");
        assert!(format!("{err:#}").contains("parsing"));
    }

    #[test]
    fn a_valid_file_is_parsed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("ok.toml");
        std::fs::write(&path, "baseline_layers = [{ id = \"cgroup\" }]").expect("write");
        let loaded: GlobalDefaults = load_toml_or_default(&path).expect("valid");
        assert_eq!(loaded.baseline_layers.len(), 1);
    }

    #[test]
    fn host_env_applies_on_matching_machines_only() {
        let raw = r#"
            env = { A = "base" }
            [[host_env]]
            match = { gpu_vendor = "amd" }
            env = { DRI_PRIME = "1", A = "amd" }
            [[host_env]]
            match = { gpu_vendor = "nvidia" }
            env = { NV = "1" }
        "#;
        let facts = |vendor| HostFacts {
            gpus: vec![stdg_settings::Gpu { vendor, device: 1 }],
            ..HostFacts::default()
        };
        let mut amd: GlobalDefaults = toml::from_str(raw).expect("valid");
        apply_host_env(&mut amd, &facts(0x1002)).expect("applies");
        let env = amd.env.expect("env");
        assert_eq!(env.get("DRI_PRIME").map(String::as_str), Some("1"));
        assert_eq!(env.get("A").map(String::as_str), Some("amd"));
        assert!(!env.contains_key("NV"));

        let mut intel: GlobalDefaults = toml::from_str(raw).expect("valid");
        apply_host_env(&mut intel, &facts(0x8086)).expect("applies");
        let env = intel.env.expect("env");
        assert!(!env.contains_key("DRI_PRIME"));
        assert_eq!(env.get("A").map(String::as_str), Some("base"));

        let mut bad: GlobalDefaults =
            toml::from_str("[[host_env]]\nmatch = { gpu_vendor = \"acme\" }").expect("valid");
        assert!(apply_host_env(&mut bad, &facts(0x1002)).is_err());
    }

    #[test]
    fn runner_defaults_file_follows_the_target_kind() {
        assert!(runner_defaults_path(&TargetKind::Windows).ends_with("windows.toml"));
        assert!(runner_defaults_path(&TargetKind::NativeLinux).ends_with("native-linux.toml"));
    }
}
