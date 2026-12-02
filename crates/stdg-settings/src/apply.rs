//! Resolves a preset to host files and writes them.

use std::path::{Path, PathBuf};

use stdg_core::{BindMode, Binding, IniSetting, JsonSetting, SettingsPreset};
use stdg_saves::{PathContext, literal_path};

use crate::{SettingsError, ini, json, reg, wine};

/// Where a target the game sees lives on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFile {
    /// The path the game sees.
    pub guest: PathBuf,
    /// Where to write it.
    pub write: PathBuf,
    /// Where its current content is, in lookup order (overlay upper, then lower).
    pub read: Vec<PathBuf>,
}

/// What is written to one target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// The whole file is replaced by `from`.
    Copy {
        /// The preset's file.
        from: PathBuf,
    },
    /// INI keys set in the existing file.
    Ini(Vec<IniSetting>),
    /// JSON keys set in the existing file.
    Json(Vec<JsonSetting>),
    /// Values set in a Wine registry file; skipped until the prefix exists.
    Registry(Vec<RegValue>),
}

/// One registry value, ready to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegValue {
    /// The key below the hive, e.g. `Software\Studio\Game`.
    pub key: String,
    /// The value name.
    pub name: String,
    /// The data in `.reg` syntax, e.g. `dword:00000780`.
    pub data: String,
}

/// One target file and what is written to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Write {
    /// The target.
    pub file: HostFile,
    /// What is written.
    pub action: Action,
}

/// The writes of `preset`, resolved through the launch's `bindings`.
pub fn plan(
    preset: &SettingsPreset,
    cx: &PathContext,
    game_root: &Path,
    bindings: &[Binding],
) -> Result<Vec<Write>, SettingsError> {
    let target = |path: &str| -> Result<HostFile, SettingsError> {
        let guest = literal_path(path, cx, game_root).map_err(|reason| SettingsError::BadPath {
            preset: preset.name.clone(),
            reason,
        })?;
        host_file(&guest, bindings).ok_or_else(|| SettingsError::ReadOnly {
            preset: preset.name.clone(),
            path: guest,
        })
    };

    let mut writes: Vec<Write> = Vec::new();
    for file in &preset.files {
        writes.push(Write {
            file: target(&file.to)?,
            action: Action::Copy {
                from: file.from.clone(),
            },
        });
    }
    for setting in &preset.ini {
        let file = target(&setting.path)?;
        group(&mut writes, file, Action::Ini(vec![setting.clone()]));
    }
    for setting in &preset.json {
        let file = target(&setting.path)?;
        group(&mut writes, file, Action::Json(vec![setting.clone()]));
    }
    for setting in &preset.registry {
        let bad = |reason: String| SettingsError::BadPath {
            preset: preset.name.clone(),
            reason,
        };
        let (hive, key) = reg::split_key(&setting.key).map_err(bad)?;
        let data = reg::data(setting).map_err(bad)?;
        let prefix_dir = cx
            .wine
            .as_ref()
            .and_then(|w| w.drive_c.parent())
            .ok_or_else(|| bad(format!("{}: registry needs a Wine prefix", setting.key)))?;
        let guest = prefix_dir.join(hive.file_name());
        let file = host_file(&guest, bindings).ok_or_else(|| SettingsError::ReadOnly {
            preset: preset.name.clone(),
            path: guest,
        })?;
        let value = RegValue {
            key,
            name: setting.name.clone(),
            data,
        };
        group(&mut writes, file, Action::Registry(vec![value]));
    }
    Ok(writes)
}

/// Adds `action` to the write of the same file and kind, or as a new write.
fn group(writes: &mut Vec<Write>, file: HostFile, action: Action) {
    let existing = writes.iter_mut().find(|w| {
        w.file == file && std::mem::discriminant(&w.action) == std::mem::discriminant(&action)
    });
    match (existing, action) {
        (
            Some(Write {
                action: Action::Ini(keys),
                ..
            }),
            Action::Ini(more),
        ) => keys.extend(more),
        (
            Some(Write {
                action: Action::Json(keys),
                ..
            }),
            Action::Json(more),
        ) => keys.extend(more),
        (
            Some(Write {
                action: Action::Registry(values),
                ..
            }),
            Action::Registry(more),
        ) => {
            values.extend(more);
        }
        (_, action) => writes.push(Write { file, action }),
    }
}

