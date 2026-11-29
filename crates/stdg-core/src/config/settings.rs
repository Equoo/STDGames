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
    /// Keys set in JSON files.
    #[serde(default)]
    pub json: Vec<JsonSetting>,
    /// Wine registry values of Windows games.
    #[serde(default)]
    pub registry: Vec<RegistrySetting>,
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

/// One JSON key set before launch.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct JsonSetting {
    /// The JSON file, in Ludusavi syntax.
    pub path: String,
    /// Dotted (`graphics.quality`) or a JSON pointer (`/graphics/quality`).
    pub key: String,
    /// Any TOML value.
    pub value: serde_json::Value,
}

/// One Wine registry value; set exactly one of the typed fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct RegistrySetting {
    /// `HKCU\...` or `HKLM\...`.
    pub key: String,
    /// The value name; `@` for the key's default value.
    pub name: String,
    /// `REG_DWORD`.
    pub dword: Option<u32>,
    /// `REG_QWORD`.
    pub qword: Option<u64>,
    /// `REG_SZ`.
    pub string: Option<String>,
    /// UTF-8 bytes plus a NUL, as `REG_BINARY`: how Unity stores strings.
    pub cstring: Option<String>,
    /// `REG_BINARY` bytes, e.g. `01,ff`.
    pub hex: Option<String>,
    /// Data written as is, in `user.reg` syntax, e.g. `hex(2):41,00,00,00`.
    pub raw: Option<String>,
}
