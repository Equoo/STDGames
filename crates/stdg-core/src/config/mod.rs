//! Raw (partial) and resolved game configuration.

mod raw;
mod resolved;
mod saves;
mod settings;

pub use raw::{PartialGameConfig, PartialModeConfig};
pub use resolved::ResolvedConfig;
pub use saves::SavesConfig;
pub use settings::{
    FileSetting, HostMatch, IniSetting, JsonSetting, RegistrySetting, SettingsPreset,
};
