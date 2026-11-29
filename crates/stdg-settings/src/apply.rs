//! Resolves a preset to host files and writes them.

use std::path::{Path, PathBuf};

use stdg_core::{BindMode, Binding, IniSetting, SettingsPreset};
use stdg_saves::{PathContext, literal_path};

use crate::{SettingsError, ini};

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
        match writes
            .iter_mut()
            .find(|w| w.file == file && matches!(w.action, Action::Ini(_)))
        {
            Some(Write {
                action: Action::Ini(keys),
                ..
            }) => keys.push(setting.clone()),
            _ => writes.push(Write {
                file,
                action: Action::Ini(vec![setting.clone()]),
            }),
        }
    }
    Ok(writes)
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

/// Writes every target.
pub fn apply(writes: &[Write]) -> Result<(), SettingsError> {
    for w in writes {
        if let Some(parent) = w.file.write.parent() {
            std::fs::create_dir_all(parent).map_err(SettingsError::io("creating", parent))?;
        }
        match &w.action {
            Action::Copy { from } => {
                std::fs::copy(from, &w.file.write).map_err(SettingsError::io("copying", from))?;
            }
            Action::Ini(keys) => {
                let mut text = match w.file.read.iter().find(|p| p.is_file()) {
                    Some(path) => {
                        std::fs::read_to_string(path).map_err(SettingsError::io("reading", path))?
                    }
                    None => String::new(),
                };
                for k in keys {
                    text = ini::set(&text, k.section.as_deref(), &k.key, &k.value);
                }
                std::fs::write(&w.file.write, text)
                    .map_err(SettingsError::io("writing", &w.file.write))?;
            }
        }
    }
    Ok(())
}

/// Copies the game's current files back into the preset's `from` files.
pub fn capture(writes: &[Write]) -> Result<Vec<PathBuf>, SettingsError> {
    let mut saved = Vec::new();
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
        saved.push(from.clone());
    }
    Ok(saved)
}
