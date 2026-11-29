//! The `[client]` and `[persist]` sections: stores and tools games depend on.

use serde::Deserialize;

/// Marks a config as a client (a store or emulator) other modes can `need`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientConfig {
    /// How to tell it is running.
    #[serde(default)]
    pub running: RunningCheck,
    /// How to tell it is usable; running is enough when unset.
    #[serde(default)]
    pub ready: ReadyCheck,
    /// Seconds between SIGTERM and SIGKILL on `client stop`.
    #[serde(default = "default_stop_timeout")]
    pub stop_timeout: u64,
}

/// A process belongs to the client when its `argv[0]` starts with `process`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunningCheck {
    /// Path prefix of the client's programs.
    pub process: Option<String>,
}

/// Polled until it holds or `timeout` seconds pass.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadyCheck {
    /// A file that must exist.
    pub file: Option<String>,
    /// A host command that must exit 0.
    pub command: Option<Vec<String>>,
    /// Seconds to wait, e.g. for the first login.
    #[serde(default = "default_timeout")]
    pub timeout: u64,
}

impl Default for ReadyCheck {
    fn default() -> Self {
        Self {
            file: None,
            command: None,
            timeout: default_timeout(),
        }
    }
}

fn default_stop_timeout() -> u64 {
    30
}

fn default_timeout() -> u64 {
    300
}

/// Small files copied to `store` after the launch and back before the next.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistConfig {
    /// The dir the paths are relative to, e.g. the client's home.
    pub dir: String,
    /// Kept copy; `${storage.data}/persist/${game.id}` when unset.
    pub store: Option<String>,
    /// Files or dirs below `dir`; `*` matches inside one path part.
    pub paths: Vec<String>,
    /// Seconds between copies while running; 0 copies only at exit.
    #[serde(default = "default_interval")]
    pub interval: u64,
}

fn default_interval() -> u64 {
    60
}