/// `guest` mapped through the mounts covering it, as the sandbox stacks them:
/// the deepest dir wins, plain binds over overlays; `None` when read-only.
fn host_file(guest: &Path, bindings: &[Binding]) -> Option<HostFile> {
    let depth = |b: &Binding| b.source.effective().components().count();
    let covering: Vec<&Binding> = bindings
        .iter()
        .filter(|b| guest.starts_with(b.source.effective()))
        .collect();
    let Some(deepest) = covering.iter().map(|b| depth(b)).max() else {
        return Some(HostFile {
            guest: guest.to_path_buf(),
            write: guest.to_path_buf(),
            read: vec![guest.to_path_buf()],
        });
    };
    let top: Vec<&Binding> = covering
        .into_iter()
        .filter(|b| depth(b) == deepest)
        .collect();
    let dest = top[0].source.effective();
    let rel = guest.strip_prefix(dest).ok()?;

    // Plain binds are mounted after overlays, so the last one is on top.
    if let Some(plain) = top
        .iter()
        .rev()
        .find(|b| matches!(b.mode, BindMode::ReadOnly | BindMode::ReadWrite))
    {
        let host = plain.source.host().join(rel);
        return matches!(plain.mode, BindMode::ReadWrite).then(|| HostFile {
            guest: guest.to_path_buf(),
            write: host.clone(),
            read: vec![host],
        });
    }

    let upper = top.iter().find_map(|b| match &b.mode {
        BindMode::Overlay { upper, .. } => Some(upper.join(rel)),
        _ => None,
    })?;
    let lowers = top
        .iter()
        .rev()
        .filter(|b| matches!(b.mode, BindMode::OverlayLower))
        .map(|b| b.source.host().join(rel));
    let read = std::iter::once(upper.clone())
        .chain(lowers)
        .chain(std::iter::once(dest.join(rel)))
        .collect();
    Some(HostFile {
        guest: guest.to_path_buf(),
        write: upper,
        read,
    })
}

/// A registry file `apply` left as is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Skipped {
    /// The prefix is not made yet.
    NewPrefix(PathBuf),
    /// Wine still runs in the prefix and would overwrite the file.
    WineRunning(PathBuf),
}

impl std::fmt::Display for Skipped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NewPrefix(file) => write!(
                f,
                "{} does not exist yet: registry settings apply from the next launch",
                file.display()
            ),
            Self::WineRunning(file) => write!(
                f,
                "Wine still runs in the prefix of {}: registry settings not applied",
                file.display()
            ),
        }
    }
}

/// Writes every target; returns the registry files it had to skip.
pub fn apply(writes: &[Write]) -> Result<Vec<Skipped>, SettingsError> {
    let mut skipped = Vec::new();
    for w in writes {
        if let Some(parent) = w.file.write.parent() {
            std::fs::create_dir_all(parent).map_err(SettingsError::io("creating", parent))?;
        }
        match &w.action {
            Action::Copy { from } => {
                std::fs::copy(from, &w.file.write).map_err(SettingsError::io("copying", from))?;
            }
            Action::Ini(keys) => {
                let mut text = current_text(&w.file)?.unwrap_or_default();
                for k in keys {
                    text = ini::set(&text, k.section.as_deref(), &k.key, &k.value);
                }
                write_text(&w.file.write, &text)?;
            }
            Action::Json(keys) => {
                let text = current_text(&w.file)?.unwrap_or_default();
                let entries: Vec<(&str, &serde_json::Value)> =
                    keys.iter().map(|k| (k.key.as_str(), &k.value)).collect();
                let text = json::set(&text, &entries).map_err(|reason| SettingsError::BadFile {
                    path: w.file.guest.clone(),
                    reason,
                })?;
                write_text(&w.file.write, &text)?;
            }
            Action::Registry(values) => {
                if !wine_idle(&w.file) {
                    skipped.push(Skipped::WineRunning(w.file.guest.clone()));
                    continue;
                }
                let Some(mut text) = current_text(&w.file)? else {
                    skipped.push(Skipped::NewPrefix(w.file.guest.clone()));
                    continue;
                };
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                for v in values {
                    text = reg::set(&text, &v.key, &v.name, &v.data, now);
                }
                write_text(&w.file.write, &text)?;
            }
        }
    }
    Ok(skipped)
}

