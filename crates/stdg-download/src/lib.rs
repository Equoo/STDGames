//! Installing and updating games from the game server.

mod install;
pub mod lan;
mod remote;

pub use install::{
    InUse, Installed, Kind, Outcome, Progress, install, install_cancellable, installed, uninstall,
};
pub use remote::{GameIndex, Release, Remote, Source, TIMEOUT};

use std::net::IpAddr;
use std::path::PathBuf;

/// A failure installing a game.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The game server could not be reached or answered badly.
    #[error("{0}")]
    Http(String),
    /// The game server does not allow this machine's address, given as the
    /// server saw it when it said so.
    #[error(
        "the game server does not allow this IP address{}; ask its admin to add it",
        .0.map(|ip| format!(" ({ip})")).unwrap_or_default()
    )]
    Forbidden(Option<IpAddr>),
    /// The game is not on the server.
    #[error("{0}: not on the game server")]
    NotFound(String),
    /// Bad data, from the server or on disk.
    #[error(transparent)]
    Depot(#[from] stdg_depot::Error),
    /// The install was cancelled; what it wrote is kept for the next attempt.
    #[error("cancelled")]
    Cancelled,
    /// A local file could not be read or written.
    #[error("{}: {source}", path.display())]
    Io {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        source: std::io::Error,
    },
}

impl Error {
    pub(crate) fn io(path: impl Into<PathBuf>) -> impl FnOnce(std::io::Error) -> Self {
        let path = path.into();
        move |source| Self::Io { path, source }
    }
}

#[cfg(test)]
mod tests;
