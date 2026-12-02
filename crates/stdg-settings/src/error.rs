use std::path::{Path, PathBuf};

/// Errors from choosing or applying a settings preset.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SettingsError {
    /// A `match` value that cannot be parsed.
    #[error("settings {preset}: invalid `{field}` value {value:?}")]
    InvalidMatch {
        /// The preset.
        preset: String,
        /// The `match` field.
        field: &'static str,
        /// The value.
        value: String,
    },
    /// A target path that cannot be resolved.
    #[error("settings {preset}: {reason}")]
    BadPath {
        /// The preset.
        preset: String,
        /// Why.
        reason: String,
    },
    /// A target under a read-only mount.
    #[error("settings {preset}: {} is on a read-only mount", .path.display())]
    ReadOnly {
        /// The preset.
        preset: String,
        /// The target, as the game sees it.
        path: PathBuf,
    },
    /// A target file that cannot be edited.
    #[error("{}: {reason}", .path.display())]
    BadFile {
        /// The target, as the game sees it.
        path: PathBuf,
        /// Why.
        reason: String,
    },
    /// No preset with that name.
    #[error("no settings preset named `{0}`")]
    NoSuchPreset(String),
    /// A file to capture does not exist yet.
    #[error("{} does not exist yet: run the game once and set it up", .0.display())]
    NothingToCapture(PathBuf),
    /// Wine runs in the prefix, so its registry file is out of date.
    #[error("Wine still runs in the prefix of {}: close the game first", .0.display())]
    WineRunning(PathBuf),
    /// A filesystem operation failed.
    #[error("{action} {}", .path.display())]
    Io {
        /// What was being done.
        action: &'static str,
        /// The path.
        path: PathBuf,
        /// The cause.
        #[source]
        source: std::io::Error,
    },
}

impl SettingsError {
    pub(crate) fn io(action: &'static str, path: &Path) -> impl FnOnce(std::io::Error) -> Self {
        let path = path.to_path_buf();
        move |source| Self::Io {
            action,
            path,
            source,
        }
    }
}
