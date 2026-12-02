//! Game settings presets: per-machine files, INI, JSON and registry values
//! written before each launch, and read back by `capture`.
//!
//! The first `[[settings]]` preset whose `match` fits the machine is applied.
//! Every target is written where the game will read it, through the launch's
//! container bindings (save profiles, the game dir overlay).
//!
//! ```
//! use stdg_settings::ini;
//!
//! let text = ini::set("[Graphics]\nQuality=High\n", Some("Graphics"), "Quality", "Low");
//! assert_eq!(text, "[Graphics]\nQuality=Low\n");
//! ```
//!
//! This crate has no feature flags.

mod apply;
mod error;
mod facts;
pub mod ini;
pub mod json;
mod matching;
pub mod reg;
pub mod wine;

pub use apply::{Action, Captured, HostFile, RegValue, Skipped, Write, apply, capture, plan};
pub use error::SettingsError;
pub use facts::{Gpu, HostFacts};
pub use matching::{matches, select};

#[cfg(test)]
mod tests;