/// Whether Wine has left the prefix holding `file`, waiting a little for it.
fn wine_idle(file: &HostFile) -> bool {
    file.write
        .parent()
        .is_none_or(|prefix| wine::wait_idle(prefix, wine::EXIT_WAIT))
}

/// The text the game would read now, if the file exists.
fn current_text(file: &HostFile) -> Result<Option<String>, SettingsError> {
    match file.read.iter().find(|p| p.is_file()) {
        Some(path) => std::fs::read_to_string(path)
            .map(Some)
            .map_err(SettingsError::io("reading", path)),
        None => Ok(None),
    }
}

fn write_text(path: &Path, text: &str) -> Result<(), SettingsError> {
    std::fs::write(path, text).map_err(SettingsError::io("writing", path))
}

/// What `capture` read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Captured {
    /// The preset's `from` files that were rewritten.
    pub files: Vec<PathBuf>,
    /// The preset with its INI, JSON and registry values as the game has them now.
    pub preset: SettingsPreset,
    /// Keys absent from the game's files; their preset value is kept.
    pub missing: Vec<String>,
}

/// Copies the game's current files into the preset's `from` files and reads its
/// INI, JSON and registry values back; `writes` comes from `plan(preset, ..)`.
pub fn capture(preset: &SettingsPreset, writes: &[Write]) -> Result<Captured, SettingsError> {
    let mut out = Captured {
        files: Vec::new(),
        preset: preset.clone(),
        missing: Vec::new(),
    };
    let text_of = |found: Option<&Write>| -> Result<String, SettingsError> {
        let w = found.ok_or_else(|| SettingsError::BadPath {
            preset: preset.name.clone(),
            reason: "the writes are not this preset's".to_string(),
        })?;
        current_text(&w.file)?.ok_or_else(|| SettingsError::NothingToCapture(w.file.guest.clone()))
    };
    for w in writes {
        let Action::Copy { from } = &w.action else {
            continue;
        };
        let current = w
            .file
            .read
            .iter()
            .find(|p| p.is_file())
            .ok_or_else(|| SettingsError::NothingToCapture(w.file.guest.clone()))?;
        if let Some(parent) = from.parent() {
            std::fs::create_dir_all(parent).map_err(SettingsError::io("creating", parent))?;
        }
        std::fs::copy(current, from).map_err(SettingsError::io("copying", current))?;
        out.files.push(from.clone());
    }
    for setting in &mut out.preset.ini {
        let text = text_of(
            writes
                .iter()
                .find(|w| matches!(&w.action, Action::Ini(keys) if keys.contains(setting))),
        )?;
        match ini::get(&text, setting.section.as_deref(), &setting.key) {
            Some(value) => setting.value = value,
            None => out
                .missing
                .push(format!("{}: {}", setting.path, setting.key)),
        }
    }
    for setting in &mut out.preset.json {
        let found = writes
            .iter()
            .find(|w| matches!(&w.action, Action::Json(keys) if keys.contains(setting)));
        let text = text_of(found)?;
        let value = json::get(&text, &setting.key).map_err(|reason| SettingsError::BadFile {
            path: found.map(|w| w.file.guest.clone()).unwrap_or_default(),
            reason,
        })?;
        match value {
            Some(serde_json::Value::Null) | None => {
                out.missing
                    .push(format!("{}: {}", setting.path, setting.key));
            }
            Some(value) => setting.value = value,
        }
    }
    for setting in &mut out.preset.registry {
        let (_, key) = reg::split_key(&setting.key).map_err(|reason| SettingsError::BadPath {
            preset: preset.name.clone(),
            reason,
        })?;
        let found = writes.iter().find(|w| {
            matches!(&w.action, Action::Registry(values)
                if values.iter().any(|v| v.key == key && v.name == setting.name))
        });
        if let Some(w) = found
            && !wine_idle(&w.file)
        {
            return Err(SettingsError::WineRunning(w.file.guest.clone()));
        }
        let text = text_of(found)?;
        match reg::get(&text, &key, &setting.name) {
            Some(data) => *setting = reg::typed(setting, &data),
            None => out
                .missing
                .push(format!("{} {}", setting.key, setting.name)),
        }
    }
    Ok(out)
}
