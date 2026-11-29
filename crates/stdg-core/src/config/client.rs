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
    /// When the launcher stops it on its own.
    #[serde(default)]
    pub stop_after: StopAfter,
    /// Installs the client on the host when `creates` is missing.
    pub setup: Option<Setup>,
    /// Needs the terminal (e.g. a login prompt): never started in the background.
    #[serde(default)]
    pub interactive: bool,
}

/// A host command run before the client starts, until `creates` exists.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Setup {
    /// A path the command makes, e.g. the downloaded program.
    pub creates: String,
    /// The command.
    pub command: Vec<String>,
}

/// When a client is stopped without a `client stop`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StopAfter {
    /// Keeps running until stopped by hand or at logout.
    #[default]
    Never,
    /// Stopped by `stdgames session end`, e.g. when a player leaves.
    Session,
}

/// A process belongs to the client when its `argv[0]` starts with one of `process`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunningCheck {
    /// Path prefixes of the programs of the client this launcher starts.
    #[serde(default, deserialize_with = "one_or_many")]
    pub process: Vec<String>,
    /// Process name (`/proc/PID/comm`) of the client started any other way;
    /// such a client counts as ready and is never stopped.
    pub name: Option<String>,
}

fn one_or_many<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    Ok(match OneOrMany::deserialize(d)? {
        OneOrMany::One(s) => vec![s],
        OneOrMany::Many(v) => v,
    })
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
