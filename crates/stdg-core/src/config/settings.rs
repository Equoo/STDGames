//! The `[[settings]]` presets of a game config.

use std::path::PathBuf;

use serde::Deserialize;

/// Game settings written before every launch on matching machines.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct SettingsPreset {
    /// Shown in `explain` and used by `settings capture`.
    pub name: String,
    /// Machines this preset is for; empty matches every machine.
    #[serde(default, rename = "match")]
    pub when: HostMatch,
    /// Whole files copied into place.
    #[serde(default)]
    pub files: Vec<FileSetting>,
    /// Single keys set in INI files.
    #[serde(default)]
    pub ini: Vec<IniSetting>,
}

/// Conditions on the machine; all set ones must hold.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct HostMatch {
    /// Hostname glob (`*`, `?`), e.g. `pc-room2-*`.
    pub hostname: Option<String>,
    /// Exact `/etc/machine-id`.
    pub machine_id: Option<String>,
    /// `amd`, `intel`, `nvidia` or a PCI id like `0x1002`.
    pub gpu_vendor: Option<String>,
    /// PCI device id, e.g. `0x743f`.
    pub gpu_device: Option<String>,
    /// Kernel at least this version, e.g. `6.6`.
    pub kernel_at_least: Option<String>,
    /// Kernel older than this version.
    pub kernel_below: Option<String>,
}

/// A file copied from the preset to the game.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct FileSetting {
    /// Source file, relative to the game config's dir.
    pub from: PathBuf,
    /// Destination in Ludusavi syntax, e.g. `<winLocalAppDataLow>/Studio/Game/settings.cfg`.
    pub to: String,
}

/// One INI key set before launch.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct IniSetting {
    /// The INI file, in Ludusavi syntax.
    pub path: String,
    /// The section; keys before the first section when unset.
    pub section: Option<String>,
    /// The key.
    pub key: String,
    /// The value written.
    pub value: String,
}
