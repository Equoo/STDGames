//! Raw (partial) and resolved game configuration.

mod client;
mod raw;
mod resolved;
mod saves;
mod settings;

pub use client::{ClientConfig, PersistConfig, ReadyCheck, RunningCheck, Setup, StopAfter};
pub use raw::{InstallConfig, PartialGameConfig, PartialModeConfig};
pub use resolved::ResolvedConfig;
pub use saves::{GameDir, Overlay, SavesConfig};
pub use settings::{
    FileSetting, HostMatch, IniSetting, JsonSetting, RegistrySetting, SettingsPreset,
};
